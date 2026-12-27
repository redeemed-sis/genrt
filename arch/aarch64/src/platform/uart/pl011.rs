//! Shared PL011 register operations and the QEMU runtime UART adapter.

use crate::mmio::{mmio_read32, mmio_write32};

const FR_TXFF: u32 = 1 << 5;
const FR_RXFE: u32 = 1 << 4;
const FR_BUSY: u32 = 1 << 3;
const CR_UARTEN: u32 = 1 << 0;
const CR_TXE: u32 = 1 << 8;
const CR_RXE: u32 = 1 << 9;
#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
const LCR_H_FEN: u32 = 1 << 4;
const LCR_H_WLEN_8: u32 = 0b11 << 5;
const IMSC_RXIM: u32 = 1 << 4;
const IMSC_TXIM: u32 = 1 << 5;
const IMSC_RTIM: u32 = 1 << 6;
const ICR_RXIC: u32 = 1 << 4;
const ICR_RTIC: u32 = 1 << 6;
const RX_ERROR_IRQS: u32 = 0xf << 7;
#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
const MAX_TX_SPINS: usize = 4096;

const DR: usize = 0x00;
const RSR_ECR: usize = 0x04;
const FR: usize = 0x18;
#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
const IBRD: usize = 0x24;
#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
const FBRD: usize = 0x28;
const LCR_H: usize = 0x2c;
const CR: usize = 0x30;
const IMSC: usize = 0x38;
const RIS: usize = 0x3c;
const ICR: usize = 0x44;
#[cfg(any(test, feature = "platform-raspberrypi-3b-plus"))]
const CR_CTSEN: u32 = 1 << 15;
#[cfg(any(test, feature = "platform-raspberrypi-3b-plus"))]
const LCR_H_BREAK_PARITY_TWO_STOP: u32 = 1 | (1 << 1) | (1 << 3);

/// Shared PL011 register operations for DT-selected QEMU and Pi UARTs.
#[derive(Copy, Clone)]
pub(super) struct Device {
    base: usize,
}

impl Device {
    pub(super) const fn new(base: usize) -> Self {
        Self { base }
    }

    /// Check the firmware transmitter without changing its baud or pinmux.
    /// Returns true only for enabled 8N1 TX without CTS flow control.
    #[cfg(any(test, feature = "platform-raspberrypi-3b-plus"))]
    pub(super) unsafe fn adopted_8n1(self) -> bool {
        // SAFETY: caller supplies a mapped PL011 Device MMIO base.
        unsafe {
            let control = mmio_read32(self.base + CR);
            let line = mmio_read32(self.base + LCR_H);
            control & (CR_UARTEN | CR_TXE | CR_CTSEN) == CR_UARTEN | CR_TXE
                && line & (LCR_H_WLEN_8 | LCR_H_BREAK_PARITY_TWO_STOP) == LCR_H_WLEN_8
        }
    }

    /// Program the QEMU UART; Pi intentionally never calls this.
    /// No arguments or return value beyond the mapped device base.
    #[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
    pub(super) unsafe fn initialize_8n1(self) {
        // SAFETY: caller exclusively owns this mapped PL011 during boot.
        unsafe {
            mmio_write32(self.base + CR, 0);
            mmio_write32(self.base + ICR, 0x7ff);
            mmio_write32(self.base + IMSC, 0);
            mmio_write32(self.base + IBRD, 13);
            mmio_write32(self.base + FBRD, 1);
            mmio_write32(self.base + LCR_H, LCR_H_FEN | LCR_H_WLEN_8);
            mmio_write32(self.base + CR, CR_UARTEN | CR_TXE | CR_RXE);
        }
    }

    /// Enable the receiver on a firmware-configured PL011; preserve all
    /// other control bits. No return value; boot-only with mapped Device MMIO.
    #[cfg(feature = "platform-raspberrypi-3b-plus")]
    pub(super) unsafe fn enable_receiver(self) {
        // SAFETY: caller exclusively owns this mapped PL011 configuration.
        unsafe {
            mmio_write32(self.base + CR, mmio_read32(self.base + CR) | CR_RXE);
        }
    }

    /// Enable and clear RX/timeout interrupts without changing line settings.
    /// No arguments or return value beyond the mapped device base.
    pub(super) unsafe fn enable_rx_interrupts(self) {
        // SAFETY: caller owns this mapped PL011 interrupt configuration.
        unsafe {
            mmio_write32(self.base + RSR_ECR, 0);
            mmio_write32(self.base + ICR, ICR_RXIC | ICR_RTIC | RX_ERROR_IRQS);
            self.tx_interrupt(false);
        }
    }

