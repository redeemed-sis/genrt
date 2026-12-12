//! Exclusive ownership of the physical console line, not a transfer protocol.

use super::{
    CONSOLE, EMERGENCY_GENERATION, EMERGENCY_WRITERS, Waiters,
    transport::{self, Phase, RX_CAPACITY, Timer, deadline, tx_idle},
};
use crate::{
    errno::{self, Errno},
    fs::{
        backend::{Operation, Reply, Request},
        io::{Descriptor, Endpoint, IoObject},
    },
    sched::{self, WaitCause, WaitToken},
    time,
};
use alloc::{boxed::Box, sync::Arc};
use core::{sync::atomic::Ordering, task::Poll};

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

    fn read(
        &self,
        request: &mut Request,
        progress: &mut Progress,
        wake: Option<WaitToken>,
    ) -> Poll<Result<usize, IoFailure>> {
        let until = *progress
            .until
            .get_or_insert_with(|| time::now_counter().saturating_add(self.read_ticks));
        {
            let mut line = CONSOLE.lock();
            self.check(&mut line, true)?;
            if progress.rx_timed_out {
                return Poll::Ready(Err(IoFailure::Keep(errno::ETIMEDOUT)));
            }
            if let Poll::Ready(result) = line.rx.poll_read(&mut request.buffer, wake, Some(until)) {
                return Poll::Ready(result.map_err(IoFailure::Keep));
            }
        }
        progress.timer.arm(wake.unwrap(), until);
        Poll::Pending
    }

    fn write(
        &self,
        bytes: &[u8],
        progress: &mut Progress,
        wake: Option<WaitToken>,
    ) -> Poll<Result<usize, IoFailure>> {
        let mut line = CONSOLE.lock();
        self.check(&mut line, false)?;
        let now = time::now_counter();
        let until = *progress
            .until
            .get_or_insert_with(|| now.saturating_add(self.write_ticks));
        if now >= until {
            return Poll::Ready(Err(IoFailure::Keep(errno::ETIMEDOUT)));
        }
        transport::enqueue(
            line,
            bytes,
            wake.map(|token| (token, &mut progress.timer)),
            Some(until),
        )
        .map_err(IoFailure::Keep)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.release(false);
    }
}

#[derive(Default)]
struct Progress {
    timer: Timer,
    rx_timed_out: bool,
    // Absolute deadline for this leased read or write, retained across restarts.
    until: Option<u64>,
}

impl IoObject for Session {
    fn abandon(&self) {
        self.release(true);
    }

    fn poll(&self, request: &mut Request, wake: Option<WaitToken>) -> Poll<Result<Reply, Errno>> {
        // Move only the boxed metadata, so read may borrow the staging buffer.
        let mut private = request.open.take().unwrap();
        let progress = private.downcast_mut::<Progress>().unwrap();
        let result = match request.operation {
            Operation::Read { .. } => self.read(request, progress, wake),
            Operation::Write { .. } => self.write(&request.buffer, progress, wake),
            _ => Poll::Ready(Err(IoFailure::Keep(errno::EINVAL))),
        };
        request.open = Some(private);
        result.map(|result| match result {
            Ok(count) => Ok(Reply::Io { count, next: 0 }),
            Err(IoFailure::Keep(error)) => Err(error),
            Err(IoFailure::Revoke(error)) => {
                self.release(true);
                Err(error)
            }
        })
    }

    fn resume(&self, request: &mut Request, token: WaitToken, cause: WaitCause) {
        let progress = request
            .open
            .as_mut()
            .unwrap()
            .downcast_mut::<Progress>()
            .unwrap();
        if progress.timer.0 == Some(token) {
            progress.timer.clear();
            if matches!(request.operation, Operation::Read { .. }) {
                CONSOLE.lock().rx.cancel(token);
                progress.rx_timed_out = cause == WaitCause::Timeout;
            }
        }
    }

    fn reset(&self, request: &mut Request, wait: Option<WaitToken>) {
        if let Some(token) = wait {
            CONSOLE.lock().rx.cancel(token);
        }
        let progress = request
            .open
            .as_mut()
            .unwrap()
            .downcast_mut::<Progress>()
            .unwrap();
        *progress = Progress::default();
    }

