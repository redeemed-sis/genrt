use crate::{
    device::{Access, DeviceId, DeviceKind, Registry},
    errno::Errno,
    sync::{IrqSpinLock, WaitQueue},
};
use alloc::sync::Arc;
use core::{
    fmt::{self, Write},
    sync::atomic::{AtomicUsize, Ordering},
};

mod device;
mod raw;
#[cfg(test)]
mod tests;
mod transport;

use transport::{Phase, Ring, TX_CAPACITY, Transport};

#[cfg(not(test))]
unsafe extern "C" {
    fn arch_console_init_once();
    fn arch_console_putc_polled(c: u8);
    fn arch_console_tx_barrier();
}

// Host-only scheduler/unit tests link the generic kernel without the AArch64
// console object. These no-op ABI stubs keep diagnostics side-effect free.
#[cfg(test)]
#[unsafe(no_mangle)]
extern "C" fn arch_console_init_once() {}

#[cfg(test)]
#[unsafe(no_mangle)]
extern "C" fn arch_console_putc_polled(_c: u8) {}

#[inline]
fn console_init_once() {
    #[cfg(not(test))]
    // SAFETY: the selected architecture provides the console backend.
    unsafe {
        arch_console_init_once();
    }
    #[cfg(test)]
    arch_console_init_once();
}

#[inline]
fn console_putc_polled(c: u8) {
    #[cfg(not(test))]
    // SAFETY: the selected architecture provides the console backend.
    unsafe {
        arch_console_putc_polled(c);
    }
    #[cfg(test)]
    arch_console_putc_polled(c);
}

fn console_tx_barrier() {
    #[cfg(not(test))]
    // SAFETY: this only orders the caller's prior UART Device writes.
    unsafe {
        arch_console_tx_barrier();
    }
}

/// Natural maximum currently available stdin data, not a usercopy byte limit.
pub(crate) const STDIN_RX_CAPACITY: usize = 256;
struct Port {
    line: IrqSpinLock<Transport>,
    rx_ready: WaitQueue,
    tx_ready: WaitQueue,
    generation: AtomicUsize,
    emergency_writers: AtomicUsize,
    alarm: crate::time::Alarm,
}

impl Port {
    const fn new(hw: &'static transport::Hardware, alarm: crate::time::Alarm) -> Self {
        Self {
            line: IrqSpinLock::new(Transport::new(hw)),
            rx_ready: WaitQueue::new(),
            tx_ready: WaitQueue::new(),
            generation: AtomicUsize::new(0),
            emergency_writers: AtomicUsize::new(0),
            alarm,
        }
    }

    fn unchanged(&self, generation: usize) -> bool {
        self.emergency_writers.load(Ordering::SeqCst) == 0
            && self.generation.load(Ordering::SeqCst) == generation
    }

    fn notify(&self) {
        self.rx_ready.wake_all();
        self.tx_ready.wake_all();
    }
}

static CONSOLE: Port = Port::new(&transport::SYSTEM, crate::time::Alarm::Uart0);

/// Register two independent devfs identities backed by one physical line.
/// # Arguments
/// * `registry` - Boot registry before the initial process opens stdio.
/// # Returns
/// Success after both names are visible. Task context; may allocate and sleep.
/// # Errors
/// Returns registry admission or allocation errors.
pub(crate) fn register(registry: &Registry) -> Result<(), Errno> {
    for (name, id, terminal) in [
        ("console", DeviceId { major: 5, minor: 1 }, true),
        ("uart0", DeviceId { major: 4, minor: 0 }, false),
    ] {
        registry.insert(
            name,
            id,
            DeviceKind::Character,
            Access::ReadWrite,
            Arc::new(device::Uart {
                port: &CONSOLE,
                terminal,
            }),
        )?;
    }
    Ok(())
}

/// Hand off from boot polling to the CPU0 UART refill interrupt.
/// # Returns
/// Nothing. Called once before the scheduler enables IRQs; no allocation or wait.
pub(crate) fn enable_tx_irqs() {
    CONSOLE.line.lock().runtime = true;
}

struct QueueWriter<'a> {
    queue: &'a mut Ring<TX_CAPACITY>,
    accepted: bool,
}

impl Write for QueueWriter<'_> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        if self.accepted && self.queue.push(value.as_bytes()) {
            Ok(())
        } else {
            self.accepted = false;
            Err(fmt::Error)
        }
    }
}

#[cfg(not(test))]
struct EmergencyWriter;

#[cfg(not(test))]
impl Write for EmergencyWriter {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        for byte in value.bytes() {
            if byte == b'\n' {
                console_putc_polled(b'\r');
            }
            console_putc_polled(byte);
        }
        Ok(())
    }
}

#[inline]
pub fn putc(c: u8) {
    write_bytes(core::slice::from_ref(&c));
}

