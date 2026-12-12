//! Shared byte transport. Only the producer that primes an idle UART or the
//! CPU0 refill IRQ may feed the FIFO. Neither holds the line lock during TX.

use super::{CONSOLE, Waiters, console_putc_polled, console_tx_barrier};
#[cfg(not(test))]
use crate::time::TimedEvent;
use crate::{
    errno::{self, Errno},
    sched::WaitToken,
    sync::IrqSpinLockGuard,
    time,
};
use core::task::Poll;

pub(super) const RX_CAPACITY: usize = 2048;
pub(super) const TX_CAPACITY: usize = 32 * 1024;
const BATCH: usize = 64;

#[cfg(not(test))]
unsafe extern "C" {
    fn arch_console_tx_interrupt(enabled: bool);
    fn arch_console_try_tx(byte: u8) -> i32;
    fn arch_console_tx_idle() -> i32;
    fn arch_console_receive(bytes: &mut [u8; BATCH], error: &mut bool) -> usize;
}

fn try_tx(byte: u8) -> i32 {
    #[cfg(not(test))]
    // SAFETY: the single pump owns normal output; backend never waits.
    unsafe {
        arch_console_try_tx(byte)
    }
    #[cfg(test)]
    super::tests::try_tx(byte)
}

pub(super) fn tx_idle() -> i32 {
    #[cfg(not(test))]
    // SAFETY: runtime architecture provides a side-effect-free status sample.
    unsafe {
        arch_console_tx_idle()
    }
    #[cfg(test)]
    super::tests::tx_idle()
}

pub(super) fn deadline(now: u64, seconds: u64) -> u64 {
    now.saturating_add(time::counter_freq_hz().saturating_mul(seconds))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Text,
    Opening(u64),
    Active { id: u64, emergency: usize },
}

pub(super) struct Transport {
    pub phase: Phase,
    pub epoch: u64,
    pub rx: Rx,
    pub tx: Tx,
    pub runtime: bool,
    pub recover_until: u64,
    pub raw_activity: bool,
}

impl Transport {
    pub(super) const fn new() -> Self {
        Self {
            phase: Phase::Text,
            epoch: 0,
            rx: Rx::new(),
            tx: Tx::new(),
            runtime: false,
            recover_until: 0,
            raw_activity: false,
        }
    }

    pub(super) fn transition(&mut self, phase: Phase) {
        self.phase = phase;
        self.epoch = self
            .epoch
            .checked_add(1)
            .expect("console: RX epoch exhausted");
    }

    // The IRQ and both ownership boundaries use the same short lock for
    // sampling the FIFO and routing it. There can be no old batch in flight.
    pub(super) fn drain_rx(&mut self, discard: bool) -> Waiters {
        let mut bytes = [0; BATCH];
        let mut error = false;
        #[cfg(not(test))]
        // SAFETY: caller owns the transport, with mapped UART registers.
        // Backend only reads/acks one bounded batch; it cannot re-enter.
        let count = unsafe { arch_console_receive(&mut bytes, &mut error) };
        #[cfg(test)]
        let count = super::tests::receive(&mut bytes, &mut error);
        if discard || (count == 0 && !error) {
            return Waiters::default();
        }
        self.receive(&bytes[..count], error)
    }

    pub(super) fn receive(&mut self, bytes: &[u8], error: bool) -> Waiters {
        match self.phase {
            Phase::Text if self.recover_until == 0 || time::now_counter() >= self.recover_until => {
                self.recover_until = 0;
                self.rx.text(bytes)
            }
            Phase::Active { .. } => {
                self.raw_activity |= !bytes.is_empty() || error;
                self.rx.binary(bytes, error, time::now_counter())
            }
            Phase::Text => {
                self.recover_until = deadline(time::now_counter(), super::raw::RECOVERY_SECONDS);
                Waiters::default()
            }
            Phase::Opening(_) => Waiters::default(),
        }
    }
}

pub(super) struct Ring<const N: usize> {
    bytes: [u8; N],
    head: usize,
    pub len: usize,
}

