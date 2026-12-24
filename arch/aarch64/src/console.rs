//! Runtime console ABI facade; register access belongs to platform UARTs.
//!
//! QEMU uses its PL011 backend; Raspberry Pi adopts the firmware-selected
//! PL011 or mini UART.

use crate::platform::uart::runtime as backend;
use kernel::{console, irq};

/// Initialize the runtime console through the platform UART backend.
///
/// # Arguments
/// None; boot must first publish the platform UART configuration.
///
/// # Returns
/// Returns nothing; an unconfigured UART is a no-op. Concurrent initialization
/// may spin until the initializing CPU completes. Allocates nothing.
#[unsafe(no_mangle)]
pub extern "C" fn arch_console_init_once() {
    backend::init_once();
}

/// Send a raw byte through the runtime console backend.
///
/// # Arguments
/// * `c` - Byte to transmit. Caller owns output serialization.
///
/// # Returns
/// Returns nothing; an unconfigured UART drops the byte. Polling is bounded,
/// with no allocation, scheduler handoff, or newline translation.
#[unsafe(no_mangle)]
pub extern "C" fn arch_console_putc_polled(c: u8) {
    backend::putc_polled(c);
}

/// Complete prior local MMIO writes before releasing software TX ownership.
/// # Returns
/// Nothing. Orders Device accesses across CPU handoff; does not poll the UART.
#[unsafe(no_mangle)]
pub extern "C" fn arch_console_tx_barrier() {
    // SAFETY: DSB orders prior Device writes; it does not change CPU state.
    unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) }
}

/// Enable or mask TX refill on the already routed CPU0 UART interrupt.
/// # Arguments
/// * `enabled` - True for refill, false for receive-only.
/// # Returns
/// Nothing. Bounded MMIO only; transport serializes mask changes.
#[unsafe(no_mangle)]
pub extern "C" fn arch_console_tx_interrupt(enabled: bool) {
    backend::tx_interrupt(enabled);
    arch_console_tx_barrier();
}

/// Attempt one untranslated TX admission with no polling, allocation or handoff.
/// # Arguments
/// * `byte` - Byte to enqueue unchanged; caller owns the transmitter.
/// # Returns
/// 1 for accepted, 0 for FIFO full, -1 for no configured UART.
#[unsafe(no_mangle)]
pub extern "C" fn arch_console_try_tx(byte: u8) -> i32 {
    backend::try_tx(byte).map_or(-1, i32::from)
}

/// Sample whether both the UART FIFO and shift register have drained.
/// # Returns
/// 1 for idle, 0 for busy, -1 for no UART. No wait or allocation.
#[unsafe(no_mangle)]
pub extern "C" fn arch_console_tx_idle() -> i32 {
    backend::tx_idle().map_or(-1, i32::from)
}

/// Drain a single hardware FIFO batch, including receive error status.
///
/// # Arguments
/// * `bytes` - Exclusive staging for at most 64 untranslated bytes.
/// * `error` - Set when the UART reported a framing or overrun error.
/// # Returns
/// Number of received bytes. The transport serializes FIFO reads and
/// ownership transitions. No allocation, waiting or scheduler calls.
#[unsafe(no_mangle)]
pub extern "C" fn arch_console_receive(bytes: &mut [u8; 64], error: &mut bool) -> usize {
    let (count, failed) = backend::receive(bytes);
    *error = failed;
    count
}

struct Console(fn() -> bool);
impl irq::IrqHandler for Console {
    fn handle_irq(&self) -> irq::IrqResult {
        if !(self.0)() {
            return irq::IrqResult::NotMine;
        }
        console::on_uart_irq();
        irq::IrqResult::Handled
    }
}

/// # Arguments
/// * `irq` - Validated input of the already selected console.
/// # Returns
/// Success once RX and TX refill can use the registered handler. CPU0 boot
/// only, IRQs masked. No allocation; the line stays owned for kernel life.
/// # Errors
/// Registration or controller error before the console becomes live.
pub(crate) fn register(irq: irq::DeviceIrq) -> Result<(), irq::IrqError> {
    let registration = register_handler(irq)?;
    backend::enable_rx_interrupts();
    registration.enable()
}

fn register_handler(irq: irq::DeviceIrq) -> Result<irq::IrqRegistration, irq::IrqError> {
    #[cfg(feature = "platform-raspberrypi-3b-plus")]
    if backend::uses_mini() {
        static AUX: Console = Console(backend::mini_pending);
        return irq::register_shared(irq, &AUX);
    }
    static DEDICATED: Console = Console(|| true);
    irq::register(irq, &DEDICATED)
}
