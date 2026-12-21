//! High-linked readers for the AArch64 linker layout and boot.s stack fill.
//! These run after MMU enablement, never from the low boot trampoline.

use crate::mmu::phys_to_hva;
use kernel::{boot::BootstrapStackUsage, memory::PhysRange};

unsafe extern "C" {
    static __kernel_image_phys_start_value: usize;
    static __kernel_image_phys_end_value: usize;
    static __boot_stack_bottom_value: usize;
    static __boot_stack_top_value: usize;
    static __boot_cpu_stack_top_value: usize;
}

/// Read the kernel image reservation from the linker.
/// # Returns
/// Physical range, without allocation, blocking or IRQ changes.
#[unsafe(no_mangle)]
pub extern "C" fn arch_kernel_image_range() -> PhysRange {
    // SAFETY: kernel.ld emits aligned, immutable QUADs in high .rodata.
    unsafe {
        PhysRange {
            start: (&raw const __kernel_image_phys_start_value).read_volatile(),
            end: (&raw const __kernel_image_phys_end_value).read_volatile(),
        }
    }
}

/// Read the reservation for all bootstrap stack slots.
/// # Returns
/// Physical range, without allocation, blocking or IRQ changes.
#[unsafe(no_mangle)]
pub extern "C" fn arch_boot_stack_range() -> PhysRange {
    // SAFETY: kernel.ld emits aligned, immutable QUADs in high .rodata.
    unsafe {
        PhysRange {
            start: (&raw const __boot_stack_bottom_value).read_volatile(),
            end: (&raw const __boot_stack_top_value).read_volatile(),
        }
    }
}

fn boot_cpu_stack_top() -> usize {
    // SAFETY: the linker records the physical end of slot zero in high .rodata.
    unsafe { (&raw const __boot_cpu_stack_top_value).read_volatile() }
}

/// Return the number of equal-sized linker-owned bootstrap stack slots.
/// # Returns
/// Slot count derived from slot zero. No allocation, blocking or IRQ changes.
#[unsafe(no_mangle)]
pub extern "C" fn arch_bootstrap_stack_capacity() -> usize {
    let stacks = arch_boot_stack_range();
    let slot_size = boot_cpu_stack_top().saturating_sub(stacks.start);
    stacks
        .end
        .saturating_sub(stacks.start)
        .checked_div(slot_size)
        .unwrap_or(0)
}

/// Measure the high-water mark of the first stack filled by boot.s.
/// # Returns
/// Slot zero byte counts and the lowest used physical address. This bounded
/// scan does not allocate, block, change IRQ state or inspect secondary stacks.
#[unsafe(no_mangle)]
pub extern "C" fn arch_bootstrap_stack_usage() -> BootstrapStackUsage {
    const CANARY: usize = usize::from_ne_bytes([0xa5; size_of::<usize>()]);
    let start = arch_boot_stack_range().start;
    let bottom = phys_to_hva(start);
    let top = phys_to_hva(boot_cpu_stack_top());
    let mut cursor = bottom;
    while cursor < top {
        // SAFETY: slot zero is aligned, reserved and direct-mapped throughout boot.
        if unsafe { (cursor as *const usize).read() } != CANARY {
            break;
        }
        cursor += size_of::<usize>();
    }

    BootstrapStackUsage {
        total_bytes: top - bottom,
        used_bytes: top - cursor,
        unused_bytes: cursor - bottom,
        lowest_used_addr: start + (cursor - bottom),
    }
}