impl<const N: usize> Ring<N> {
    pub(super) const fn new() -> Self {
        Self {
            bytes: [0; N],
            head: 0,
            len: 0,
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() > N - self.len {
            return false;
        }
        let tail = (self.head + self.len) % N;
        let first = bytes.len().min(N - tail);
        self.bytes[tail..tail + first].copy_from_slice(&bytes[..first]);
        self.bytes[..bytes.len() - first].copy_from_slice(&bytes[first..]);
        self.len += bytes.len();
        true
    }

    fn peek(&self, out: &mut [u8]) -> usize {
        let n = out.len().min(self.len);
        let first = n.min(N - self.head);
        out[..first].copy_from_slice(&self.bytes[self.head..self.head + first]);
        out[first..n].copy_from_slice(&self.bytes[..n - first]);
        n
    }

    fn consume(&mut self, n: usize) {
        self.head = (self.head + n) % N;
        self.len -= n;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Health {
    Clean,
    Unreported,
    Reported,
}

pub(super) struct Rx {
    ring: Ring<RX_CAPACITY>,
    pub waiters: Waiters,
    // The exclusive endpoint has only one leased operation at a time.
    deadline: Option<u64>,
    health: Health,
    pub overflow_count: usize,
}

impl Rx {
    pub(super) const fn new() -> Self {
        Self {
            ring: Ring::new(),
            waiters: [None; super::KERNEL_THREAD_CAPACITY],
            deadline: None,
            health: Health::Clean,
            overflow_count: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.ring.len = 0;
        self.waiters = Waiters::default();
        self.deadline = None;
        self.health = Health::Clean;
    }

    pub(super) fn damaged(&self) -> bool {
        self.health != Health::Clean
    }

    // Surface loss once to either direction; keep TX available for cancellation.
    pub(super) fn check(&mut self, read: bool) -> Result<(), Errno> {
        match self.health {
            Health::Unreported => {
                self.health = Health::Reported;
                Err(errno::EIO)
            }
            Health::Reported if read => Err(errno::EIO),
            _ => Ok(()),
        }
    }

    pub(super) fn text(&mut self, bytes: &[u8]) -> Waiters {
        let count = bytes.len().min(super::STDIN_RX_CAPACITY - self.ring.len);
        self.overflow_count = self.overflow_count.saturating_add(bytes.len() - count);
        if count == 0 {
            return Waiters::default();
        }
        self.ring.push(&bytes[..count]);
        core::mem::take(&mut self.waiters)
    }

    pub(super) fn binary(&mut self, bytes: &[u8], error: bool, now: u64) -> Waiters {
        if !self.damaged() && (error || !self.ring.push(bytes)) {
            self.health = Health::Unreported;
            self.ring.len = 0;
        }
        if (self.damaged() || self.ring.len != 0) && self.deadline.is_some_and(|until| now < until)
        {
            self.deadline = None;
            return core::mem::take(&mut self.waiters);
        }
        Waiters::default()
    }

    pub(super) fn poll_read(
        &mut self,
        out: &mut [u8],
        wake: Option<WaitToken>,
        deadline: Option<u64>,
    ) -> Poll<Result<usize, Errno>> {
        let n = self.ring.peek(out);
        if n > 0 || out.is_empty() {
            self.ring.consume(n);
            return Poll::Ready(Ok(n));
        }
        let Some(token) = wake else {
            return Poll::Ready(Err(errno::EAGAIN));
        };
        self.waiters[token.thread().index()] = Some(token);
        self.deadline = deadline;
        Poll::Pending
    }

    pub(super) fn cancel(&mut self, token: WaitToken) {
        let slot = &mut self.waiters[token.thread().index()];
        if *slot == Some(token) {
            *slot = None;
            self.deadline = None;
        }
    }
}

pub(super) struct Tx {
    pub ring: Ring<TX_CAPACITY>,
    pub(super) waiters: Waiters,
    // Smallest blocked write. A canceled waiter can only wake peers early.
    space_needed: usize,
    // Raw open drains all previous output. After close, pending raw bytes
    // therefore form a single prefix, even if the shell has already written.
    raw_prefix: usize,
    // The head LF remains queued until both bytes of CRLF have been accepted.
    cr_sent: bool,
    pub(super) failed: bool,
    pumping: bool,
    armed: bool,
}

impl Tx {
    pub(super) const fn new() -> Self {
        Self {
            ring: Ring::new(),
            waiters: [None; super::KERNEL_THREAD_CAPACITY],
            space_needed: usize::MAX,
            raw_prefix: 0,
            cr_sent: false,
            failed: false,
            pumping: false,
            armed: false,
        }
    }

    pub(super) fn idle(&self) -> bool {
        !self.pumping && self.ring.len == 0
    }

    pub(super) fn wait_for_irq(&mut self, token: WaitToken) -> bool {
        if self.armed {
            self.waiters[token.thread().index()] = Some(token);
        }
        self.armed
    }

    fn wait_for_space(&mut self, token: WaitToken, bytes: usize) -> bool {
        if !self.wait_for_irq(token) {
            return false;
        }
        self.space_needed = self.space_needed.min(bytes);
        true
    }

    pub(super) fn cancel(&mut self, token: WaitToken) {
        let slot = &mut self.waiters[token.thread().index()];
        if *slot == Some(token) {
            *slot = None;
        }
    }

    fn arm(&mut self, enabled: bool) {
        if self.armed != enabled {
            self.armed = enabled;
            #[cfg(not(test))]
            // SAFETY: serialized mask changes on the configured UART, no polling.
            unsafe {
                arch_console_tx_interrupt(enabled);
            }
        }
    }

    pub(super) fn abort_raw(&mut self) {
        self.arm(false);
        self.ring.len = 0;
        self.raw_prefix = 0;
        self.space_needed = usize::MAX;
        self.cr_sent = false;
        self.waiters = Waiters::default();
        self.failed = false;
    }
}

// The caller checked line ownership under this same guard. Pending always
// means zero bytes submitted, so a restart never replays a prefix.
pub(super) fn enqueue(
    mut line: IrqSpinLockGuard<'static, Transport>,
    bytes: &[u8],
    wait: Option<(WaitToken, &mut Timer)>,
    until: Option<u64>,
) -> Poll<Result<usize, Errno>> {
    if line.tx.ring.push(bytes) {
        if matches!(line.phase, Phase::Active { .. }) {
            line.tx.raw_prefix = line.tx.ring.len;
            line.raw_activity = true;
        }
        prime(line);
        return Poll::Ready(Ok(bytes.len()));
    }
    let Some((token, timer)) = wait else {
        return Poll::Ready(Err(errno::EAGAIN));
    };
    let armed = line.tx.wait_for_space(token, bytes.len());
    drop(line);
    if !armed {
        // A concurrent prime may finish without arming the refill interrupt.
        timer.retry(token, time::now_counter(), until.unwrap_or(u64::MAX));
    } else if let Some(until) = until {
        timer.arm(token, until);
    }
    Poll::Pending
}

// Claim the pump in the same critical section as enqueue. A delayed producer
// must never take responsibility for another session's first FIFO fill.
pub(super) fn prime(line: IrqSpinLockGuard<'static, Transport>) {
    if !line.tx.armed && !line.tx.pumping && line.tx.ring.len != 0 {
        drop(pump(line));
    }
}

// Producers may log while holding other locks. Only the IRQ detaches TX
// waiters and the caller notifies them after the line lock has been dropped.
pub(super) fn refill() -> Waiters {
    let line = CONSOLE.lock();
    if !line.tx.armed || line.tx.pumping {
        return Waiters::default();
    }
    let mut line = pump(line);
    if !line.tx.armed || TX_CAPACITY - line.tx.ring.len >= line.tx.space_needed {
        line.tx.space_needed = usize::MAX;
        return core::mem::take(&mut line.tx.waiters);
    }
    Waiters::default()
}

fn pump(mut line: IrqSpinLockGuard<'static, Transport>) -> IrqSpinLockGuard<'static, Transport> {
    line.tx.pumping = true;
    let runtime = line.runtime;
    let mut budget = BATCH;
    loop {
        // A fatal writer bypasses this lock. Stop refills for the active session.
        if let Phase::Active { emergency, .. } = line.phase {
            if !super::raw::emergency_unchanged(emergency) {
                line.tx.ring.len = 0;
                line.tx.raw_prefix = 0;
                line.tx.failed = true;
                break;
            }
        }
        let mut bytes = [0; BATCH];
        let count = line.tx.ring.peek(&mut bytes[..budget]);
        let raw = line.tx.raw_prefix.min(count);
        let mut cr_sent = line.tx.cr_sent;
        drop(line);
        let mut sent = 0;
        let mut failed = false;
        while sent < count && budget != 0 {
            let byte = bytes[sent];
            let insert_cr = sent >= raw && byte == b'\n' && !cr_sent;
            let wire = if insert_cr { b'\r' } else { byte };
            if runtime {
                match try_tx(wire) {
                    1 => {}
                    0 => break,
                    _ => {
                        failed = true;
                        break;
                    }
                }
                budget -= 1;
            } else {
                // Boot precedes IRQ delivery; use the bounded polled backend.
                console_putc_polled(wire);
            }
            cr_sent = insert_cr;
            if !insert_cr {
                sent += 1;
            }
        }
        console_tx_barrier();
        line = CONSOLE.lock();
        // Normal close preserves the prefix; revocation discards it. No new
        // raw session can start while this pump is outside the lock.
        if raw == 0 || line.tx.raw_prefix != 0 {
            line.tx.ring.consume(sent);
            line.tx.raw_prefix -= sent.min(raw);
            line.tx.cr_sent = cr_sent;
            if failed {
                line.tx.ring.len = 0;
                line.tx.raw_prefix = 0;
                line.tx.cr_sent = false;
                line.tx.failed = matches!(line.phase, Phase::Active { .. });
            }
        }
        if line.tx.ring.len == 0 || sent < count || budget == 0 {
            break;
        }
    }
    let pending = line.tx.ring.len != 0;
    line.tx.pumping = false;
    line.tx.arm(pending);
    line
}

#[derive(Default)]
pub(super) struct Timer(pub Option<WaitToken>);

impl Timer {
    pub(super) fn arm(&mut self, token: WaitToken, until: u64) {
        debug_assert!(self.0.is_none());
        self.0 = Some(token);
        #[cfg(not(test))]
        time::schedule_event(until, TimedEvent::wait_deadline(token));
        #[cfg(test)]
        super::tests::ARMED_UNTIL.set(until);
    }

    // Neither port signals the final stop bit. Only recheck the shift
    // register (or a simultaneous prime) once the IRQ queue is gone.
    pub(super) fn retry(&mut self, token: WaitToken, now: u64, until: u64) {
        const IDLE_RECHECK_US: u64 = 100;
        let next =
            now.saturating_add(time::counter_freq_hz().div_ceil(1_000_000 / IDLE_RECHECK_US));
        self.arm(token, until.min(next));
    }

    pub(super) fn clear(&mut self) {
        if let Some(_token) = self.0.take() {
            CONSOLE.lock().tx.cancel(_token);
            #[cfg(not(test))]
            time::cancel_event(TimedEvent::wait_deadline(_token));
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.clear();
    }
}
