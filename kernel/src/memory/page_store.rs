//! Sparse, shared byte storage. All operations and final drops run in ordinary
//! task context, outside spinlocks, scheduler ownership and IRQ exclusion.
//! The slot serializes kernel operations, not accesses through live mappings.

mod budget;
mod page;
#[cfg(test)]
mod tests;

use super::{PAGE_SIZE, PhysAddr};
use crate::sync::Slot;
use alloc::{sync::Arc, vec::Vec};
pub(crate) use budget::{Budget, Charge};
use core::ops::Range;
use page::Page;

/// Storage errors leave the original length, contents and pins intact.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StoreError {
    /// Arithmetic overflow, misalignment, or a range outside the object.
    InvalidRange,
    /// The caller's shared byte budget is exhausted.
    Quota,
    /// No physical frame or kernel index storage available.
    NoMemory,
    /// Truncation would invalidate part of a pinned page.
    Busy,
}

/// Share one `Arc<PageStore>` across open descriptions and mappings.
/// The object has no file cursor, process address or page-table ownership.
pub(crate) struct PageStore {
    state: Slot<State>,
}

struct State {
    len: usize,
    anonymous: bool,
    pages: Vec<Page>, // Sorted by logical page number, holes omitted.
    charge: Charge,
}

/// Owns a page interval, not a byte lock. Drop can wait for the store lease.
/// Invalidate all translations using this pin before releasing it.
pub(crate) struct PagePin {
    store: Arc<PageStore>,
    pages: Range<usize>,
}

impl PageStore {
    /// Construct empty backing. The caller supplies the shared object identity.
    /// # Arguments
    /// * `budget` - Accounting domain for resident frames and index capacity.
    /// # Returns
    /// A zero-length store, without allocating, blocking or changing IRQ state.
    pub(crate) fn new(budget: Arc<Budget>) -> Self {
        Self {
            state: Slot::new(State {
                len: 0,
                anonymous: false,
                pages: Vec::new(),
                charge: Charge::new(budget),
            }),
        }
    }

    /// Construct unnamed backing. Unmapped pages without peer pins are discarded.
    /// # Arguments
    /// * `length` - Rounded size of the new mapping.
    /// # Returns
    /// A sparse store, with its control data charged to the global metadata limit.
    /// Task context only; allocates without holding locks.
    /// # Errors
    /// Fails with `NoMemory` on metadata pressure.
    pub(crate) fn anonymous(length: usize) -> Result<Arc<Self>, StoreError> {
        let store = Self::new(Arc::new(Budget::new(usize::MAX)));
        store.state.with(|state| {
            state.len = length;
            state.anonymous = true;
            state.reserve(0, 0)
        })?;
        Ok(Arc::new(store))
    }

    /// Observe the logical byte length, including holes.
    /// # Returns
    /// A snapshot under the task lease. May sleep; no allocation.
    pub(crate) fn len(&self) -> usize {
        self.state.with(|state| state.len)
    }

    /// Sample logical size and resident data together for filesystem metadata.
    /// # Returns
    /// Byte length and resident frame count, excluding holes and index storage.
    /// May sleep for the task lease; no allocation or IRQ changes.
    pub(crate) fn usage(&self) -> (usize, usize) {
        self.state.with(|state| (state.len, state.pages.len()))
    }

    /// Read into kernel staging, synthesizing zeroes for absent pages.
    /// # Arguments
    /// * `offset` - First logical byte.
    /// * `out` - Destination, left untouched beyond the returned prefix.
    /// # Returns
    /// Bytes read, clipped at EOF (zero at or past EOF). May sleep; no allocation.
    /// # Errors
    /// `InvalidRange` if the requested byte interval overflows.
    pub(crate) fn read(&self, offset: usize, out: &mut [u8]) -> Result<usize, StoreError> {
        offset
            .checked_add(out.len())
            .ok_or(StoreError::InvalidRange)?;
        self.state.with(|state| {
            let count = out.len().min(state.len.saturating_sub(offset));
            let mut cursor = state.lower_bound(offset / PAGE_SIZE);
            for (page, within, bytes) in chunks(offset, count) {
                match state.pages.get(cursor) {
                    Some(entry) if entry.number == page => {
                        entry.read(within, &mut out[bytes]);
                        cursor += 1;
                    }
                    _ => out[bytes].fill(0),
                }
            }
            Ok(count)
        })
    }

