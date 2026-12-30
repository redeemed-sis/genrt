//! Shared byte transport. Only the producer that primes an idle UART or the
//! CPU0 refill IRQ may feed the FIFO. Neither holds the line lock during TX.

use super::{Port, console_putc_polled, console_tx_barrier};
use crate::{
    errno::{self, Errno},
    sync::IrqSpinLockGuard,
    time,
};

pub(super) const RX_CAPACITY: usize = 2048;
pub(super) const TX_CAPACITY: usize = 32 * 1024;
const BATCH: usize = 64;
// Scheduling hint for a pump batch at the supported 115200 baud, 8N1.
// Time alone never implies idle: the port must confirm physical completion.
pub(super) fn drain_check() -> u64 {
    const BAUD: u64 = 115_200;
    const BITS_PER_BYTE: u64 = 10;
    let ms = (BATCH as u64 * BITS_PER_BYTE * 1000).div_ceil(BAUD);
    time::now_counter().saturating_add(time::ms_to_counts(ms))
}

#[cfg(not(test))]
unsafe extern "C" {
    fn arch_console_tx_interrupt(enabled: bool);
    fn arch_console_try_tx(byte: u8) -> i32;
    fn arch_console_tx_idle() -> i32;
    fn arch_console_receive(bytes: &mut [u8; BATCH], error: &mut bool) -> usize;
}

// The boot console binds these hooks to the architecture facade. Other
// ports can use their own registers without sharing queues or ownership.
pub(super) struct Hardware {
    pub receive: fn(&mut [u8; BATCH], &mut bool) -> usize,
    pub try_tx: fn(u8) -> i32,
    pub tx_idle: fn() -> i32,
    pub interrupt: fn(bool),
}

pub(super) static SYSTEM: Hardware = Hardware {
    receive,
    try_tx,
    tx_idle,
    interrupt,
};

fn receive(bytes: &mut [u8; BATCH], error: &mut bool) -> usize {
    #[cfg(not(test))]
    // SAFETY: serialized by the port lock, one bounded FIFO batch.
    unsafe {
        arch_console_receive(bytes, error)
    }
    #[cfg(test)]
    super::tests::receive(bytes, error)
}

