//! Shared transport operations and the exclusive raw devfs endpoint.
use super::{
    Port,
    raw::Reservation,
    transport::{self, LineState, Phase, RX_CAPACITY},
};
use crate::{
    device::{Access, Device, DeviceFile, ImagePrivate},
    errno::{self, Errno},
    fs::poll::{ERR, HUP, IN, OUT, Readiness},
    sync::WaitSet,
    time,
};
use alloc::{boxed::Box, collections::TryReserveError, sync::Arc};

pub(super) struct RawUart(pub &'static Port);

struct RawOpen {
    port: &'static Port,
    access: Access,
    owner: Reservation,
}

impl Device for RawUart {
    fn open(self: Arc<Self>, access: Access, nonblock: bool) -> Result<Box<dyn DeviceFile>, Errno> {
        let port = self.0;
        let session = Arc::new(RawOpen {
            port,
            access,
            owner: port.reserve()?,
        });
        if !nonblock {
            port.tx_ready
                .wait_until(|| session.channel().level(&port.line.lock()) != 0);
            if session.events() & (ERR | HUP) != 0 {
                return Err(errno::EIO);
            }
        }
        Ok(Box::new(session))
    }
}

// A borrowed view, not an open description. Both channels use the same
// admission checks, wait predicates and physical queues.
pub(super) struct Channel {
    port: &'static Port,
    raw: Option<Reservation>,
}

impl RawOpen {
    fn channel(&self) -> Channel {
        Channel {
            port: self.port,
            raw: Some(self.owner),
        }
    }
}

impl Channel {
    pub(super) const fn shared(port: &'static Port) -> Self {
        Self { port, raw: None }
    }

    // Unmasked levels also serve blocking open (including read-only opens).
    fn level(&self, line: &LineState) -> i16 {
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

    fn admitted(&self, line: &mut LineState, read: bool, nonblock: bool) -> Result<bool, Errno> {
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

impl Readiness for RawOpen {
    fn events(&self) -> i16 {
        let mask = match self.access {
            Access::Read => !OUT,
            Access::Write => !IN,
            Access::ReadWrite => !0,
        };
        self.channel().events() & mask
    }

    fn sources<'a>(&'a self, _: i16, set: &mut WaitSet<'a>) -> Result<(), TryReserveError> {
        // Loss and revocation are unconditional, even for an empty mask.
        set.add(&self.port.rx_ready)?;
        set.add(&self.port.tx_ready)
    }
}

impl Readiness for Channel {
    fn events(&self) -> i16 {
        self.level(&self.port.line.lock())
    }

    fn sources<'a>(&'a self, interest: i16, set: &mut WaitSet<'a>) -> Result<(), TryReserveError> {
        if interest & IN != 0 {
            set.add(&self.port.rx_ready)?;
        }
        if interest & OUT != 0 {
            set.add(&self.port.tx_ready)?;
        }
        Ok(())
    }
}

impl ImagePrivate for RawOpen {
    fn abandon(&self) {
        self.port.release(self.owner, true);
    }
}

impl Drop for RawOpen {
    fn drop(&mut self) {
        self.port.release(self.owner, false);
    }
}

impl DeviceFile for Arc<RawOpen> {
    fn readiness(&self) -> Option<Arc<dyn Readiness>> {
        Some(self.clone())
    }

    fn private_owner(&self) -> Option<Arc<dyn ImagePrivate>> {
        Some(self.clone())
    }

    fn transfer_limit(&self, _: bool) -> Option<usize> {
        Some(RX_CAPACITY)
    }

    fn read(&mut self, _: u64, out: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        self.channel().receive(out, nonblock)
    }

    fn write(&mut self, _: u64, bytes: &[u8], nonblock: bool) -> Result<usize, Errno> {
        self.channel().send(bytes, &transport::RawOnly, nonblock)
    }

    fn sync(&mut self) -> Result<(), Errno> {
        Err(errno::EINVAL)
    }
}

impl Channel {
    pub(super) fn receive(&self, out: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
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

    pub(super) fn send(
        &self,
        bytes: &[u8],
        output: &impl transport::Encoder,
        nonblock: bool,
    ) -> Result<usize, Errno> {
        loop {
            let mut line = self.port.line.lock();
            if self.admitted(&mut line, false, nonblock)? {
                let count = if nonblock {
                    bytes.len().min(line.tx.available())
                } else {
                    bytes.len()
                };
                if count != 0 && line.tx.has_space(count) {
                    return transport::enqueue(self.port, line, &bytes[..count], output);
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
}
