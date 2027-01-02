//! The program break and ordered mappings share one gap and one root.

mod mappings;
use super::UserMapFlags;
use super::pages::DataPages;
use super::{OwnedUserAddressSpace, StagedUserAddressSpace, VmError, current_user_address_space};
use crate::memory::{PAGE_SIZE, align_up};
use alloc::vec::Vec;
use mappings::Mapping;

struct ProgramBreak {
    base: usize,
    current: usize,
}

/// Dynamic mappings of a single image. Checked out by its sole thread;
/// the root identity stays published even while that thread sleeps.
pub(crate) struct UserRegions {
    pages: DataPages,
    brk: ProgramBreak,
    mappings: Vec<Mapping>,
    stack_guard: usize,
}

impl StagedUserAddressSpace {
    /// Reserve a fresh, initially empty heap after all ELF mappings.
    /// # Arguments
    /// * `segments` - Mapped virtual starts and byte lengths, in any order.
    /// * `stack_base` - Page-aligned lower bound of the user stack.
    /// # Returns
    /// Success without allocating pages or blocking.
    /// # Errors
    /// Invalid or repeated layout, arithmetic overflow or no space for a guard.
    pub(crate) fn init_regions(
        &mut self,
        segments: impl Iterator<Item = (usize, usize)>,
        stack_base: usize,
    ) -> Result<(), VmError> {
        if self.regions.is_some() {
            return Err(VmError::AlreadyMapped);
        }
        let mut end = 0;
        for (start, size) in segments {
            end = end.max(start.checked_add(size).ok_or(VmError::InvalidRange)?);
        }
        let base = align_up(end, PAGE_SIZE).ok_or(VmError::InvalidRange)?;
        let stack_guard = stack_base
            .checked_sub(PAGE_SIZE)
            .ok_or(VmError::InvalidRange)?;
        if base == 0 || base > stack_guard || !stack_base.is_multiple_of(PAGE_SIZE) {
            return Err(VmError::InvalidRange);
        }
        self.regions = Some(UserRegions {
            pages: DataPages::new(self.root_pa),
            brk: ProgramBreak {
                base,
                current: base,
            },
            mappings: Vec::new(),
            stack_guard,
        });
        Ok(())
    }

    /// Copy private pages and pin shared pages into a distinct, unpublished child root.
    /// # Arguments
    /// * `parent` - Current parent's exclusively held, stable heap.
    /// # Returns
    /// Success after copying all mapped pages in task context outside locks.
    /// # Errors
    /// Existing heap, allocation or mapping failure. Rolls back partial copies.
    pub(crate) fn clone_regions(&mut self, parent: &UserRegions) -> Result<(), VmError> {
        if self.regions.is_some() {
            return Err(VmError::AlreadyMapped);
        }
        let mut child = UserRegions {
            pages: DataPages::new(self.root_pa),
            brk: ProgramBreak {
                base: parent.brk.base,
                current: parent.brk.base,
            },
            mappings: Vec::new(),
            stack_guard: parent.stack_guard,
        };
        child.resize(parent.brk.current, Some(&parent.pages))?;
        if let Err(error) = child.clone_mappings(parent) {
            child.release();
            return Err(error);
        }
        self.regions = Some(child);
        Ok(())
    }
}

impl OwnedUserAddressSpace {
    /// Check out the dynamic mappings, leaving the published identity readable.
    /// # Returns
    /// Unique capability for the current eligible CPU/root, or none for an
    /// inactive, retained, foreign or already borrowed heap. No allocation.
    pub(crate) fn take_current_regions(&mut self) -> Option<UserRegions> {
        self.take_regions_for(current_user_address_space())
    }

    fn take_regions_for(&mut self, current: Option<super::AddressSpaceId>) -> Option<UserRegions> {
        if current != Some(self.id) {
            return None;
        }
        self.regions.take()
    }

    /// Return the checked out regions to the same image.
    /// # Arguments
    /// * `regions` - The capability taken from this owner.
    /// # Returns
    /// Restores ownership without allocation or blocking.
    /// # Panics
    /// Panics on a mismatched root or duplicate return.
    pub(crate) fn restore_regions(&mut self, regions: UserRegions) {
        assert!(self.regions.is_none() && self.id.root_pa() == regions.pages.root);
        self.regions = Some(regions);
    }
}

impl UserRegions {
    /// Query or adjust this process's byte break in a nonblocking task window.
    /// # Arguments
    /// * `requested` - Absolute byte address, or zero to query.
    /// # Returns
    /// Committed break. Work scales with the pages changed, not hard RT.
    /// # Errors
    /// Invalid range, frame exhaustion or mapping failure leaves the old heap intact.
    pub(crate) fn set(&mut self, requested: usize) -> Result<usize, VmError> {
        self.resize(requested, None)
    }

    fn resize(&mut self, requested: usize, source: Option<&DataPages>) -> Result<usize, VmError> {
        if requested == 0 || requested == self.brk.current {
            return Ok(self.brk.current);
        }
        let limit = self
            .mappings
            .first()
            .map_or(self.stack_guard, |m| m.range.start);
        if !(self.brk.base..=limit).contains(&requested) {
            return Err(VmError::InvalidRange);
        }
        let old_end = align_up(self.brk.current, PAGE_SIZE).ok_or(VmError::InvalidRange)?;
        let new_end = align_up(requested, PAGE_SIZE).ok_or(VmError::InvalidRange)?;
        if requested < self.brk.current {
            self.pages.remove(new_end..old_end, true);
        } else {
            self.pages
                .install_private(old_end..new_end, source, UserMapFlags::WRITE)?;
            if self.brk.current < old_end {
                // Userspace can dirty the unused tail after a shrink. Clear newly
                // visible bytes only after every fallible mapping has succeeded.
                self.pages
                    .zero_tail(self.brk.current, requested.min(old_end) - self.brk.current);
            }
        }
        self.brk.current = requested;
        Ok(requested)
    }

    /// Consume every mapped frame of a terminal or discarded image.
    /// # Returns
    /// Nothing. May wait to release pins. Call outside locks in task
    /// context, only for an inactive root or the current thread at exit.
    pub(crate) fn release(mut self) {
        self.detach_all();
    }
}

#[cfg(test)]
mod tests;
