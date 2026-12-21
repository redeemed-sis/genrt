//! The program break bounds the owned prefix `[base, page_ceil(current))`.
//! Only the byte boundary, not a second list of physical frames, is tracked.

use super::pages::DataPages;
use super::{OwnedUserAddressSpace, StagedUserAddressSpace, VmError, current_user_address_space};
use crate::{
    config::USER_HEAP_MAX,
    memory::{PAGE_SIZE, align_up},
};

/// Exclusive heap capability. Kept in the image except during a synchronous
/// operation on its sole running thread. Like the root, it is released explicitly.
pub(crate) struct ProgramBreak {
    pages: DataPages,
    base: usize,
    current: usize,
    limit: usize,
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
    pub(crate) fn init_brk(
        &mut self,
        segments: impl Iterator<Item = (usize, usize)>,
        stack_base: usize,
    ) -> Result<(), VmError> {
        if self.program_break.is_some() {
            return Err(VmError::AlreadyMapped);
        }
        let mut end = 0;
        for (start, size) in segments {
            end = end.max(start.checked_add(size).ok_or(VmError::InvalidRange)?);
        }
        let base = align_up(end, PAGE_SIZE).ok_or(VmError::InvalidRange)?;
        let guard = stack_base
            .checked_sub(PAGE_SIZE)
            .ok_or(VmError::InvalidRange)?;
        if base == 0 || base > guard || !stack_base.is_multiple_of(PAGE_SIZE) {
            return Err(VmError::InvalidRange);
        }
        let limit = base
            .checked_add(USER_HEAP_MAX)
            .ok_or(VmError::InvalidRange)?
            .min(guard);
        self.program_break = Some(ProgramBreak {
            pages: DataPages::new(self.root_pa),
            base,
            current: base,
            limit,
        });
        Ok(())
    }

    /// Eagerly copy heap pages into a distinct, unpublished child root.
    /// # Arguments
    /// * `parent` - Current parent's exclusively held, stable heap.
    /// # Returns
    /// Success after copying all mapped pages in task context outside locks.
    /// # Errors
    /// Existing heap, allocation or mapping failure. Rolls back partial copies.
    pub(crate) fn clone_brk(&mut self, parent: &ProgramBreak) -> Result<(), VmError> {
        if self.program_break.is_some() {
            return Err(VmError::AlreadyMapped);
        }
        let mut child = ProgramBreak {
            pages: DataPages::new(self.root_pa),
            base: parent.base,
            current: parent.base,
            limit: parent.limit,
        };
        child.resize(parent.current, Some(&parent.pages))?;
        self.program_break = Some(child);
        Ok(())
    }
}

impl OwnedUserAddressSpace {
    /// Check out just the heap, leaving the published identity readable.
    /// # Returns
    /// Unique capability for the current eligible CPU/root, or none for an
    /// inactive, retained, foreign or already borrowed heap. No allocation.
    pub(crate) fn take_current_brk(&mut self) -> Option<ProgramBreak> {
        self.take_brk_for(current_user_address_space())
    }

    fn take_brk_for(&mut self, current: Option<super::AddressSpaceId>) -> Option<ProgramBreak> {
        if current != Some(self.id) {
            return None;
        }
        self.program_break.take()
    }

    /// End the synchronous heap operation before permitting any handoff.
    /// # Arguments
    /// * `program_break` - The capability taken from this owner.
    /// # Returns
    /// Restores ownership without allocation or blocking.
    /// # Panics
    /// Panics on a mismatched root or duplicate return.
    pub(crate) fn restore_brk(&mut self, program_break: ProgramBreak) {
        assert!(self.program_break.is_none() && self.id.root_pa() == program_break.pages.root);
        self.program_break = Some(program_break);
    }
}

impl ProgramBreak {
    /// Query or adjust this process's byte break in a nonblocking task window.
    /// # Arguments
    /// * `requested` - Absolute byte address, or zero to query.
    /// # Returns
    /// Committed break. Work is bounded by the configured heap, not hard RT.
    /// # Errors
    /// Invalid range, frame exhaustion or mapping failure leaves the old heap intact.
    pub(crate) fn set(&mut self, requested: usize) -> Result<usize, VmError> {
        self.resize(requested, None)
    }

    fn resize(&mut self, requested: usize, source: Option<&DataPages>) -> Result<usize, VmError> {
        if requested == 0 || requested == self.current {
            return Ok(self.current);
        }
        if !(self.base..=self.limit).contains(&requested) {
            return Err(VmError::InvalidRange);
        }
        let old_end = align_up(self.current, PAGE_SIZE).ok_or(VmError::InvalidRange)?;
        let new_end = align_up(requested, PAGE_SIZE).ok_or(VmError::InvalidRange)?;
        if requested < self.current {
            self.pages.remove(new_end..old_end);
        } else {
            self.pages.install(old_end..new_end, source)?;
            if self.current < old_end {
                // Userspace can dirty the unused tail after a shrink. Clear newly
                // visible bytes only after every fallible mapping has succeeded.
                self.pages
                    .zero_tail(self.current, requested.min(old_end) - self.current);
            }
        }
        self.current = requested;
        Ok(requested)
    }

    /// Consume every mapped frame of a terminal or discarded image.
    /// # Returns
    /// Nothing. Bounded by the heap ceiling; call outside locks, in task
    /// context, only for an inactive root or the current thread at exit.
    pub(crate) fn release(mut self) {
        self.pages.remove(self.base..self.current);
    }
}

#[cfg(test)]
mod tests;
