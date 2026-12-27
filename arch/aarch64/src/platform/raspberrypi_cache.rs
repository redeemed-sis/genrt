//! Raspberry Pi executable-page cache publication.

use crate::mmu;

/// Make a populated executable user page visible to instruction fetch.
///
/// # Arguments
///
/// * `pa` - Physical address of the unpublished 4 KiB page.
///
/// # Returns
///
/// Returns nothing after cleaning data to PoU and invalidating the shared
/// instruction caches. Runs in task context without allocation or blocking.
/// The caller owns the populated page until its mapping is published.
///
/// ELF/fork filled this page through the writable direct map; Cortex-A53
/// instruction fetch is not automatically coherent with those stores.
///
/// # Safety
///
/// `pa` must identify the caller-owned, populated 4 KiB physical page. Its
/// direct-map alias must be accessible until publication completes.
pub(crate) unsafe fn synchronize_loaded_code(pa: usize) {
    use core::arch::asm;
    let ctr: usize;
    // SAFETY: the caller owns an allocated, populated 4 KiB code page, not yet
    // runnable. Cache maintenance uses its mapped direct alias in task context.
    unsafe {
        asm!("mrs {ctr}, CTR_EL0", ctr = out(reg) ctr, options(nomem, nostack));
        let line = 4 << ((ctr >> 16) & 15);
        let start = mmu::phys_to_hva(pa);
        let mut address = start;
        while address < start + 4096 {
            asm!("dc cvau, {address}", address = in(reg) address, options(nostack));
            address += line;
        }
        asm!("dsb ish", "ic ialluis", "dsb ish", "isb", options(nostack));
    }
}

/// Synchronize exclusive DMA lines with the point of coherency. Task context,
/// linear in bytes; no allocation or IRQ exclusion.
/// # Arguments
/// * `start` - First byte of a possibly unaligned direct-map range.
/// * `len` - Nonempty extent within the exclusive allocation.
/// * `direction` - Device access during the loan.
/// * `publish` - True before device ownership, false after quiescence.
/// # Returns
/// After system ordering and any required cache maintenance.
/// # Safety
/// Caller owns all affected lines, including both partial edges. No concurrent
/// device accesses or CPU aliases are allowed during either transition.
pub(crate) unsafe fn dma_sync(
    start: usize,
    len: usize,
    direction: kernel::dma::DmaDirection,
    publish: bool,
) {
    use core::arch::asm;
    let read_only = direction == kernel::dma::DmaDirection::ToDevice;
    let ctr: usize;
    // SAFETY: mapped isolated normal RAM as required above. Clean before a
    // device write too: partial destinations must preserve neighboring bytes.
    unsafe {
        asm!("dsb sy","mrs {ctr}, CTR_EL0",ctr=out(reg)ctr,options(nostack));
        let line = 4 << ((ctr >> 16) & 15);
        if publish || !read_only {
            let first = start & !(line - 1);
            for address in (first..start + len).step_by(line) {
                if !publish {
                    asm!("dc ivac, {}",in(reg)address,options(nostack));
                } else if read_only {
                    asm!("dc cvac, {}",in(reg)address,options(nostack));
                } else {
                    asm!("dc civac, {}",in(reg)address,options(nostack));
                }
            }
        }
        asm!("dsb sy", options(nostack));
    }
}