    /// Write a complete interval, extending EOF only for nonempty input.
    /// # Arguments
    /// * `offset` - First logical byte; a gap before it remains sparse.
    /// * `data` - Kernel staging bytes.
    /// # Returns
    /// End offset of the write. May sleep and allocate missing pages and index space.
    /// # Errors
    /// `InvalidRange` on overflow, `Quota` or `NoMemory` before any byte changes.
    pub(crate) fn write(&self, offset: usize, data: &[u8]) -> Result<usize, StoreError> {
        self.state.with(|state| state.write(offset, data))
    }

    /// Select EOF and write under the same task lease across all callers.
    /// # Arguments
    /// * `data` - Kernel staging bytes.
    /// # Returns
    /// End offset of this append. May sleep and allocate as for `write`.
    /// # Errors
    /// `InvalidRange`, `Quota` or `NoMemory`; no short appends.
    pub(crate) fn append(&self, data: &[u8]) -> Result<usize, StoreError> {
        self.state.with(|state| state.write(state.len, data))
    }

    /// Change logical length. Growing never allocates frames.
    /// # Arguments
    /// * `len` - New byte length.
    /// # Returns
    /// Success after clearing the retained tail and reclaiming discarded pages.
    /// May sleep and compact index storage in task context.
    /// # Errors
    /// `Busy` if any discarded byte is in a pinned page, including a partial one.
    pub(crate) fn resize(&self, len: usize) -> Result<(), StoreError> {
        self.state.with(|state| {
            if len < state.len {
                let first = state.lower_bound(len / PAGE_SIZE);
                if state.pages[first..].iter().any(|page| page.pins != 0) {
                    return Err(StoreError::Busy);
                }
                state.clear_tail(len);
                let keep = state.lower_bound(len.div_ceil(PAGE_SIZE));
                state.pages.truncate(keep);
                state.compact();
            } else if len > state.len {
                state.clear_tail(state.len);
            }
            state.len = len;
            Ok(())
        })
    }

    /// Materialize and retain a nonempty interval, without extending EOF.
    /// # Arguments
    /// * `offset` - Page-aligned byte offset within this store.
    /// * `len` - Byte length within EOF. Pins include the full last page.
    /// # Returns
    /// An independent owner of the covered pages. May sleep and allocate in task context.
    /// # Errors
    /// `InvalidRange` for zero length, misalignment, overflow or crossing EOF;
    /// `Quota` or `NoMemory` before publishing any new frame or pin.
    pub(crate) fn pin(self: &Arc<Self>, offset: usize, len: usize) -> Result<PagePin, StoreError> {
        if len == 0 || !offset.is_multiple_of(PAGE_SIZE) {
            return Err(StoreError::InvalidRange);
        }
        let end = offset.checked_add(len).ok_or(StoreError::InvalidRange)?;
        let pages = offset / PAGE_SIZE..end.div_ceil(PAGE_SIZE);
        self.state.with(|state| {
            if end > state.len {
                return Err(StoreError::InvalidRange);
            }
            let start = state.populate(pages.clone())?;
            if pages.end == state.len.div_ceil(PAGE_SIZE) {
                state.clear_tail(state.len);
            }
            // Each count is bounded by the number of strong store references.
            let store = Arc::clone(self);
            for page in &mut state.pages[start..start + pages.len()] {
                page.pins += 1;
            }
            Ok(PagePin { store, pages })
        })
    }
}

impl PagePin {
    /// Resolve the object and first byte of this interval.
    /// # Returns
    /// Stable backing identity and aligned byte offset without waiting or allocating.
    pub(crate) fn backing(&self) -> (&Arc<PageStore>, usize) {
        (&self.store, self.pages.start * PAGE_SIZE)
    }

