//! Eager, non-executable mappings in the gap between the break and stack guard.

use super::{DataPages, UserRegions, VmError};
use crate::{
    errno::{self, Errno},
    fs::vfs::Location,
    memory::{
        PAGE_SIZE, align_up,
        page_store::{PagePin, PageStore, StoreError},
        vm::UserMapFlags,
    },
};
use alloc::{sync::Arc, vec::Vec};
use core::ops::Range;

const PROT_READ: usize = 1;
const PROT_WRITE: usize = 2;
const MAP_SHARED: usize = 1;
const MAP_PRIVATE: usize = 2;
const MAP_ANONYMOUS: usize = 0x20;

pub(super) struct Mapping {
    pub(super) range: Range<usize>,
    flags: UserMapFlags,
    // None: the root owns each frame. Some: this pin owns the translation
    // rights. Keep the mount busy until after the pin is released.
    shared: Option<Shared>,
}

struct Shared {
    pin: PagePin,
    location: Option<Location>,
}

unsafe extern "C" {
    fn arch_load_shared_u32(alias: usize) -> u32;
}

/// Borrowing the mapping keeps its page pin and backing identity live.
pub(crate) struct SharedWord<'a> {
    pub(super) store: &'a Arc<PageStore>,
    offset: usize,
    alias: usize,
}

impl SharedWord<'_> {
    /// Identify this word independently of the caller's virtual address.
    /// # Returns
    /// Store identity and byte offset. Valid only while borrowed; no allocation or wait.
    pub(crate) fn key(&self) -> (usize, usize) {
        (Arc::as_ptr(self.store) as usize, self.offset)
    }

    /// Sample the word with acquire ordering, including with IRQs masked.
    /// # Returns
    /// One aligned value. No user pointer walk, allocation, or blocking.
    pub(crate) fn load(&self) -> u32 {
        // SAFETY: the borrowed image pins the aligned, directly mapped frame.
        unsafe { arch_load_shared_u32(self.alias) }
    }
}

impl Mapping {
    fn split_off(&mut self, at: usize) -> Self {
        let pages = (at - self.range.start) / PAGE_SIZE;
        let shared = self.shared.as_mut().map(|s| Shared {
            pin: s.pin.split_off(pages).expect("interior page boundary"),
            location: s.location.clone(),
        });
        let range = at..self.range.end;
        self.range.end = at;
        Self {
            range,
            flags: self.flags,
            shared,
        }
    }
}

fn rounded(len: usize) -> Result<usize, Errno> {
    if len == 0 {
        return Err(errno::EINVAL);
    }
    align_up(len, PAGE_SIZE).ok_or(errno::EOVERFLOW)
}

fn store_errno(err: StoreError) -> Errno {
    match err {
        StoreError::InvalidRange => errno::EINVAL,
        StoreError::NoMemory => errno::ENOMEM,
        StoreError::Quota => errno::ENOSPC,
        StoreError::Busy => errno::EBUSY,
    }
}

impl UserRegions {
    fn gap(&self, hint: usize, size: usize) -> Result<Range<usize>, Errno> {
        let floor = align_up(self.brk.current, PAGE_SIZE).ok_or(errno::ENOMEM)?;
        if hint >= floor
            && hint.is_multiple_of(PAGE_SIZE)
            && let Some(end) = hint.checked_add(size)
            && end <= self.stack_guard
            && self
                .mappings
                .iter()
                .all(|m| end <= m.range.start || hint >= m.range.end)
        {
            return Ok(hint..end);
        }
        let mut high = self.stack_guard;
        for mapping in self.mappings.iter().rev() {
            if high - mapping.range.end >= size {
                return Ok(high - size..high);
            }
            high = mapping.range.start;
        }
        if high - floor < size {
            return Err(errno::ENOMEM);
        }
        Ok(high - size..high)
    }

    /// Place one complete mapping, resolving a file descriptor only for shared files.
    /// # Arguments
    /// * `args` - Address hint, length, protection, flags, FD and byte offset.
    /// * `resolve` - Retain the open file's store and mount for the requested access.
    /// # Returns
    /// Page-aligned address. May allocate and sleep outside the PTE batch.
    /// # Errors
    /// Invalid or unsupported request, descriptor errors, quota or memory exhaustion.
    pub(crate) fn map(
        &mut self,
        args: [usize; 6],
        resolve: impl FnOnce(usize, bool) -> Result<(Arc<PageStore>, Location), Errno>,
    ) -> Result<usize, Errno> {
        let [hint, len, prot, mode, fd, offset] = args;
        let size = rounded(len)?;
        if offset > isize::MAX as usize || !offset.is_multiple_of(PAGE_SIZE) {
            return Err(errno::EINVAL);
        }
        if offset
            .checked_add(len)
            .is_none_or(|end| end > isize::MAX as usize)
        {
            return Err(errno::EOVERFLOW);
        }
        if mode & !(MAP_PRIVATE | MAP_SHARED | MAP_ANONYMOUS) != 0
            || !(prot == PROT_READ || prot == PROT_READ | PROT_WRITE)
        {
            return Err(errno::ENOTSUP);
        }
        let anonymous = mode & MAP_ANONYMOUS != 0;
        if !matches!(mode & !MAP_ANONYMOUS, MAP_SHARED | MAP_PRIVATE)
            || (anonymous && (offset != 0 || fd != usize::MAX))
        {
            return Err(errno::EINVAL);
        }
        if mode == MAP_PRIVATE {
            return Err(errno::ENOTSUP);
        }
        let writable = prot & PROT_WRITE != 0;
        let flags = if writable {
            UserMapFlags::WRITE
        } else {
            UserMapFlags::empty()
        };
        let range = self.gap(hint, size)?;
        let start = range.start;
        self.mappings.try_reserve(1).map_err(|_| errno::ENOMEM)?;
        let shared = if mode & MAP_SHARED != 0 {
            let (store, location) = if anonymous {
                let store = PageStore::anonymous(size).map_err(store_errno)?;
                (store, None)
            } else {
                let (store, location) = resolve(fd, writable)?;
                (store, Some(location))
            };
            let pin = install_shared(&mut self.pages, range.clone(), flags, || {
                store.pin(offset, len)
            })?;
            Some(Shared { pin, location })
        } else {
            self.pages
                .install_private(range.clone(), None, flags)
                .map_err(|_| errno::ENOMEM)?;
            None
        };
        let index = self.mappings.partition_point(|m| m.range.start < start);
        self.mappings.insert(
            index,
            Mapping {
                range,
                flags,
                shared,
            },
        );
        Ok(start)
    }

