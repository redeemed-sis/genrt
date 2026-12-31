//! Late Pi-only resource adoption and binding of the concrete PIO owner.

use super::{firmware, pi};
use crate::{
    mmio, mmu,
    platform::{self, block::bcm2835_sdhost},
};
use core::ptr::NonNull;
use kernel::block::BlockError;

/// Bind the enabled SDHOST controller once, after VM and heap initialization.
/// # Arguments
/// * `r` - Validated SDHOST resources.
/// * `clocks` - Firmware clock bounds.
/// # Returns
/// One on successful installation. Allocates in the init task.
/// # Errors
/// Unsupported pinmux, clock or IRQ state, or driver failure.
pub(super) fn init(r: pi::Resources, clocks: firmware::ClockLimits) -> Result<i32, BlockError> {
    let read = |pa| {
        // SAFETY: complete DTB extents are contained in the existing Device map.
        unsafe { mmio::mmio_read32(mmu::phys_to_hva(pa as usize)) }
    };
    for pin in 48..=53 {
        let value = read(r.gpio.start + (pin / 10) * 4);
        if (value >> ((pin % 10) * 3)) & 7 != 4 {
            return Err(BlockError::Unsupported);
        }
    }
    if !platform::bcm2837_interrupts::gpu_irq_is_masked(r.host_irq[0], r.host_irq[1]) {
        return Err(BlockError::Unsupported);
    }
    let divisor = clocks
        .maximum
        .div_ceil(bcm2835_sdhost::IDENTIFICATION_HZ)
        .max(2);
    if clocks.minimum / divisor < bcm2835_sdhost::MIN_IDENTIFICATION_HZ {
        return Err(BlockError::Unsupported);
    }
    kernel::debug!(
        "sdhost: CORE clock requested={} min={} max={} Hz",
        clocks.requested,
        clocks.minimum,
        clocks.maximum
    );
    let base = NonNull::new(mmu::phys_to_hva(r.host.start as usize) as *mut u8)
        .ok_or(BlockError::Unsupported)?;
    // SAFETY: late bootstrap exclusively owns validated, mapped SDHOST; GPIO
    // and disabled GPU/FIQ routing were checked, and divider uses the firmware
    // upper clock bound. U-Boot has completed its synchronous storage commands.
    let (device, bus_hz) = unsafe {
        bcm2835_sdhost::probe(
            base,
            r.host.size as usize,
            clocks.maximum,
            r.allow_high_speed,
            crate::timer::counter,
            crate::timer::frequency_hz(),
        )?
    };
    kernel::info!(
        "sdhost: SDHC, {}, bus up to {} MHz",
        if device.is_read_only() {
            "read-only"
        } else {
            "read-write"
        },
        bus_hz / 1_000_000
    );
    kernel::device::register_disk(0, 0, device).map_err(|_| BlockError::Io)?;
    Ok(1)
}