fn interrupt(enabled: bool) {
    #[cfg(not(test))]
    // SAFETY: the configured port serializes interrupt mask changes.
    unsafe {
        arch_console_tx_interrupt(enabled);
    }
    #[cfg(test)]
    let _ = enabled;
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

fn tx_idle() -> i32 {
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
    Opening { id: u64, emergency: usize },
    Active { id: u64, emergency: usize },
}

pub(super) struct LineState {
    pub hardware: &'static Hardware,
    pub phase: Phase,
    pub epoch: u64,
    pub rx: Rx,
    pub tx: Tx,
    pub runtime: bool,
    pub recover_until: u64,
    pub raw_activity: bool,
}

impl LineState {
    pub(super) const fn new(hardware: &'static Hardware, input_limit: usize) -> Self {
        Self {
            hardware,
            phase: Phase::Text,
            epoch: 0,
            rx: Rx::new(input_limit),
            tx: Tx::new(hardware.interrupt),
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
    pub(super) fn drain_rx(&mut self, discard: bool) -> bool {
        let mut bytes = [0; BATCH];
        let mut error = false;
        let count = (self.hardware.receive)(&mut bytes, &mut error);
        if discard || (count == 0 && !error) {
            return false;
        }
        self.receive(&bytes[..count], error)
    }

    pub(super) fn receive(&mut self, bytes: &[u8], error: bool) -> bool {
        match self.phase {
            Phase::Text if self.recover_until == 0 || time::now_counter() >= self.recover_until => {
                // Only the alarm clears the deadline and wakes both queues.
                // RX may beat it, but must not strand a waiting text writer.
                self.rx.text(bytes)
            }
            Phase::Active { .. } => {
                self.raw_activity |= !bytes.is_empty() || error;
                self.rx.binary(bytes, error)
            }
            Phase::Text => {
                self.recover_until = deadline(time::now_counter(), super::raw::RECOVERY_SECONDS);
                false
            }
            Phase::Opening { .. } => false,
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
    input_limit: usize,
    health: Health,
    pub overflow_count: usize,
}

impl Rx {
    pub(super) const fn new(input_limit: usize) -> Self {
        assert!(input_limit <= RX_CAPACITY);
        Self {
            ring: Ring::new(),
            input_limit,
            health: Health::Clean,
            overflow_count: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.ring.len = 0;
        self.health = Health::Clean;
    }

    pub(super) fn unreported_loss(&self) -> bool {
        self.health == Health::Unreported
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

    pub(super) fn text(&mut self, bytes: &[u8]) -> bool {
        let count = bytes
            .len()
            .min(self.input_limit.saturating_sub(self.ring.len));
        let prefix = &bytes[..count];
        self.overflow_count = self
            .overflow_count
            .saturating_add(bytes.len() - prefix.len());
        !prefix.is_empty() && self.ring.push(prefix)
    }

    pub(super) fn binary(&mut self, bytes: &[u8], error: bool) -> bool {
        if !self.damaged() && (error || !self.ring.push(bytes)) {
            self.health = Health::Unreported;
            self.ring.len = 0;
        }
        self.damaged() || self.ready()
    }

    pub(super) fn ready(&self) -> bool {
        self.ring.len != 0
    }

    pub(super) fn read(&mut self, out: &mut [u8]) -> usize {
        let n = self.ring.peek(out);
        self.ring.consume(n);
        n
    }
}

pub(super) struct Tx {
    interrupt: fn(bool),
    pub ring: Ring<TX_CAPACITY>,
    // Smallest blocked write. A canceled waiter can only wake peers early.
    space_needed: usize,
    // Raw open drains all previous output. After close, pending raw bytes
    // therefore form a single prefix, even if the shell has already written.
    raw_prefix: usize,
    pub(super) failed: bool,
    pumping: bool,
    armed: bool,
}

impl Tx {
    pub(super) const fn new(interrupt: fn(bool)) -> Self {
        Self {
            interrupt,
            ring: Ring::new(),
            space_needed: usize::MAX,
            raw_prefix: 0,
            failed: false,
            pumping: false,
            armed: false,
        }
    }

    pub(super) fn idle(&self) -> bool {
        !self.pumping && self.ring.len == 0
    }

    pub(super) fn armed(&self) -> bool {
        self.armed
    }

    pub(super) fn available(&self) -> usize {
        TX_CAPACITY - self.ring.len
    }

    pub(super) fn has_space(&mut self, bytes: usize) -> bool {
        if TX_CAPACITY - self.ring.len >= bytes {
            return true;
        }
        self.space_needed = self.space_needed.min(bytes);
        false
    }

    fn arm(&mut self, enabled: bool) {
        if self.armed != enabled {
            self.armed = enabled;
            (self.interrupt)(enabled);
        }
    }

    pub(super) fn abort_raw(&mut self) {
        self.arm(false);
        self.ring.len = 0;
        self.raw_prefix = 0;
        self.space_needed = usize::MAX;
        self.failed = false;
    }
}

// Borrow a producer for one pump only. No driver stores a reference to
// the producer. A raw-only prime leaves any subsequent text to the IRQ.
pub(super) trait Encoder {
    fn transmit(&self, bytes: &[u8], emit: impl FnMut(u8) -> bool) -> usize;
    fn discard(&self);
}

pub(super) struct RawOnly;

impl Encoder for RawOnly {
    fn transmit(&self, _: &[u8], _: impl FnMut(u8) -> bool) -> usize {
        0
    }

    fn discard(&self) {}
}

// Ownership was checked under this guard. EAGAIN admits no prefix.
pub(super) fn enqueue(
    port: &'static Port,
    mut line: IrqSpinLockGuard<'static, LineState>,
    bytes: &[u8],
    output: &impl Encoder,
) -> Result<usize, Errno> {
    if !line.tx.ring.push(bytes) {
        return Err(errno::EAGAIN);
    }
    if matches!(line.phase, Phase::Active { .. }) {
        line.tx.raw_prefix = line.tx.ring.len;
        line.raw_activity = true;
    }
    prime(port, line, output);
    Ok(bytes.len())
}

// Claim the pump in the same critical section as enqueue. A delayed producer
// must never take responsibility for another session's first FIFO fill.
pub(super) fn prime(
    port: &'static Port,
    line: IrqSpinLockGuard<'static, LineState>,
    output: &impl Encoder,
) {
    if !line.tx.armed && !line.tx.pumping && line.tx.ring.len != 0 {
        drop(pump(port, line, output));
    }
}

// Signal only after pump returns the line lock and the caller drops it.
pub(super) fn refill(port: &'static Port, output: &impl Encoder) -> bool {
    let line = port.line.lock();
    if !line.tx.armed || line.tx.pumping {
        return false;
    }
    let mut line = pump(port, line, output);
    if !line.tx.armed || line.tx.available() >= line.tx.space_needed {
        line.tx.space_needed = usize::MAX;
        return true;
    }
    false
}

fn pump(
    port: &'static Port,
    mut line: IrqSpinLockGuard<'static, LineState>,
    output: &impl Encoder,
) -> IrqSpinLockGuard<'static, LineState> {
    line.tx.pumping = true;
    let runtime = line.runtime;
    let mut budget = BATCH;
    loop {
        // A fatal writer bypasses this lock. Stop refills for the active session.
        if let Phase::Active { emergency, .. } = line.phase {
            if !port.unchanged(emergency) {
                line.tx.ring.len = 0;
                line.tx.raw_prefix = 0;
                line.tx.failed = true;
                break;
            }
        }
        let hardware = line.hardware;
        let mut bytes = [0; BATCH];
        let count = line.tx.ring.peek(&mut bytes[..budget]);
        let raw = line.tx.raw_prefix.min(count);
        drop(line);
        let mut failed = false;
        let mut emit = |wire| {
            if runtime {
                if budget == 0 {
                    return false;
                }
                match (hardware.try_tx)(wire) {
                    1 => budget -= 1,
                    0 => return false,
                    _ => {
                        failed = true;
                        return false;
                    }
                }
            } else {
                // Boot precedes IRQ delivery; use the bounded polled backend.
                console_putc_polled(wire);
            }
            true
        };
        let mut sent = 0;
        while sent < raw && emit(bytes[sent]) {
            sent += 1;
        }
        if sent == raw && raw < count {
            sent += output.transmit(&bytes[raw..count], emit);
        }
        console_tx_barrier();
        line = port.line.lock();
        // Normal close preserves the prefix; revocation discards it. No new
        // raw session can start while this pump is outside the lock.
        if raw == 0 || line.tx.raw_prefix != 0 {
            // A second producer may have filled the ring while the pump
            // was outside the lock. A poller needs the very first slot.
            // A diagnostic prime cannot call the scheduler itself; its
            // remaining backlog guarantees a refill IRQ.
            if line.tx.available() == 0 {
                line.tx.space_needed = 1;
            }
            line.tx.ring.consume(sent);
            line.tx.raw_prefix -= sent.min(raw);
            if failed {
                line.tx.ring.len = 0;
                line.tx.raw_prefix = 0;
                output.discard();
                line.tx.failed = line.phase != Phase::Text;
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
