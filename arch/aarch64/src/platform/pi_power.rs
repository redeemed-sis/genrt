//! BCM2837 password-protected PM watchdog and Raspberry Pi firmware halt flag.
//! Halt requests partition code 63 in PM_RSTS, then a full watchdog reset;
//! VideoCore firmware stops booting. This does not disconnect the 5 V supply.

use crate::{mmio, mmu};
use core::sync::atomic::{AtomicBool, Ordering};

const PM: usize = 0x3f10_0000;
const RSTC: usize = PM + 0x1c;
const RSTS: usize = PM + 0x20;
const WDOG: usize = PM + 0x24;
const PASSWORD: u32 = 0x5a00_0000;
const RESET_CONFIG_MASK: u32 = 0x30;
const FULL_RESET: u32 = 0x20;
const FIRMWARE_HALT: u32 = 0x555;
const RESET_TICKS: u32 = 10; // Immediate reboot: about 153 us.
const TICKS_PER_SECOND: u64 = 1 << 16;
const WDOG_TIME_MASK: u64 = 0x000f_ffff;
static MAPPED: AtomicBool = AtomicBool::new(false);

/// Publish PM availability before DT parsing can fail, with no MMIO or wait.
/// # Arguments
/// * `range` - Permanent Device window installed by the low boot mapper.
/// # Returns
/// Nothing. Missing or truncated windows leave power control unavailable.
pub(crate) fn publish_mapping(range: super::DeviceRange) {
    let mapped = range.start <= RSTC as u64
        && range
            .start
            .checked_add(range.size)
            .is_some_and(|end| end >= (WDOG + 4) as u64);
    MAPPED.store(mapped, Ordering::Release);
}

const fn watchdog_ticks(ms: u32) -> u32 {
    let ticks = (ms as u64 * TICKS_PER_SECOND).div_ceil(1000);
    assert!(ticks <= WDOG_TIME_MASK, "Pi panic timeout exceeds 15999 ms");
    ticks as u32
}

/// Arm the one-shot fatal reset without the normal request's timeout cleanup.
/// # Arguments
/// * `TIMEOUT_MS` - Build-time policy in milliseconds, zero for halt.
/// # Returns
/// True after completing both MMIO writes. False if disabled or unmapped.
/// Requires permanent terminal ownership and masked interrupts. Never waits
/// for a CPU or allocates.
/// # Panics
/// An unrepresentable timeout fails at compile time.
pub(crate) fn arm_fatal<const TIMEOUT_MS: u32>() -> bool {
    let ticks = const { watchdog_ticks(TIMEOUT_MS) };
    if ticks == 0 || !MAPPED.load(Ordering::Acquire) {
        return false;
    }
    arm(false, ticks);
    mmio::completion_barrier();
    true
}

fn read(pa: usize) -> u32 {
    // SAFETY: the PM window has an architecture-owned Device mapping.
    unsafe { mmio::mmio_read32(mmu::phys_to_hva(pa)) }
}
fn write(pa: usize, value: u32) {
    // SAFETY: the terminal request claimant owns watchdog configuration.
    unsafe { mmio::mmio_write32(mmu::phys_to_hva(pa), PASSWORD | (value & 0x00ff_ffff)) }
}

fn arm(halt: bool, ticks: u32) -> u32 {
    if halt {
        write(RSTS, read(RSTS) | FIRMWARE_HALT);
    }
    let previous = read(RSTC);
    write(WDOG, ticks);
    write(RSTC, (previous & !RESET_CONFIG_MASK) | FULL_RESET);
    previous
}

/// Request board reset (`halt == false`) or firmware halt (`halt == true`).
///
/// # Arguments
/// * `halt` - Set the firmware halt flag before requesting reset.
///
/// # Returns
/// Success never returns. Returns architecture failure code 1 if no reset was
/// observed within 10 ms, or code 2 if PM is unmapped. The terminal owner
/// keeps IRQs masked through the bounded attempt and rollback. No allocation.
#[cfg(not(test))]
pub(crate) fn request(halt: bool) -> i64 {
    use core::arch::asm;
    if !MAPPED.load(Ordering::Acquire) {
        return 2;
    }
    let previous_status = read(RSTS);
    let previous_control = arm(halt, RESET_TICKS);
    let start: u64;
    let frequency: u64;
    // SAFETY: physical counter access was enabled by the architecture entry.
    unsafe {
        asm!("dsb sy", "mrs {start}, CNTPCT_EL0", "mrs {frequency}, CNTFRQ_EL0",
            start = out(reg) start, frequency = out(reg) frequency, options(nostack));
    }
    loop {
        let now: u64;
        // SAFETY: read-only monotonic physical counter, no memory effects.
        unsafe { asm!("mrs {now}, CNTPCT_EL0", now = out(reg) now, options(nomem, nostack)) };
        if now.wrapping_sub(start) >= frequency / 100 {
            break;
        }
        core::hint::spin_loop();
    }
    // An unimplemented watchdog must not leave a latent reset or halt flag.
    write(RSTC, previous_control & !RESET_CONFIG_MASK);
    write(RSTS, previous_status);
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
    1
}

#[cfg(test)]
mod tests {
    #[test]
    fn reset_and_halt_write_password_and_preserve_unrelated_bits() {
        for halt in [false, true] {
            crate::reset_power_registers();
            super::arm(halt, super::RESET_TICKS);
            let mut expected = Vec::new();
            if halt {
                expected.push((0x3f100020, 0x5a000d55));
            }
            expected.extend([(0x3f100024, 0x5a00000a), (0x3f10001c, 0x5a000120)]);
            crate::assert_power_writes(&expected);
        }
    }

    #[test]
    fn fatal_reset_requires_mapping_and_does_not_request_firmware_halt() {
        use super::*;
        crate::reset_power_registers();
        assert!(!arm_fatal::<3000>());
        publish_mapping(crate::DeviceRange {
            start: PM as u64,
            size: 0x1000,
        });
        assert!(!arm_fatal::<0>());
        assert!(arm_fatal::<3000>());
        crate::assert_fatal_power_writes();
        assert_eq!(watchdog_ticks(1), 66);
        assert_eq!(watchdog_ticks(15999), 1_048_511);
    }
}
