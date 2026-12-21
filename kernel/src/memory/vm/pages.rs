//! User page operations. Staged mappings borrow caller-owned frames. Writable
//! data mappings allocate their own frames and return them on rollback/unmap.

use super::{
    AddressSpaceId, PhysAddr, StagedUserAddressSpace, UserMapFlags, UserMappingInfo, VirtAddr,
    VmError, vm_result,
};
use crate::memory::{self, FrameRange, PAGE_SIZE};
#[cfg(not(test))]
use crate::memory::{alloc_frame, free_frame};
use core::ops::Range;

#[cfg(test)]
use crate::test_arch_stubs::vm::{alloc_frame, free_frame};

unsafe extern "C" {
    fn arch_map_user_page(root_pa: usize, va: usize, pa: usize, flags: u64) -> u64;
    fn arch_sync_user_mappings(root_pa: usize);
    fn arch_unmap_user_page(root_pa: usize, va: usize) -> usize;
    fn arch_translate_user_va(root_pa: usize, va: usize, out_pa: *mut usize) -> u64;
    fn arch_query_user_mapping(root_pa: usize, va: usize, out_info: *mut UserMappingInfo) -> u64;
}

/// Map a contiguous range of user pages into an unpublished staged root.
///
/// This validates alignment and arithmetic before mapping each page. The
/// backend may allocate intermediate page tables; it does not block and must
/// not run in IRQ or scheduler fast paths.
///
/// # Arguments
///
/// * `aspace` - Borrowed owner of the destination root.
/// * `va` - Page-aligned first user virtual address.
/// * `pa` - Page-aligned first physical frame address.
/// * `size` - Page-aligned byte count; zero is a no-op.
/// * `flags` - Permissions applied to every mapped page.
///
/// # Returns
///
/// Returns `Ok(())` after all pages are mapped; a zero `size` succeeds without
/// touching the backend.
///
/// # Errors
///
/// Returns [`VmError::NotAligned`] for unaligned inputs,
/// [`VmError::InvalidRange`] for overflow, or backend mapping errors. Earlier
/// pages remain mapped if a later backend call fails.
pub(crate) fn map_user_page_range(
    aspace: &StagedUserAddressSpace,
    va: VirtAddr,
    pa: PhysAddr,
    size: usize,
    flags: UserMapFlags,
) -> Result<(), VmError> {
    if size == 0 {
        return Ok(());
    }
    if va & (PAGE_SIZE - 1) != 0 || pa & (PAGE_SIZE - 1) != 0 || size & (PAGE_SIZE - 1) != 0 {
        return Err(VmError::NotAligned);
    }
    if va.checked_add(size).is_none() || pa.checked_add(size).is_none() {
        return Err(VmError::InvalidRange);
    }

    let mut offset = 0usize;
    while offset < size {
        // SAFETY: this wrapper validates page alignment and bounded arithmetic.
        // The staged root cannot be accessed before activation synchronizes it.
        unsafe {
            vm_result(arch_map_user_page(
                aspace.root_pa,
                va + offset,
                pa + offset,
                flags.bits(),
            ))?;
        }
        offset += PAGE_SIZE;
    }
    Ok(())
}

/// Translate a virtual address through a user address-space identity.
///
/// This is a bounded query that neither allocates nor blocks and may be used
/// with scheduler-held copyable IDs. It does not alter IRQ state.
///
/// # Arguments
///
/// * `aspace` - Copyable identity for the queried root.
/// * `va` - User virtual address to translate.
///
/// # Returns
///
/// Returns `Some` with the physical address when mapped, or `None` when the
/// backend reports no translation.
pub fn translate_user_va(aspace: AddressSpaceId, va: VirtAddr) -> Option<PhysAddr> {
    translate(aspace.root_pa(), va)
}

fn translate(root: PhysAddr, va: VirtAddr) -> Option<PhysAddr> {
    let mut pa = 0;
    // SAFETY: the live or staged root is stable for the duration of this walk.
    let status = unsafe { arch_translate_user_va(root, va, &mut pa) };
    (status == 0).then_some(pa)
}

/// Query permissions and physical backing for one user virtual address.
///
/// This bounded query neither allocates nor blocks and does not alter IRQ
/// state.
///
/// # Arguments
///
/// * `aspace` - Copyable identity for the queried root.
/// * `va` - User virtual address whose mapping is queried.
///
/// # Returns
///
/// Returns `Some` with mapping metadata, or `None` when no mapping exists.
pub fn query_user_mapping(aspace: AddressSpaceId, va: VirtAddr) -> Option<UserMappingInfo> {
    let mut info = UserMappingInfo {
        pa: 0,
        user: false,
        readable: false,
        writable: false,
        executable: false,
    };
    // SAFETY: caller stabilizes the root and the output is live.
    let status = unsafe { arch_query_user_mapping(aspace.root_pa(), va, &mut info) };
    (status == 0).then_some(info)
}

/// Writable, non-executable data mappings in a single exclusively held root.
/// The page tables are the frame ownership record, not a second frame list.
pub(super) struct DataPages {
    pub(super) root: PhysAddr,
}

impl DataPages {
    pub(super) fn new(root: PhysAddr) -> Self {
        Self { root }
    }

    fn mapped_pa(&self, va: VirtAddr) -> PhysAddr {
        translate(self.root, va).expect("missing owned data page")
    }

    /// Install a page-aligned interval under exclusive ownership. No new
    /// translation is used until the complete batch has been synchronized.
    pub(super) fn install(
        &mut self,
        range: Range<VirtAddr>,
        source: Option<&Self>,
    ) -> Result<(), VmError> {
        if range.is_empty() {
            return Ok(());
        }
        let start = range.start;
        for va in range.step_by(PAGE_SIZE) {
            if let Err(error) = self.install_page(va, source) {
                self.remove(start..va);
                return Err(error);
            }
        }
        // SAFETY: the owner excludes handoff and user access throughout the
        // batch. The architecture skips invalidation for an unpublished child.
        unsafe { arch_sync_user_mappings(self.root) };
        Ok(())
    }

    fn install_page(&mut self, va: VirtAddr, source: Option<&Self>) -> Result<(), VmError> {
        let pa = alloc_frame().ok_or(VmError::OutOfFrames)?;
        if let Some(parent) = source {
            memory::copy_phys_range(parent.mapped_pa(va), pa, PAGE_SIZE);
        } else {
            memory::zero_phys_range(FrameRange {
                start: pa,
                end: pa + PAGE_SIZE,
            });
        }
        // SAFETY: fresh frame, checked page interval and exclusive active or
        // staged root. WRITE alone is user-accessible and non-executable.
        if let Err(error) =
            vm_result(unsafe { arch_map_user_page(self.root, va, pa, UserMapFlags::WRITE.bits()) })
        {
            free_frame(pa);
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn remove(&mut self, range: Range<VirtAddr>) {
        for va in range.step_by(PAGE_SIZE).rev() {
            // SAFETY: uniquely owned leaf. Invalidation completes before reuse.
            let pa = unsafe { arch_unmap_user_page(self.root, va) };
            free_frame(pa);
        }
    }

    pub(super) fn zero_tail(&mut self, va: VirtAddr, len: usize) {
        assert!(len <= PAGE_SIZE - va % PAGE_SIZE);
        let start = self.mapped_pa(va);
        memory::zero_phys_range(FrameRange {
            start,
            end: start + len,
        });
    }
}