pub fn puts(s: &str) {
    write_bytes(s.as_bytes());
}

/// Write one byte slice as an indivisible normal console message.
///
/// # Arguments
///
/// * `bytes` - Bytes to write to the architecture console. Newline bytes are
///   expanded to CRLF by the FIFO pump outside the queue lock.
///
/// # Returns
///
/// Returns after enqueueing the complete message and priming the UART.
/// The operation allocates nothing; local IRQs are masked only while
/// copying into the bounded queue, never while polling UART hardware. A full
/// queue drops the complete diagnostic message rather than interleaving it.
pub fn write_bytes(bytes: &[u8]) {
    let _ = try_write_bytes(bytes);
}

/// Try to enqueue one complete console slice without dropping accepted bytes.
/// # Arguments
/// * `bytes` - Bounded message; larger than queue capacity is rejected intact.
/// # Returns
/// True only when every byte was enqueued. False means no byte was accepted
/// because the queue is full or reserved for raw I/O.
/// Allocation-free; queue copying briefly masks IRQs, UART drain does not.
pub(crate) fn try_write_bytes(bytes: &[u8]) -> bool {
    console_init_once();
    let line = CONSOLE.line.lock();
    line.phase == Phase::Text && transport::enqueue(&CONSOLE, line, bytes).is_ok()
}

/// Try to format one indivisible normal console message.
///
/// # Arguments
///
/// * `args` - Borrowed formatting arguments written without heap allocation.
///
/// # Returns
///
/// Returns `true` after atomically enqueueing the complete message, or `false`
/// when bounded queue capacity is unavailable. FIFO submission happens outside
/// the queue lock with local IRQ delivery restored. Raw reservation discards
/// normal diagnostics without formatting or accumulating a backlog.
pub(crate) fn try_write_fmt(args: fmt::Arguments<'_>) -> bool {
    console_init_once();
    let mut console = CONSOLE.line.lock();
    if console.phase != Phase::Text {
        return false;
    }
    let queue = &mut console.tx.ring;
    let original_len = queue.len;
    let mut writer = QueueWriter {
        queue,
        accepted: true,
    };
    if writer.write_fmt(args).is_err() || !writer.accepted {
        queue.len = original_len;
        return false;
    }
    transport::prime(&CONSOLE, console);
    true
}

/// Write emergency diagnostics without acquiring the logging serializer.
///
/// This is the panic/re-entrant logging fallback. Output may interleave with a
/// normal message, but it never waits on the logging lock and never allocates.
/// # Arguments
/// * `args` - Bounded fatal diagnostic to format directly on the UART.
/// # Returns
/// Nothing; polls with a bounded per-byte limit even with IRQ delivery off.
#[cfg(not(test))]
pub fn emergency_write(args: fmt::Arguments<'_>) {
    CONSOLE.emergency_writers.fetch_add(1, Ordering::SeqCst);
    invalidate_raw_uart();
    // Initialization may be the code we interrupted. Never wait for it.
    let _ = EmergencyWriter.write_fmt(args);
    console_tx_barrier();
    CONSOLE.emergency_writers.fetch_sub(1, Ordering::SeqCst);
}

/// Invalidate any concurrently opening or active raw UART session.
///
/// # Returns
/// Nothing. Fatal and emergency paths call this without locks, allocation or
/// scheduling. The raw owner observes the change before further successful
/// I/O. Fatal paths cannot depend on scheduler or line lock availability.
pub fn invalidate_raw_uart() {
    CONSOLE.generation.fetch_add(1, Ordering::SeqCst);
}

/// Service the combined CPU0 UART interrupt.
/// # Returns
/// Nothing. Bounded and allocation-free. Publish after releasing the line.
pub fn on_uart_irq() {
    CONSOLE.interrupt();
}

/// Process a one-shot console notification outside timer ownership.
/// # Returns
/// Nothing. IRQ context, bounded, no allocation or blocking.
pub(crate) fn on_alarm() {
    CONSOLE.advance();
}

impl Port {
    fn interrupt(&'static self) {
        let (readers, loss) = {
            let mut line = self.line.lock();
            let readers = line.drain_rx(false);
            (readers, line.rx.unreported_loss())
        };
        let writers = transport::refill(self);
        if writers && {
            let line = self.line.lock();
            matches!(line.phase, Phase::Opening { .. }) && !line.tx.armed()
        } {
            // The final FIFO fill need not produce a transmitter-idle IRQ.
            // Activation discards stale input; keep that second RX batch
            // outside this IRQ's receive budget.
            self.alarm_at(transport::drain_check());
        }
        if writers || loss {
            self.tx_ready.wake_all();
        }
        if readers || (writers && self.line.lock().tx.failed) {
            self.rx_ready.wake_all();
        }
    }
}
