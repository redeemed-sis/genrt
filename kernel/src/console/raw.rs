//! Exclusive ownership of the physical console line, not a transfer protocol.

use super::{
    CONSOLE, EMERGENCY_GENERATION, EMERGENCY_WRITERS, RX_READY, TX_READY,
    transport::{self, Phase, RX_CAPACITY, deadline, tx_idle},
    wait_until,
};
use crate::{
    errno::{self, Errno},
    fs::{
        backend::{Operation, Reply, Request},
        io::{Descriptor, Endpoint, IoObject},
    },
    time,
};
use alloc::sync::Arc;
use core::sync::atomic::Ordering;

pub(super) const RECOVERY_SECONDS: u64 = 12;

fn timeout_ticks(ms: usize) -> Result<u64, Errno> {
    // Validate the full syscall register before narrowing to the C int range.
    if !(1..=i32::MAX as usize).contains(&ms) {
        return Err(errno::EINVAL);
    }
    Ok(time::ms_to_counts(ms as u64))
}

pub(super) fn emergency_unchanged(generation: usize) -> bool {
    EMERGENCY_WRITERS.load(Ordering::SeqCst) == 0
        && EMERGENCY_GENERATION.load(Ordering::SeqCst) == generation
}

struct Session {
    id: u64,
    emergency: usize,
    read_ticks: u64,
    write_ticks: u64,
}

enum IoFailure {
    Keep(Errno),
    Revoke(Errno),
}

impl Session {
    fn release(&self, failed: bool) {
        let mut line = CONSOLE.lock();
        let damaged = match line.phase {
            Phase::Opening(id) if id == self.id => {
                line.transition(Phase::Text);
                return;
            }
            Phase::Active { id, .. } if id == self.id => {
                let damaged = line.rx.damaged() || line.tx.failed;
                line.rx.clear();
                // A normal close hands queued bytes to the transport. Even
                // after RX loss the peer must still receive a queued CAN.
                if failed || line.tx.failed || !emergency_unchanged(self.emergency) {
                    line.tx.abort_raw();
                }
                damaged
            }
            _ => return,
        };
        line.drain_rx(true);
        if (failed && line.raw_activity) || damaged || !emergency_unchanged(self.emergency) {
            line.recover_until = deadline(time::now_counter(), RECOVERY_SECONDS);
        }
        line.transition(Phase::Text);
    }

    fn check(&self, line: &mut transport::Transport, read: bool) -> Result<(), IoFailure> {
        if !matches!(line.phase, Phase::Active {id, ..} if id == self.id)
            || !emergency_unchanged(self.emergency)
            || line.tx.failed
        {
            return Err(IoFailure::Revoke(errno::EIO));
        }
        line.rx.check(read).map_err(IoFailure::Keep)
    }

    fn read(&self, out: &mut [u8]) -> Result<usize, IoFailure> {
        let mut line = CONSOLE.lock();
        let until = time::now_counter().saturating_add(self.read_ticks);
        self.check(&mut line, true)?;
        if !line.rx.ready() && !out.is_empty() {
            line.rx.arm_read(until);
            drop(line);
            let notified = wait_until(&RX_READY, until, || CONSOLE.lock().rx.read_notified());
            line = CONSOLE.lock();
            line.rx.disarm_read();
            self.check(&mut line, true)?;
            if !notified {
                return Err(IoFailure::Keep(errno::ETIMEDOUT));
            }
        }
        Ok(line.rx.read(out))
    }

