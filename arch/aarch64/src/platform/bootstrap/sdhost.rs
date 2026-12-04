//! Late Pi-only resource adoption and binding of the concrete PIO owner.

mod resources;

use super::firmware;
use crate::{
    mmio, mmu,
    platform::{self, block::bcm2835_sdhost},
};
use core::{
    ptr::NonNull,
    sync::atomic::{AtomicBool, Ordering},
};
use kernel::{
    block::BlockError,
    dtb::{MmioRange, RuntimeDtb},
};

static INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Bind the enabled SDHOST controller once, after VM and heap initialization.
/// # Arguments
/// * `tree` - The shared resident DTB containing GPIO, clock and mailbox links.
/// # Returns
/// Zero for absent hardware, one after transferring the ready owner to block.
/// Allocates and polls only in CPU0's IRQ-enabled init task, outside locks.
/// # Errors
/// Unsupported resources/pinmux/IRQ/clock, allocation or driver initialization
/// failure. No formatting, filesystem work, or card data writes occur here.
pub(super) fn init(tree: &RuntimeDtb<'_>) -> Result<i32, BlockError> {
    if INITIALIZED.swap(true, Ordering::AcqRel) {
        return Err(BlockError::Unsupported);
    }
    let platform = platform::info().ok_or(BlockError::Unsupported)?;
    let platform::InterruptMap::Bcm2837 { gpu_phandle, .. } = platform.interrupts;
    let Some(r) = resources::discover(
        tree,
        MmioRange {
            start: platform.device_mmio.start,
            size: platform.device_mmio.size,
        },
        gpu_phandle,
    )
    .map_err(|_| BlockError::Unsupported)?
    else {
        return Ok(0);
    };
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
    // Poll status latches internally; neither controller may enter GPU dispatch.
    for [bank, line] in [r.mailbox_irq, r.host_irq] {
        if !platform::bcm2837_interrupts::gpu_irq_is_masked(bank, line) {
            return Err(BlockError::Unsupported);
        }
    }
    let clocks = firmware::core_clock_limits(
        mmu::phys_to_hva(r.mailbox.start as usize),
        r.ram.bus,
        r.ram.cpu,
        r.ram.size,
    )?;
    let divisor = clocks
        .maximum
        .div_ceil(bcm2835_sdhost::IDENTIFICATION_HZ)
        .max(2);
    if clocks.minimum / divisor < bcm2835_sdhost::MIN_IDENTIFICATION_HZ {
        return Err(BlockError::Unsupported);
    }
    kernel::info!(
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
        "sdhost: SDHC sectors={} readonly={} bus_clock_max={} Hz",
        device.capacity_sectors(),
        device.is_read_only(),
        bus_hz
    );
    kernel::block::install_boot_device(device).map_err(|_| BlockError::Io)?;
    Ok(1)
}
