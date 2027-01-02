//! Only physical data frames, never index entries, are shared with EL0.

use super::{PAGE_SIZE, StoreError};
use crate::memory::{self, FrameRange, PhysAddr, phys_to_kernel_va};
#[cfg(not(test))]
use crate::memory::{alloc_frame, free_frame};
#[cfg(test)]
use crate::test_arch_stubs::vm::{alloc_frame, free_frame};
use core::sync::atomic::{AtomicU8, Ordering};

/// Moving an index entry never moves the frame. Only the store owns it.
pub(super) struct Page {
    pub(super) number: usize,
    pub(super) pa: PhysAddr,
    pub(super) pins: usize,
}

impl Page {
    pub(super) fn new(number: usize) -> Result<Self, StoreError> {
        let pa = alloc_frame().ok_or(StoreError::NoMemory)?;
        let mut page = Self {
            number,
            pa,
            pins: 0,
        };
        page.clear_from(0);
        Ok(page)
    }

    fn shared(&self) -> &[AtomicU8] {
        // SAFETY: the initialized frame stays live under the store lease.
        // AtomicU8 has byte layout and permits interior mutation. No exclusive
        // reference to mapped bytes exists. This does not synchronize records.
        unsafe {
            core::slice::from_raw_parts(phys_to_kernel_va(self.pa) as *const AtomicU8, PAGE_SIZE)
        }
    }

    pub(super) fn read(&self, offset: usize, out: &mut [u8]) {
        assert!(offset < PAGE_SIZE && out.len() <= PAGE_SIZE - offset);
        if self.pins == 0 {
            // SAFETY: no mapping can access the frame without a pin. The store
            // lease excludes all other kernel access; output is separate staging.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    phys_to_kernel_va(self.pa + offset) as *const u8,
                    out.as_mut_ptr(),
                    out.len(),
                );
            }
        } else {
            for (dst, src) in out.iter_mut().zip(&self.shared()[offset..]) {
                *dst = src.load(Ordering::Relaxed);
            }
        }
    }

    pub(super) fn write(&mut self, offset: usize, data: &[u8]) {
        assert!(offset < PAGE_SIZE && data.len() <= PAGE_SIZE - offset);
        if self.pins == 0 {
            memory::copy_bytes_to_phys(self.pa + offset, data);
        } else {
            for (dst, &src) in self.shared()[offset..].iter().zip(data) {
                dst.store(src, Ordering::Relaxed);
            }
        }
    }

    pub(super) fn clear_from(&mut self, offset: usize) {
        if self.pins == 0 {
            memory::zero_phys_range(FrameRange {
                start: self.pa + offset,
                end: self.pa + PAGE_SIZE,
            });
        } else {
            for byte in &self.shared()[offset..] {
                byte.store(0, Ordering::Relaxed);
            }
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        debug_assert_eq!(self.pins, 0);
        free_frame(self.pa);
    }
}