    fn write(&self, bytes: &[u8]) -> Result<usize, IoFailure> {
        let until = time::now_counter().saturating_add(self.write_ticks);
        loop {
            let mut line = CONSOLE.lock();
            self.check(&mut line, false)?;
            if time::now_counter() >= until {
                return Err(IoFailure::Keep(errno::ETIMEDOUT));
            }
            let phase = line.phase;
            match transport::enqueue(line, bytes) {
                Err(errno::EAGAIN) => transport::wait_for_space(phase, bytes.len(), Some(until)),
                result => return result.map_err(IoFailure::Keep),
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.release(false);
    }
}

impl IoObject for Session {
    fn abandon(&self) {
        self.release(true);
    }

    fn execute(&self, request: &mut Request) -> Result<Reply, Errno> {
        let result = match request.operation {
            Operation::Read { .. } => self.read(&mut request.buffer),
            Operation::Write { .. } => self.write(&request.buffer),
            _ => return Err(errno::EINVAL),
        };
        match result {
            Ok(count) => Ok(Reply::Io { count, next: 0 }),
            Err(IoFailure::Keep(error)) => Err(error),
            Err(IoFailure::Revoke(error)) => {
                self.release(true);
                Err(error)
            }
        }
    }

    fn transfer_len(&self, _read: bool, requested: usize) -> usize {
        requested.min(RX_CAPACITY)
    }
}

/// Reserve the console and wait for queued text and the physical FIFO to drain.
/// # Arguments
/// * `read_ms` - Per-read timeout in milliseconds.
/// * `write_ms` - Per-write admission timeout in milliseconds.
/// * `open_ms` - Drain timeout in milliseconds.
/// # Returns
/// Image-private descriptor. Sleeps and allocates only in unlocked task context.
/// # Errors
/// Invalid limits, busy/recovering line, emergency activity, drain timeout,
/// unsupported idle detection or staging allocation failure.
pub(crate) fn open_raw(
    read_ms: usize,
    write_ms: usize,
    open_ms: usize,
) -> Result<Arc<Descriptor>, Errno> {
    let read_ticks = timeout_ticks(read_ms)?;
    let write_ticks = timeout_ticks(write_ms)?;
    let open_ticks = timeout_ticks(open_ms)?;
    let emergency = EMERGENCY_GENERATION.load(Ordering::SeqCst);
    let mut console = CONSOLE.lock();
    if console.phase != Phase::Text || time::now_counter() < console.recover_until {
        return Err(errno::EBUSY);
    }
    if !emergency_unchanged(emergency) {
        return Err(errno::EIO);
    }
    let id = console
        .epoch
        .checked_add(1)
        .expect("console: RX epoch exhausted");
    console.transition(Phase::Opening(id));

    let until = time::now_counter().saturating_add(open_ticks);
    let session = Session {
        id,
        emergency,
        read_ticks,
        write_ticks,
    };
    drop(console);
    RX_READY.wake_all();
    TX_READY.wake_all();

    loop {
        if !emergency_unchanged(emergency) {
            return Err(errno::EIO);
        }
        if time::now_counter() >= until {
            return Err(errno::ETIMEDOUT);
        }
        let (idle, armed) = {
            let line = CONSOLE.lock();
            (line.tx.idle(), line.tx.armed())
        };
        if !idle {
            let end = if armed {
                until
            } else {
                transport::recheck_at(until)
            };
            wait_until(&TX_READY, end, || CONSOLE.lock().tx.idle());
            continue;
        }
        match tx_idle() {
            1 => break,
            0 => {
                wait_until(&TX_READY, transport::recheck_at(until), || false);
            }
            _ => return Err(errno::ENOTSUP),
        }
    }

    let mut console = CONSOLE.lock();
    if !emergency_unchanged(emergency) {
        return Err(errno::EIO);
    }
    // The opener could have been preempted after sampling physical idle.
    if time::now_counter() >= until {
        return Err(errno::ETIMEDOUT);
    }
    console.drain_rx(true);
    console.rx.clear();
    console.recover_until = 0;
    console.raw_activity = false;
    console.transition(Phase::Active { id, emergency });
    drop(console);
    Endpoint::descriptor(
        Arc::new(session),
        true,
        true,
        false,
        Request::new(Operation::Sync),
    )
}