    // The console owns IMSC. Mask rather than clearing TXIC: a threshold
    // crossing during the refill must still be visible when we unmask.
    pub(super) unsafe fn tx_interrupt(self, enabled: bool) {
        let rx = IMSC_RXIM | IMSC_RTIM | RX_ERROR_IRQS;
        let tx = if enabled { IMSC_TXIM } else { 0 };
        // SAFETY: caller serializes access to the mapped interrupt mask.
        unsafe { mmio_write32(self.base + IMSC, rx | tx) };
    }

    /// Attempt one FIFO write without polling.
    /// # Arguments
    /// * `byte` - Untranslated byte to enqueue.
    /// # Returns
    /// True if accepted, false if the FIFO is full. No allocation.
    /// # Safety
    /// Caller owns TX on this mapped PL011.
    pub(super) unsafe fn try_tx(self, byte: u8) -> bool {
        // SAFETY: caller supplies a mapped PL011 Device MMIO base.
        unsafe {
            if mmio_read32(self.base + FR) & FR_TXFF != 0 {
                return false;
            }
            self.write_data(byte);
        }
        true
    }

    // Caller owns the mapped transmitter and has checked FIFO space or
    // explicitly requested the QEMU bring-up fallback.
    unsafe fn write_data(self, byte: u8) {
        // SAFETY: caller supplies a mapped PL011 Device MMIO base.
        unsafe { mmio_write32(self.base + DR, u32::from(byte)) };
    }

    /// Sample TX drain without polling.
    /// # Returns
    /// True only when the last stop bit has left the UART.
    /// # Safety
    /// The caller retains the mapped PL011 Device MMIO base.
    pub(super) unsafe fn tx_idle(self) -> bool {
        // SAFETY: caller supplies a mapped PL011 Device MMIO base.
        unsafe { mmio_read32(self.base + FR) & FR_BUSY == 0 }
    }

    /// Collect bytes and UARTDR/UARTRSR receive errors without allocating.
    /// # Arguments
    /// * `out` - Bounded IRQ or discard staging.
    /// # Returns
    /// Byte count and whether framing, parity, break, or overrun was seen.
    /// # Safety
    /// Caller serializes reads and error acknowledgement for this mapped UART.
    pub(super) unsafe fn receive(self, out: &mut [u8]) -> (usize, bool) {
        // SAFETY: caller owns the mapped PL011 FIFO and RX acknowledgement.
        unsafe {
            let mut count = 0;
            let mut error = mmio_read32(self.base + RSR_ECR) & 0xf != 0;
            for byte in out {
                if mmio_read32(self.base + FR) & FR_RXFE != 0 {
                    break;
                }
                let word = mmio_read32(self.base + DR);
                *byte = word as u8;
                count += 1;
                error |= word & (0xf << 8) != 0;
            }
            let errors = mmio_read32(self.base + RIS) & RX_ERROR_IRQS;
            error |= errors != 0 || mmio_read32(self.base + RSR_ECR) & 0xf != 0;
            if error {
                mmio_write32(self.base + ICR, errors);
                mmio_write32(self.base + RSR_ECR, 0);
            }
            // FIFO level and emptying retire RX/timeout naturally. Leaving
            // them armed also preserves a continuation if the batch filled.
            (count, error)
        }
    }

    /// Wait for the adopted transmitter to become idle. Test-only.
    #[cfg(test)]
    pub(super) unsafe fn drain_tx(self) {
        // SAFETY: caller supplies a mapped PL011 Device MMIO base.
        unsafe { while !self.tx_idle() {} }
    }
}

#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
mod qemu_runtime {
    use super::*;
    use crate::{mmu::phys_to_hva, platform::DeviceRange};
    use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

    const UART_UNINITIALIZED: u8 = 0;
    const UART_INITIALIZING: u8 = 1;
    const UART_READY: u8 = 2;

    static UART_INIT_STATE: AtomicU8 = AtomicU8::new(UART_UNINITIALIZED);
    static PL011_BASE: AtomicUsize = AtomicUsize::new(0);

    /// Publish and initialize PL011 before runtime console use.
    ///
    /// # Arguments
    /// * `range` - Exact decoded PL011 registers, validated within the Device map.
    ///
    /// # Returns
    /// Returns nothing; an empty range leaves the existing configuration unchanged.
    /// Boot must call this before concurrent console use. No allocation occurs.
    pub(crate) fn configure_from_range(range: DeviceRange) {
        if range.is_present() {
            PL011_BASE.store(phys_to_hva(range.start as usize), Ordering::Release);
            UART_INIT_STATE.store(UART_UNINITIALIZED, Ordering::Release);
            // Make early diagnostics possible without lazy init on a fatal path.
            init_once();
        }
    }

