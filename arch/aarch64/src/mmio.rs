/// Complete prior Device writes before releasing ownership or restoring IRQs.
/// # Returns
/// Nothing. A single system-wide completion barrier, without polling.
#[cfg(feature = "platform-raspberrypi-3b-plus")]
#[inline(always)]
pub(crate) fn completion_barrier() {
    // SAFETY: DSB only orders memory accesses, preserving registers and flags.
    unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) }
}

#[inline(always)]
pub(crate) unsafe fn mmio_write32(addr: usize, value: u32) {
    // SAFETY: Caller guarantees `addr` is a valid MMIO register address.
    unsafe {
        core::arch::asm!(
            "str {value:w}, [{addr}]",
            addr = in(reg) addr,
            value = in(reg) value,
            options(nostack, preserves_flags)
        );
    }
}

#[inline(always)]
pub(crate) unsafe fn mmio_read32(addr: usize) -> u32 {
    let value: u32;
    // SAFETY: Caller guarantees `addr` is a valid MMIO register address.
    unsafe {
        core::arch::asm!(
            "ldr {value:w}, [{addr}]",
            addr = in(reg) addr,
            value = lateout(reg) value,
            options(nostack, preserves_flags)
        );
    }
    value
}