    fn transfer_len(&self, _read: bool, requested: usize) -> usize {
        requested.min(RX_CAPACITY)
    }
}

/// Restartable syscall-28 acquisition; drops its reservation if not installed.
pub(crate) struct OpenRaw {
    timer: Timer,
    session: Option<Session>,
    until: u64,
}

impl OpenRaw {
    /// Reserve admission atomically across CPUs; earlier text TX may drain.
    /// # Arguments
    /// * `read_ms` - Positive timeout for each raw read, in milliseconds.
    /// * `write_ms` - Milliseconds to wait for queue space per raw write.
    /// * `open_ms` - Milliseconds to drain all previous TX after reservation.
    /// # Returns
    /// Owned open intent. Wakes detached exact text waiters outside the console
    /// lock so interrupted reads can return EBUSY and release endpoint leases.
    /// No waiting or allocation.
    /// # Errors
    /// `EINVAL` for any timeout outside 1..=INT_MAX milliseconds;
    /// `EBUSY` while opening, active, or recovering; `EIO`
    /// if emergency output owns the transmitter.
    pub(crate) fn begin(read_ms: usize, write_ms: usize, open_ms: usize) -> Result<Self, Errno> {
        let (open, waiters) = Self::reserve(read_ms, write_ms, open_ms)?;
        for token in waiters.into_iter().flatten() {
            let _ = sched::complete_wait(token, WaitCause::Notified);
        }
        Ok(open)
    }

    pub(super) fn reserve(
        read_ms: usize,
        write_ms: usize,
        open_ms: usize,
    ) -> Result<(Self, Waiters), Errno> {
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
        let waiters = core::mem::take(&mut console.rx.waiters);
        let open = Self {
            timer: Timer::default(),
            session: Some(Session {
                id,
                emergency,
                read_ticks,
                write_ticks,
            }),
            until: time::now_counter().saturating_add(open_ticks),
        };
        Ok((open, waiters))
    }

    /// Check software drain and physical TX idle without waiting inline.
    /// # Arguments
    /// * `token` - Prepared exact syscall wait for a timed status recheck.
    /// # Returns
    /// A private bidirectional descriptor, or Pending with a timer armed.
    /// Allocates reusable staging only on acquisition in a task window.
    /// # Errors
    /// `ETIMEDOUT` if prior text cannot drain, `EIO` for emergency
    /// invalidation, `ENOTSUP` if no UART is configured, or endpoint `ENOMEM`.
    pub(crate) fn poll(&mut self, token: WaitToken) -> Poll<Result<Arc<Descriptor>, Errno>> {
        self.timer.clear();
        let session = self.session.as_ref().unwrap();
        if !emergency_unchanged(session.emergency) {
            return Poll::Ready(Err(errno::EIO));
        }
        let now = time::now_counter();
        if now >= self.until {
            return Poll::Ready(Err(errno::ETIMEDOUT));
        }
        let drained = {
            let mut line = CONSOLE.lock();
            if line.tx.wait_for_irq(token) {
                drop(line);
                self.timer.arm(token, self.until);
                return Poll::Pending;
            }
            line.tx.idle()
        };
        if drained {
            match tx_idle() {
                1 => {
                    let mut console = CONSOLE.lock();
                    if !emergency_unchanged(session.emergency) {
                        return Poll::Ready(Err(errno::EIO));
                    }
                    console.drain_rx(true);
                    console.rx.clear();
                    console.recover_until = 0;
                    console.raw_activity = false;
                    console.transition(Phase::Active {
                        id: session.id,
                        emergency: session.emergency,
                    });
                    drop(console);
                    let mut request = Request::new(Operation::Sync);
                    request.open = Some(Box::new(Progress::default()));
                    return Poll::Ready(Endpoint::descriptor(
                        Arc::new(self.session.take().unwrap()),
                        true,
                        true,
                        false,
                        request,
                    ));
                }
                0 => {}
                _ => return Poll::Ready(Err(errno::ENOTSUP)),
            }
        }
        self.timer.retry(token, now, self.until);
        Poll::Pending
    }
}