    /// Initialize the published PL011 once, without allocation.
    ///
    /// # Arguments
    /// None; uses the base published by `configure_from_range`.
    ///
    /// # Returns
    /// Returns nothing. Does nothing when unconfigured or already initialized;
    /// concurrent callers spin until the initializing CPU publishes completion.
    pub(crate) fn init_once() {
        if UART_INIT_STATE.load(Ordering::Acquire) == UART_READY {
            return;
        }
        let base = PL011_BASE.load(Ordering::Acquire);
        if base == 0 {
            return;
        }

        if UART_INIT_STATE
            .compare_exchange(
                UART_UNINITIALIZED,
                UART_INITIALIZING,
                Ordering::Acquire,
                Ordering::Acquire,
            )
            .is_err()
        {
            while UART_INIT_STATE.load(Ordering::Acquire) == UART_INITIALIZING {
                core::hint::spin_loop();
            }
            return;
        }

        // SAFETY: `base` came from the parsed DTB PL011 `reg` property and points
        // at the high direct-map alias of the UART MMIO range.
        unsafe { Device::new(base).initialize_8n1() };

        UART_INIT_STATE.store(UART_READY, Ordering::Release);
    }

    /// Enable PL011 receive and receive-timeout interrupts after initialization.
    ///
    /// # Arguments
    /// None; uses the published UART base. GIC routing is owned by the caller.
    ///
    /// # Returns
    /// Returns nothing; does nothing when unconfigured. Allocates nothing and may
    /// spin waiting for concurrent initialization, as described by `init_once`.
    pub(crate) fn enable_rx_interrupts() {
        init_once();

        let base = PL011_BASE.load(Ordering::Acquire);
        if base == 0 {
            return;
        }

        // SAFETY: `base` came from the parsed DTB PL011 `reg` property.
        unsafe { Device::new(base).enable_rx_interrupts() };
    }

    /// Change the TX refill mask without disabling receive interrupts.
    /// # Arguments
    /// * `enabled` - True while there are more bytes to submit to the FIFO.
    /// # Returns
    /// Nothing; one bounded MMIO write if configured, no allocation or wait.
    pub(crate) fn tx_interrupt(enabled: bool) {
        let base = PL011_BASE.load(Ordering::Acquire);
        if base != 0 {
            // SAFETY: boot-published mapping; transport serializes changes.
            unsafe { Device::new(base).tx_interrupt(enabled) };
        }
    }

    /// Collect a bounded RX batch from the configured PL011.
    /// # Arguments
    /// * `out` - Staging owned by the IRQ/discard caller, which serializes RX.
    /// # Returns
    /// Count and error flag, or (0, false) if unconfigured. Does not wait.
    pub(crate) fn receive(out: &mut [u8]) -> (usize, bool) {
        let base = PL011_BASE.load(Ordering::Acquire);
        if base == 0 {
            return (0, false);
        }

        // SAFETY: the boot-published MMIO base is mapped and RX is serialized.
        unsafe { Device::new(base).receive(out) }
    }

    /// Try a single untranslated byte without a forced write when full.
    /// # Arguments
    /// * `byte` - Raw byte; caller owns TX.
    /// # Returns
    /// None if unconfigured, otherwise the admission result. Does not wait.
    pub(crate) fn try_tx(byte: u8) -> Option<bool> {
        let base = PL011_BASE.load(Ordering::Acquire);
        // SAFETY: nonzero is the validated, mapped DT alias.
        (base != 0).then(|| unsafe { Device::new(base).try_tx(byte) })
    }

    /// # Returns
    /// None if unconfigured, else physical TX idle state. Does not wait.
    pub(crate) fn tx_idle() -> Option<bool> {
        let base = PL011_BASE.load(Ordering::Acquire);
        // SAFETY: nonzero is the validated, mapped DT alias.
        (base != 0).then(|| unsafe { Device::new(base).tx_idle() })
    }

    /// Transmit one byte with bounded FIFO polling and a final fallback write.
    ///
    /// # Arguments
    /// * `c` - Raw byte, without newline translation. Caller serializes output.
    ///
    /// # Returns
    /// Returns nothing; drops the byte when unconfigured. Polls at most
    /// `MAX_TX_SPINS` times, allocates nothing, and does not yield.
    pub(crate) fn putc_polled(c: u8) {
        if UART_INIT_STATE.load(Ordering::Acquire) != UART_READY {
            return;
        }
        let base = PL011_BASE.load(Ordering::Acquire);
        if base == 0 {
            return;
        }

        // SAFETY: `base` came from the parsed DTB PL011 `reg` property.
        unsafe {
            let uart = Device::new(base);
            for _ in 0..MAX_TX_SPINS {
                if uart.try_tx(c) {
                    return;
                }
                core::hint::spin_loop();
            }
            // Preserve the QEMU bring-up fallback after bounded polling.
            uart.write_data(c);
        }
    }
}

#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
pub(crate) use qemu_runtime::*;
