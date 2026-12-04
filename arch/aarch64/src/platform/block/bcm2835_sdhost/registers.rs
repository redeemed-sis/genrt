//! SDHOST register encodings and the sole MMIO access boundary.

use core::ptr::NonNull;
use kernel::block::BlockError;

pub(super) const CMD: usize = 0x00;
pub(super) const ARG: usize = 0x04;
pub(super) const TOUT: usize = 0x08;
pub(super) const CDIV: usize = 0x0c;
pub(super) const RSP0: usize = 0x10;
pub(super) const HSTS: usize = 0x20;
pub(super) const VDD: usize = 0x30;
pub(super) const EDM: usize = 0x34;
pub(super) const HCFG: usize = 0x38;
pub(super) const HBCT: usize = 0x3c;
pub(super) const DATA: usize = 0x40;
pub(super) const HBLC: usize = 0x50;

// CMD[5:0] selects the SD command; bits 6/7 select data direction.
// NEW submits it; response format and busy handling occupy bits 9..11.
pub(super) const NEW: u32 = 0x8000;
pub(super) const FAIL: u32 = 0x4000;
pub(super) const BUSYWAIT: u32 = 0x800;
pub(super) const NO_RESPONSE: u32 = 0x400;
pub(super) const LONG_RESPONSE: u32 = 0x200;
pub(super) const WRITE: u32 = 0x80;
pub(super) const READ: u32 = 0x40;

pub(super) const BUSY: u32 = 0x400;
pub(super) const BLOCK: u32 = 0x200;
pub(super) const RW_TIMEOUT: u32 = 0x80;
pub(super) const CMD_TIMEOUT: u32 = 0x40;
pub(super) const CRC16: u32 = 0x20;
pub(super) const CRC7: u32 = 0x10;
pub(super) const FIFO_ERROR: u32 = 0x08;
pub(super) const ERRORS: u32 = RW_TIMEOUT | CMD_TIMEOUT | CRC16 | CRC7 | FIFO_ERROR;
const SDIO_INTERRUPT: u32 = 1 << 8;
pub(super) const CLEAR_STATUS: u32 = BUSY | BLOCK | SDIO_INTERRUPT | ERRORS;

// SDHCFG: enable internal event latches (delivery remains masked in ARMCTRL),
// force the full clock divider, and select internal/external data bus widths.
pub(super) const BUSY_ENABLE: u32 = 1 << 10;
pub(super) const BLOCK_ENABLE: u32 = 1 << 8;
pub(super) const SLOW_CARD: u32 = 1 << 3;
pub(super) const WIDE_EXT: u32 = 1 << 2;
pub(super) const WIDE_INT: u32 = 1 << 1;
pub(super) const FORCE_DATA: u32 = 1 << 19;
pub(super) const FSM_CONTROLS: u32 = FORCE_DATA | (1 << 20) | (1 << 21); // pulse, bypass
pub(super) const FSM_MASK: u32 = 0xf;
pub(super) const FSM_IDENT: u32 = 0;
pub(super) const FSM_DATA: u32 = 1;
pub(super) const FSM_READ_WAIT: u32 = 4;
pub(super) const FSM_WRITE_START1: u32 = 0xa;
pub(super) const FIFO_DEPTH: u32 = 16;
pub(super) const PIO_BURST_WORDS: u32 = 4;
// EDM[13:9] write threshold and EDM[18:14] read threshold, both in words.
pub(super) const THRESHOLDS: u32 = (0x1f << 9) | (0x1f << 14);
pub(super) const FOUR_WORDS: u32 = (PIO_BURST_WORDS << 9) | (PIO_BURST_WORDS << 14);

pub(super) fn fifo_words(edm: u32) -> u32 {
    (edm >> 4) & 0x1f // EDM[8:4]: current FIFO occupancy.
}

pub(super) const POWER_OFF: u32 = 0;
pub(super) const POWER_ON: u32 = 1;
pub(super) const CDIV_MAX: u32 = 0x7ff; // CDIV[10:0] stores divisor minus two.
pub(super) const CDIV_BIAS: u32 = 2;

/// Exclusive register access, also implemented by the protocol test model.
pub(super) trait Registers {
    /// Read a documented, word-aligned SDHOST register.
    /// # Arguments
    /// * `offset` - Register byte offset, at most HBLC.
    /// # Returns
    /// Its current value, without caching across polls.
    fn read(&mut self, offset: usize) -> u32;

    /// Write a documented, word-aligned SDHOST register.
    /// # Arguments
    /// * `offset` - Register byte offset, at most HBLC.
    /// * `value` - Register value, including W1C status semantics.
    /// # Returns
    /// Nothing; the ordered access is complete before subsequent MMIO.
    fn write(&mut self, offset: usize, value: u32);
}

/// Exclusive, resident MMIO window; no CPU-local references escape it.
pub(super) struct Mmio(NonNull<u8>);

// SAFETY: ownership moves exclusively. The mapping is permanent and shared
// across CPUs, and the platform IRQ remains masked; there is no IRQ accessor.
unsafe impl Send for Mmio {}

impl Mmio {
    /// Validate the register extent without accessing hardware.
    /// # Arguments
    /// * `base` - Permanently mapped, exclusive SDHOST Device window.
    /// * `size` - Window length in bytes.
    /// # Returns
    /// A register owner with aligned in-window access through HBLC.
    /// # Errors
    /// Unsupported if alignment, extent, or address arithmetic is invalid.
    /// # Safety
    /// Caller guarantees permanent Device mapping, SDHOST identity, exclusive
    /// ownership and a masked platform interrupt for the owner's lifetime.
    pub(super) unsafe fn new(base: NonNull<u8>, size: usize) -> Result<Self, BlockError> {
        if !(base.as_ptr() as usize).is_multiple_of(4)
            || size < HBLC + 4
            || (base.as_ptr() as usize).checked_add(size).is_none()
        {
            return Err(BlockError::Unsupported);
        }
        Ok(Self(base))
    }
}

impl Registers for Mmio {
    fn read(&mut self, offset: usize) -> u32 {
        barrier();
        // SAFETY: only fixed aligned offsets <= HBLC are used; new validated
        // the extent and its caller guaranteed the exclusive Device mapping.
        let value = unsafe { self.0.as_ptr().add(offset).cast::<u32>().read_volatile() };
        barrier();
        value
    }

    fn write(&mut self, offset: usize, value: u32) {
        barrier();
        // SAFETY: same extent/ownership invariant as read; no register alias is
        // exposed to callers or retained as a Rust reference.
        unsafe {
            self.0
                .as_ptr()
                .add(offset)
                .cast::<u32>()
                .write_volatile(value)
        };
        barrier();
    }
}

fn barrier() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: orders Device accesses, including across interrupt/preemption
    // boundaries to other BCM peripherals; touches no memory or IRQ state.
    unsafe {
        core::arch::asm!("dmb osh", options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "aarch64"))]
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}