    /// Resolve a word while the sole image owner holds its dynamic mappings.
    /// # Arguments
    /// * `va` - Address of a four-byte word in a readable shared mapping.
    /// # Returns
    /// A word tied to the mapping pin. No wait or allocation.
    /// # Errors
    /// EINVAL for misalignment; EFAULT for private or unmapped addresses.
    pub(crate) fn shared_word(&self, va: usize) -> Result<SharedWord<'_>, Errno> {
        if !va.is_multiple_of(size_of::<u32>()) {
            return Err(errno::EINVAL);
        }
        // Every mapping is page-aligned and readable. An aligned word
        // containing one mapped byte therefore lies entirely in that page.
        let index = self.mappings.partition_point(|m| m.range.end <= va);
        let mapping = self.mappings.get(index).ok_or(errno::EFAULT)?;
        let delta = va.checked_sub(mapping.range.start).ok_or(errno::EFAULT)?;
        let (store, offset) = mapping.shared.as_ref().ok_or(errno::EFAULT)?.pin.backing();
        Ok(SharedWord {
            store,
            offset: offset + delta,
            alias: crate::memory::phys_to_kernel_va(self.pages.mapped_pa(va)),
        })
    }

    /// Remove only mmap-owned pages in a range, ignoring unmapped holes.
    /// # Arguments
    /// * `start` - Aligned virtual start.
    /// * `len` - Nonzero length, rounded up to whole pages.
    /// # Returns
    /// Zero after invalidation. May sleep when releasing pins.
    /// # Errors
    /// Bad alignment, overflow or failure to reserve an interior split.
    pub(crate) fn unmap(&mut self, start: usize, len: usize) -> Result<usize, Errno> {
        if !start.is_multiple_of(PAGE_SIZE) {
            return Err(errno::EINVAL);
        }
        let end = start.checked_add(rounded(len)?).ok_or(errno::EOVERFLOW)?;
        let first = self.mappings.partition_point(|m| m.range.end <= start);
        let last = self.mappings.partition_point(|m| m.range.start < end);
        if first == last {
            return Ok(0);
        }
        let left = self.mappings[first].range.start < start;
        let right = self.mappings[last - 1].range.end > end;
        if left && right && last == first + 1 {
            self.mappings.try_reserve(1).map_err(|_| errno::ENOMEM)?;
        }
        self.pages
            .detach(self.mappings[first..last].iter().map(|m| {
                (
                    start.max(m.range.start)..end.min(m.range.end),
                    m.shared.is_none(),
                )
            }));
        // No fallible work remains. Keep the outer halves and drop only
        // pins covering the gap, after the complete TLB batch.
        let suffix = right.then(|| self.mappings[last - 1].split_off(end));
        if left {
            drop(self.mappings[first].split_off(start));
        }
        let keep = first + usize::from(left);
        self.mappings.drain(keep..last);
        if let Some(suffix) = suffix {
            self.mappings.insert(keep, suffix);
        }
        Ok(0)
    }

    pub(super) fn clone_mappings(&mut self, parent: &Self) -> Result<(), VmError> {
        self.mappings
            .try_reserve_exact(parent.mappings.len())
            .map_err(|_| VmError::OutOfFrames)?;
        for mapping in &parent.mappings {
            let range = mapping.range.clone();
            let flags = mapping.flags;
            let shared = if let Some(shared) = &mapping.shared {
                let pin = install_shared(&mut self.pages, range.clone(), flags, || {
                    Ok(shared.pin.duplicate())
                })
                .map_err(|_| VmError::OutOfFrames)?;
                Some(Shared {
                    pin,
                    location: shared.location.clone(),
                })
            } else {
                self.pages
                    .install_private(range.clone(), Some(&parent.pages), flags)?;
                None
            };
            self.mappings.push(Mapping {
                range,
                flags,
                shared,
            });
        }
        Ok(())
    }

    pub(super) fn detach_all(&mut self) {
        let heap = (self.brk.base..self.brk.current, true);
        self.pages.detach(
            core::iter::once(heap).chain(
                self.mappings
                    .iter()
                    .map(|m| (m.range.clone(), m.shared.is_none())),
            ),
        );
    }
}

fn install_shared(
    pages: &mut DataPages,
    range: Range<usize>,
    flags: UserMapFlags,
    pin: impl FnOnce() -> Result<PagePin, StoreError>,
) -> Result<PagePin, Errno> {
    let count = range.len() / PAGE_SIZE;
    let mut frames = Vec::new();
    frames.try_reserve_exact(count).map_err(|_| errno::ENOMEM)?;
    frames.resize(count, 0);
    pages
        .reserve_shared(range.clone())
        .map_err(|_| errno::ENOMEM)?;
    let pin = pin().map_err(|error| {
        pages.remove(range.clone(), false);
        store_errno(error)
    })?;
    pin.frames(&mut frames);
    pages.publish_shared(range, &frames, flags);
    Ok(pin)
}
