//! Controlled duplex stream for host and SMP userspace contracts only.
use super::Progress;
use crate::{
    errno::{self, Errno},
    fs::poll::{ERR, HUP, IN, OUT, Readiness},
    sync::{IrqSpinLock, WaitQueue, WaitSet},
};
use alloc::collections::TryReserveError;

#[derive(Default)]
struct State {
    enabled: bool,
    input: &'static [u8],
    space: usize,
    terminal: i16,
}

pub(super) struct Stream {
    state: IrqSpinLock<State>,
    rx: WaitQueue,
    tx: WaitQueue,
}

impl Default for Stream {
    fn default() -> Self {
        Self {
            state: IrqSpinLock::new(State::default()),
            rx: WaitQueue::new(),
            tx: WaitQueue::new(),
        }
    }
}

impl Readiness for Stream {
    fn events(&self) -> i16 {
        let state = self.state.lock();
        let mut events = state.terminal;
        if !state.input.is_empty() {
            events |= IN;
        }
        if state.space != 0 && state.terminal == 0 {
            events |= OUT;
        }
        events
    }

    fn sources<'a>(&'a self, interest: i16, set: &mut WaitSet<'a>) -> Result<(), TryReserveError> {
        // Terminal changes signal both queues. Even events=0 needs one.
        if interest & IN != 0 || interest & OUT == 0 {
            set.add(&self.rx)?;
        }
        if interest & OUT != 0 {
            set.add(&self.tx)?;
        }
        Ok(())
    }
}

impl Stream {
    pub(super) fn open(&self, nonblock: bool) -> Result<(), Errno> {
        if nonblock && !self.state.lock().enabled {
            return Err(errno::EAGAIN);
        }
        self.rx.wait_until(|| self.state.lock().enabled);
        Ok(())
    }

    pub(super) fn control(&self, command: &[u8]) -> Result<Progress, Errno> {
        match command {
            b"enable" => self.state.lock().enabled = true,
            b"supply" => {
                let mut state = self.state.lock();
                state.input = b"abc";
                state.space = 2;
            }
            b"hangup" => self.state.lock().terminal = HUP,
            b"error" => self.state.lock().terminal = ERR,
            #[cfg(feature = "qemu-test-vfs")]
            b"defer" => {
                if !self.rx.reader_blocked_for_test() {
                    return Err(errno::EAGAIN);
                }
                // Pause the producer between publishing data and notification.
                // The deadline must wake the task and reveal this level.
                self.state.lock().input = b"x";
                return Ok(Progress {
                    count: command.len(),
                    next: 0,
                });
            }
            #[cfg(feature = "qemu-test-vfs")]
            b"idle" => {
                if self.rx.len_for_test() != 0 || self.tx.len_for_test() != 0 {
                    return Err(errno::EBUSY);
                }
            }
            #[cfg(feature = "qemu-test-vfs")]
            b"pulse" => {
                if !self.rx.reader_blocked_for_test() || self.tx.len_for_test() == 0 {
                    return Err(errno::EAGAIN);
                }
            }
            _ => return Err(errno::EINVAL),
        }
        self.rx.wake_all();
        self.tx.wake_all();
        Ok(Progress {
            count: command.len(),
            next: 0,
        })
    }

    pub(super) fn read(&self, out: &mut [u8], nonblock: bool) -> Result<Progress, Errno> {
        loop {
            let mut state = self.state.lock();
            if state.terminal == ERR {
                return Err(errno::EIO);
            }
            if !state.input.is_empty() || state.terminal == HUP {
                let count = out.len().min(state.input.len());
                out[..count].copy_from_slice(&state.input[..count]);
                state.input = &state.input[count..];
                return Ok(Progress { count, next: 0 });
            }
            if nonblock {
                return Err(errno::EAGAIN);
            }
            drop(state);
            self.rx.wait_until(|| self.events() & (IN | HUP | ERR) != 0);
        }
    }

    pub(super) fn write(&self, bytes: &[u8], nonblock: bool) -> Result<Progress, Errno> {
        loop {
            let mut state = self.state.lock();
            if state.terminal != 0 {
                return Err(errno::EIO);
            }
            if state.space > 0 {
                let count = bytes.len().min(state.space);
                state.space -= count;
                return Ok(Progress { count, next: 0 });
            }
            if nonblock {
                return Err(errno::EAGAIN);
            }
            drop(state);
            self.tx
                .wait_until(|| self.events() & (OUT | HUP | ERR) != 0);
        }
    }
}
