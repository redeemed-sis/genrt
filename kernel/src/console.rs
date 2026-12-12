use crate::{
    config::KERNEL_THREAD_CAPACITY,
    errno::{self, Errno},
    fs::{
        backend::{Operation, Reply, Request},
        fd::FdTable,
        io::{Endpoint, IoObject},
    },
    sched::{self, WaitCause, WaitToken},
    sync::IrqSpinLock,
};
use alloc::{boxed::Box, sync::Arc};
use core::{
    fmt::{self, Write},
    sync::atomic::{AtomicUsize, Ordering},
    task::Poll,
};

mod raw;
#[cfg(test)]
mod tests;
mod transport;

pub(crate) use raw::OpenRaw;
use transport::{Phase, Ring, TX_CAPACITY, Timer, Transport};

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
type Waiters = [Option<WaitToken>; KERNEL_THREAD_CAPACITY];

static CONSOLE: IrqSpinLock<Transport> = IrqSpinLock::new(Transport::new());

/// Hand off from boot polling to the CPU0 UART refill interrupt.
/// # Returns
/// Nothing. Called once before the scheduler enables IRQs; no allocation or wait.
pub(crate) fn enable_tx_irqs() {
    CONSOLE.lock().runtime = true;
}

static EMERGENCY_GENERATION: AtomicUsize = AtomicUsize::new(0);
static EMERGENCY_WRITERS: AtomicUsize = AtomicUsize::new(0);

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
    matches!(enqueue_text(bytes, None, None), Poll::Ready(Ok(_)))
}

// Diagnostics cannot wait. A descriptor can wait for admission, but never
// needs a restart once the queue owns its bytes.
fn enqueue_text(
    bytes: &[u8],
    mut timer: Option<&mut Timer>,
    wake: Option<WaitToken>,
) -> Poll<Result<usize, Errno>> {
    console_init_once();
    let line = CONSOLE.lock();
    if line.phase != Phase::Text {
        return Poll::Ready(Err(errno::EBUSY));
    }
    // Only an abandoned or damaged raw transfer delays the shell prompt.
    let until = line.recover_until;
    if let Some(timer) = timer.as_mut()
        && until != 0
        && crate::time::now_counter() < until
    {
        drop(line);
        let Some(token) = wake else {
            return Poll::Ready(Err(errno::EAGAIN));
        };
        timer.arm(token, until);
        return Poll::Pending;
    }
    transport::enqueue(line, bytes, wake.zip(timer), None)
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
    let mut console = CONSOLE.lock();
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
    transport::prime(console);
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
    EMERGENCY_WRITERS.fetch_add(1, Ordering::SeqCst);
    invalidate_raw_uart();
    console_init_once();
    let _ = EmergencyWriter.write_fmt(args);
    console_tx_barrier();
    EMERGENCY_WRITERS.fetch_sub(1, Ordering::SeqCst);
}

/// Invalidate any concurrently opening or active raw UART session.
///
/// # Returns
/// Nothing. Fatal and emergency paths call this without locks, allocation or
/// scheduling. The raw owner observes the change before further successful
/// I/O; a blocked read observes it no later than its existing deadline.
pub fn invalidate_raw_uart() {
    EMERGENCY_GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// Service the combined CPU0 UART interrupt.
/// # Returns
/// Nothing. RX routing and TX refill are bounded and allocation-free.
/// Only exact waiter identities leave the transport lock for notification.
pub fn on_uart_irq() {
    let readers = CONSOLE.lock().drain_rx(false);
    let writers = transport::refill();
    for token in readers.into_iter().chain(writers).flatten() {
        let _ = sched::complete_wait(token, WaitCause::Notified);
    }
}

struct Uart;

// A reservation invalidates even a notified read that runs after text resumes.
struct StdinRead {
    waiting_epoch: Option<u64>,
}

fn stdin_read(request: &mut Request, wake: Option<WaitToken>) -> Poll<Result<usize, Errno>> {
    let read = request
        .open
        .as_mut()
        .unwrap()
        .downcast_mut::<StdinRead>()
        .unwrap();
    let mut console = CONSOLE.lock();
    let epoch = console.epoch;
    if !matches!(console.phase, Phase::Text)
        || read.waiting_epoch.is_some_and(|previous| previous != epoch)
    {
        return Poll::Ready(Err(errno::EBUSY));
    }
    let result = console.rx.poll_read(&mut request.buffer, wake, None);
    if result.is_pending() {
        read.waiting_epoch = Some(epoch);
    }
    result
}

impl IoObject for Uart {
    fn poll(&self, request: &mut Request, wake: Option<WaitToken>) -> Poll<Result<Reply, Errno>> {
        let result = match request.operation {
            Operation::Read { .. } => stdin_read(request, wake),
            Operation::Write { .. } => {
                let timer = request
                    .open
                    .as_mut()
                    .unwrap()
                    .downcast_mut::<Timer>()
                    .unwrap();
                timer.clear();
                enqueue_text(&request.buffer, Some(timer), wake)
            }
            _ => return Poll::Ready(Err(errno::EINVAL)),
        };
        result.map_ok(|count| Reply::Io { count, next: 0 })
    }

    fn reset(&self, request: &mut Request, wait: Option<WaitToken>) {
        if let Some(timer) = request
            .open
            .as_mut()
            .and_then(|state| state.downcast_mut::<Timer>())
        {
            timer.clear();
            if let Some(token) = wait {
                CONSOLE.lock().tx.cancel(token);
            }
        }
        if let Some(read) = request
            .open
            .as_mut()
            .and_then(|state| state.downcast_mut::<StdinRead>())
        {
            read.waiting_epoch = None;
            if let Some(token) = wait {
                CONSOLE.lock().rx.cancel(token);
            }
        }
    }

    fn transfer_len(&self, read: bool, requested: usize) -> usize {
        if read {
            requested.min(STDIN_RX_CAPACITY)
        } else {
            requested.min(TX_CAPACITY)
        }
    }
}

/// Stage ordinary replaceable UART descriptors 0/1/2 before process publication.
/// # Returns
/// Table owning stdin (read), stdout and stderr (write); allocates reusable
/// requests in task context, without holding a process lock or blocking.
/// # Errors
/// `ENOMEM` if endpoint staging cannot be reserved.
pub(crate) fn stdio() -> Result<FdTable, Errno> {
    let object: Arc<dyn IoObject> = Arc::new(Uart);
    let mut table = FdTable::new();
    for fd in 0..3 {
        let mut request = Request::new(Operation::Sync);
        if fd == 0 {
            request.open = Some(Box::new(StdinRead {
                waiting_epoch: None,
            }));
        } else {
            request.open = Some(Box::new(Timer::default()));
        }
        let mut descriptor = Some(Endpoint::descriptor(
            object.clone(),
            fd == 0,
            fd != 0,
            true,
            request,
        )?);
        table
            .install(&mut descriptor)
            .expect("console: stdio slots");
    }
    Ok(table)
}