    /// Acquire an independent mapping of an already pinned interval.
    /// # Returns
    /// A second pin without touching any data, including partial tails.
    /// May wait for the lease; does not allocate.
    pub(crate) fn duplicate(&self) -> Self {
        self.store.state.with(|state| {
            let first = state.lower_bound(self.pages.start);
            for page in &mut state.pages[first..first + self.pages.len()] {
                page.pins += 1;
            }
        });
        Self {
            store: self.store.clone(),
            pages: self.pages.clone(),
        }
    }

    /// Snapshot pinned frames for one translation batch.
    /// # Arguments
    /// * `out` - Scratch space for exactly the pinned pages.
    /// # Returns
    /// Nothing; may wait for the lease, without allocation.
    /// # Panics
    /// If scratch space and pin intervals disagree.
    pub(crate) fn frames(&self, out: &mut [PhysAddr]) {
        assert_eq!(out.len(), self.pages.len());
        self.store.state.with(|state| {
            let first = state.lower_bound(self.pages.start);
            for (dest, page) in out.iter_mut().zip(&state.pages[first..]) {
                *dest = page.pa;
            }
        });
    }

    #[cfg(test)]
    /// Look up a frame before entering the VM update critical section.
    /// # Arguments
    /// * `index` - Zero-based page index relative to this pin.
    /// # Returns
    /// Physical base while pinned, or `None` outside the interval. Can sleep;
    /// no allocation. A translation must not outlive its covering pin.
    pub(crate) fn frame(&self, index: usize) -> Option<PhysAddr> {
        if index >= self.pages.len() {
            return None;
        }
        let number = self.pages.start + index;
        self.store
            .state
            .with(|state| Some(state.pages[state.lower_bound(number)].pa))
    }

    /// Partition ownership without acquiring new pins or touching translations.
    /// # Arguments
    /// * `at` - Number of whole pages to keep in the left half.
    /// # Returns
    /// The right half, without allocation, waiting or IRQ changes.
    /// # Errors
    /// `InvalidRange` if either half would be empty.
    pub(crate) fn split_off(&mut self, at: usize) -> Result<Self, StoreError> {
        if at == 0 || at >= self.pages.len() {
            return Err(StoreError::InvalidRange);
        }
        let split = self.pages.start + at;
        let pages = split..self.pages.end;
        self.pages.end = split;
        Ok(Self {
            store: Arc::clone(&self.store),
            pages,
        })
    }
}

impl Drop for PagePin {
    fn drop(&mut self) {
        self.store.state.with(|state| {
            let first = state.lower_bound(self.pages.start);
            let mut discard = false;
            for page in &mut state.pages[first..first + self.pages.len()] {
                page.pins -= 1;
                discard |= page.pins == 0;
            }
            if state.anonymous && discard {
                state.pages.retain(|page| page.pins != 0);
                state.compact();
            }
        });
    }
}

/// Split a checked byte interval into (page number, in-page offset, staging range).
fn chunks(offset: usize, count: usize) -> impl Iterator<Item = (usize, usize, Range<usize>)> {
    let mut done = 0;
    core::iter::from_fn(move || {
        if done == count {
            return None;
        }
        let pos = offset + done;
        let within = pos % PAGE_SIZE;
        let start = done;
        done += (PAGE_SIZE - within).min(count - done);
        Some((pos / PAGE_SIZE, within, start..done))
    })
}

impl State {
    fn lower_bound(&self, number: usize) -> usize {
        self.pages.partition_point(|page| page.number < number)
    }

