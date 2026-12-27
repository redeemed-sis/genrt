//! devfs policy for the terminal and exclusive byte stream. One session
//! per open description; polling never borrows the mutable I/O lease.
use super::{
    Port, STDIN_RX_CAPACITY,
    raw::Reservation,
    transport::{self, Phase, RX_CAPACITY, TX_CAPACITY, Transport},
};
use crate::{
    device::{Access, Device, DeviceFile, ImagePrivate},
    errno::{self, Errno},
    fs::poll::{ERR, HUP, IN, OUT, Readiness},
    sync::WaitSet,
    time,
};
use alloc::{boxed::Box, collections::TryReserveError, sync::Arc};

pub(super) struct Uart {
    pub port: &'static Port,
    pub terminal: bool,
}

struct Session {
    port: &'static Port,
    access: Access,
    raw: Option<Reservation>,
}

impl Device for Uart {
    fn is_terminal(&self) -> bool {
        self.terminal
    }

    fn open(self: Arc<Self>, access: Access, nonblock: bool) -> Result<Box<dyn DeviceFile>, Errno> {
        let session = Arc::new(Session {
            port: self.port,
            access,
            raw: if self.terminal {
                None
            } else {
                Some(self.port.reserve()?)
            },
        });
        if session.raw.is_some() && !nonblock {
            self.port
                .tx_ready
                .wait_until(|| session.level(&self.port.line.lock()) != 0);
            if session.events() & (ERR | HUP) != 0 {
                return Err(errno::EIO);
            }
        }
        Ok(Box::new(session))
    }
}

impl Session {
    // Unmasked levels also serve blocking open (including read-only opens).
    fn level(&self, line: &Transport) -> i16 {
        let mut events = 0;
        if let Some(owner) = self.raw {
            if !self.port.unchanged(owner.emergency) {
                return HUP;
            }
            match line.phase {
                Phase::Opening { id, .. } if id == owner.id => {
                    return if line.tx.failed { ERR } else { 0 };
                }
                Phase::Active { id, .. } if id == owner.id => {}
                _ => return HUP,
            }
            if line.tx.failed {
                return ERR | HUP;
            }
            if line.rx.damaged() {
                events |= ERR;
            }
        } else if line.phase != Phase::Text || time::now_counter() < line.recover_until {
            return 0;
        }
        if line.rx.ready() {
            events |= IN;
        }
        if line.tx.available() != 0 {
            events |= OUT;
        }
        events
    }

    fn admitted(&self, line: &mut Transport, read: bool, nonblock: bool) -> Result<bool, Errno> {
        if self.raw.is_none() {
            if line.phase != Phase::Text {
                // In particular, never put the raw owner to sleep on its own stdio.
                return Err(if nonblock {
                    errno::EAGAIN
                } else {
                    errno::EBUSY
                });
            }
            return Ok(time::now_counter() >= line.recover_until);
        }
        if self.level(line) & HUP != 0 || line.tx.failed {
            return Err(errno::EIO);
        }
        if matches!(line.phase, Phase::Opening { .. }) {
            return Ok(false);
        }
        line.rx.check(read)?;
        Ok(true)
    }
}

impl Readiness for Session {
    fn events(&self) -> i16 {
        let mask = match self.access {
            Access::Read => !OUT,
            Access::Write => !IN,
            Access::ReadWrite => !0,
        };
        self.level(&self.port.line.lock()) & mask
    }

    fn sources<'a>(&'a self, interest: i16, set: &mut WaitSet<'a>) -> Result<(), TryReserveError> {
        // Loss and revocation are unconditional, even for an empty mask.
        if self.raw.is_some() || interest & IN != 0 {
            set.add(&self.port.rx_ready)?;
        }
        if self.raw.is_some() || interest & OUT != 0 {
            set.add(&self.port.tx_ready)?;
        }
        Ok(())
    }
}

impl ImagePrivate for Session {
    fn abandon(&self) {
        if let Some(owner) = self.raw {
            self.port.release(owner, true);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(owner) = self.raw {
            self.port.release(owner, false);
        }
    }
}

impl DeviceFile for Arc<Session> {
    fn readiness(&self) -> Option<Arc<dyn Readiness>> {
        Some(self.clone())
    }

    fn private_owner(&self) -> Option<Arc<dyn ImagePrivate>> {
        self.raw.map(|_| self.clone() as Arc<dyn ImagePrivate>)
    }

    fn transfer_limit(&self, write: bool) -> Option<usize> {
        Some(if self.raw.is_some() {
            RX_CAPACITY
        } else if write {
            TX_CAPACITY
        } else {
            STDIN_RX_CAPACITY
        })
    }

    fn read(&mut self, _: u64, out: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        let epoch = self.port.line.lock().epoch;
        loop {
            let mut line = self.port.line.lock();
            if self.raw.is_none() && epoch != line.epoch && !nonblock {
                return Err(errno::EBUSY);
            }
            if self.admitted(&mut line, true, nonblock)? && line.rx.ready() {
                return Ok(line.rx.read(out));
            }
            if nonblock {
                return Err(errno::EAGAIN);
            }
            drop(line);
            self.port.rx_ready.wait_until(|| {
                let line = self.port.line.lock();
                (self.raw.is_none() && line.epoch != epoch)
                    || self.level(&line) & (IN | HUP | ERR) != 0
            });
        }
    }

    fn write(&mut self, _: u64, bytes: &[u8], nonblock: bool) -> Result<usize, Errno> {
        loop {
            let mut line = self.port.line.lock();
            if self.admitted(&mut line, false, nonblock)? {
                let count = if nonblock {
                    bytes.len().min(line.tx.available())
                } else {
                    bytes.len()
                };
                if count != 0 && line.tx.has_space(count) {
                    return transport::enqueue(self.port, line, &bytes[..count]);
                }
            }
            if nonblock {
                return Err(errno::EAGAIN);
            }
            // A concurrent diagnostic prime may empty the entire ring
            // without a refill IRQ. It cannot safely wake scheduler waiters.
            let armed = line.tx.armed();
            let priming = !armed && !line.tx.idle();
            drop(line);
            let ready = || {
                let mut line = self.port.line.lock();
                if self.raw.is_none() && line.phase != Phase::Text {
                    return true;
                }
                let levels = self.level(&line);
                levels & HUP != 0
                    || line.tx.failed
                    || (armed && !line.tx.armed())
                    || (self.raw.is_some() && line.rx.unreported_loss())
                    || (levels & OUT != 0 && line.tx.has_space(bytes.len()))
            };
            if priming {
                self.port
                    .tx_ready
                    .wait_until_counter(transport::drain_check(), ready);
            } else {
                self.port.tx_ready.wait_until(ready);
            }
        }
    }

    fn sync(&mut self) -> Result<(), Errno> {
        Err(errno::EINVAL)
    }
}
