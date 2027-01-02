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
    fn arch_reserve_user_page(root_pa: usize, va: usize) -> u64;
    fn arch_map_user_page(root_pa: usize, va: usize, pa: usize, flags: u64) -> u64;
    fn arch_sync_user_mappings(root_pa: usize);
    fn arch_retire_user_page(root_pa: usize, va: usize);
    fn arch_reclaim_user_page(root_pa: usize, va: usize) -> usize;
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
        shared: false,
    };
    // SAFETY: caller stabilizes the root and the output is live.
    let status = unsafe { arch_query_user_mapping(aspace.root_pa(), va, &mut info) };
    (status == 0).then_some(info)
}

/// Non-executable data mappings in a single exclusively held root.
/// The page tables are the frame ownership record, not a second frame list.
pub(super) struct DataPages {
    pub(super) root: PhysAddr,
}

impl DataPages {
    pub(super) fn new(root: PhysAddr) -> Self {
        Self { root }
    }

    pub(super) fn mapped_pa(&self, va: VirtAddr) -> PhysAddr {
        translate(self.root, va).expect("missing owned data page")
    }

    pub(super) fn install_private(
        &mut self,
        range: Range<VirtAddr>,
        source: Option<&Self>,
        flags: UserMapFlags,
    ) -> Result<(), VmError> {
        self.install(range, flags, |va| {
            let pa = alloc_frame().ok_or(VmError::OutOfFrames)?;
            if let Some(parent) = source {
                memory::copy_phys_range(parent.mapped_pa(va), pa, PAGE_SIZE);
            } else {
                memory::zero_phys_range(FrameRange {
                    start: pa,
                    end: pa + PAGE_SIZE,
                });
            }
            Ok(pa)
        })
    }

    // Reserve all intermediate tables before materializing any shared holes.
    // Success leaves only non-fallible leaf publication after pinning.
    pub(super) fn reserve_shared(&mut self, range: Range<VirtAddr>) -> Result<(), VmError> {
        #[cfg(not(test))]
        let _guard = crate::sync::preempt::PreemptGuard::enter();
        let start = range.start;
        for va in range.step_by(PAGE_SIZE) {
            // SAFETY: the owner has selected a disjoint, aligned user range.
            if let Err(error) = vm_result(unsafe { arch_reserve_user_page(self.root, va) }) {
                self.remove(start..va, false);
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) fn publish_shared(
        &mut self,
        range: Range<VirtAddr>,
        frames: &[PhysAddr],
        flags: UserMapFlags,
    ) {
        assert_eq!(range.len() / PAGE_SIZE, frames.len());
        let flags = flags.union(UserMapFlags::SHARED);
        #[cfg(not(test))]
        let _guard = crate::sync::preempt::PreemptGuard::enter();
        for (va, &pa) in range.step_by(PAGE_SIZE).zip(frames) {
            // SAFETY: all tables reserved under the same exclusive owner,
            // frames pinned, and no store lease spans a translation edit.
            vm_result(unsafe { arch_map_user_page(self.root, va, pa, flags.bits()) })
                .expect("reserved user leaf");
        }
        // SAFETY: all covered translations are installed before returning.
        unsafe { arch_sync_user_mappings(self.root) };
    }

    fn install(
        &mut self,
        range: Range<VirtAddr>,
        flags: UserMapFlags,
        mut frame: impl FnMut(VirtAddr) -> Result<PhysAddr, VmError>,
    ) -> Result<(), VmError> {
        if range.is_empty() {
            return Ok(());
        }
        #[cfg(not(test))]
        let _guard = crate::sync::preempt::PreemptGuard::enter();
        let start = range.start;
        for va in range.step_by(PAGE_SIZE) {
            let result = frame(va).and_then(|pa| {
                // SAFETY: exclusive root and freshly allocated frame.
                let mapped =
                    vm_result(unsafe { arch_map_user_page(self.root, va, pa, flags.bits()) });
                if mapped.is_err() {
                    free_frame(pa);
                }
                mapped
            });
            if let Err(error) = result {
                self.remove(start..va, true);
                return Err(error);
            }
        }
        // SAFETY: no handoff between the first edit and this publication.
        unsafe { arch_sync_user_mappings(self.root) };
        Ok(())
    }

    pub(super) fn remove(&mut self, range: Range<VirtAddr>, owned: bool) {
        self.detach(core::iter::once((range, owned)));
    }

    // Descend so a dense table still has live entries at the front
    // during the backend's empty-table checks.
    // The second pass follows invalid descriptors; no temporary allocation
    // is required even on rollback or exit under memory pressure.
    pub(super) fn detach(&mut self, ranges: impl Iterator<Item = (Range<VirtAddr>, bool)> + Clone) {
        #[cfg(not(test))]
        let _guard = crate::sync::preempt::PreemptGuard::enter();
        let mut changed = false;
        for (range, _) in ranges.clone() {
            for va in range.step_by(PAGE_SIZE).rev() {
                // SAFETY: exclusive root and disjoint, mapped intervals.
                unsafe { arch_retire_user_page(self.root, va) };
                changed = true;
            }
        }
        if !changed {
            return;
        }
        // SAFETY: no frame or pin was released during retirement.
        unsafe { arch_sync_user_mappings(self.root) };
        for (range, owned) in ranges {
            for va in range.step_by(PAGE_SIZE).rev() {
                // SAFETY: replay exactly the synchronized retirement set.
                let pa = unsafe { arch_reclaim_user_page(self.root, va) };
                if owned {
                    free_frame(pa);
                }
            }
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