    // Mapped writers may have touched bytes past EOF since the last shrink.
    fn clear_tail(&mut self, end: usize) {
        let offset = end % PAGE_SIZE;
        if offset != 0 {
            let number = end / PAGE_SIZE;
            let index = self.lower_bound(number);
            if let Some(page) = self
                .pages
                .get_mut(index)
                .filter(|page| page.number == number)
            {
                page.clear_from(offset);
            }
        }
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<usize, StoreError> {
        if data.is_empty() {
            return Ok(offset);
        }
        let end = offset
            .checked_add(data.len())
            .ok_or(StoreError::InvalidRange)?;
        let first = self.populate(offset / PAGE_SIZE..end.div_ceil(PAGE_SIZE))?;
        if offset > self.len {
            self.clear_tail(self.len);
        }
        for (page, (_, within, bytes)) in self.pages[first..]
            .iter_mut()
            .zip(chunks(offset, data.len()))
        {
            page.write(within, &data[bytes]);
        }
        self.len = self.len.max(end);
        Ok(end)
    }

    // The slot hides the index during preparation. Existing bytes are not touched
    // until the entire range is backed. Return its first index in the sorted Vec.
    fn populate(&mut self, range: Range<usize>) -> Result<usize, StoreError> {
        let first = self.lower_bound(range.start);
        let last = self.lower_bound(range.end);
        let missing = range.len() - (last - first);
        if missing == 0 {
            return Ok(first);
        }

        let count = self.pages.len() + missing;
        let capacity = self.pages.capacity();
        // Amortize sequential growth, but do not deny a write for spare slots.
        let target = if count > capacity
            && count < capacity * 2
            && self.reserve(count, capacity * 2).is_ok()
        {
            capacity * 2
        } else {
            self.reserve(count, count.max(capacity))?;
            count.max(capacity)
        };

        if let Err(error) = self.insert(range, first..last, target) {
            self.refund();
            return Err(error);
        }
        Ok(first)
    }

    fn reserve(&mut self, count: usize, capacity: usize) -> Result<(), StoreError> {
        let overhead = if self.anonymous {
            size_of::<PageStore>() + size_of::<Budget>()
        } else {
            0
        };
        let index = capacity
            .checked_mul(size_of::<Page>())
            .and_then(|bytes| bytes.checked_add(overhead))
            .ok_or(StoreError::InvalidRange)?;
        let bytes = count
            .checked_mul(PAGE_SIZE)
            .ok_or(StoreError::InvalidRange)?;
        self.charge.resize_storage(bytes, index)
    }

    fn refund(&mut self) {
        self.reserve(self.pages.len(), self.pages.capacity())
            .expect("already charged");
    }

    fn insert(
        &mut self,
        range: Range<usize>,
        occupied: Range<usize>,
        target: usize,
    ) -> Result<(), StoreError> {
        if target <= self.pages.capacity() {
            return Self::fill(&mut self.pages, range, occupied);
        }

        // Retain the old allocation until all frames are ready. Rollback
        // moves the original entries back without allocating or cloning.
        let mut larger = Vec::new();
        larger
            .try_reserve_exact(target)
            .map_err(|_| StoreError::NoMemory)?;
        larger.append(&mut self.pages);
        if let Err(error) = Self::fill(&mut larger, range, occupied) {
            self.pages.append(&mut larger);
            return Err(error);
        }
        self.pages = larger;
        Ok(())
    }

    fn fill(
        pages: &mut Vec<Page>,
        range: Range<usize>,
        occupied: Range<usize>,
    ) -> Result<(), StoreError> {
        let original = pages.len();
        let mut cursor = occupied.start;
        for number in range {
            if cursor < occupied.end && pages[cursor].number == number {
                cursor += 1;
                continue;
            }
            match Page::new(number) {
                Ok(page) => pages.push(page),
                Err(error) => {
                    pages.truncate(original);
                    return Err(error);
                }
            }
        }
        // Only filling holes before existing entries can disturb the order.
        if occupied.start < original {
            pages[occupied.start..].sort_unstable_by_key(|page| page.number);
        }
        Ok(())
    }

    fn compact(&mut self) {
        // Shrink cannot depend on a successful allocation. If compaction fails,
        // keep charging the actual index capacity until it can be reclaimed.
        let mut smaller = Vec::new();
        if self.pages.len() <= self.pages.capacity() / 2
            && smaller.try_reserve_exact(self.pages.len()).is_ok()
        {
            smaller.append(&mut self.pages);
            self.pages = smaller;
        }
        self.refund();
    }
}
