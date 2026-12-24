use super::DmaError;
use crate::memory::PAGE_SIZE;
#[cfg(not(test))]
use crate::memory::{self, FrameRange, vm};
use core::{
    ptr::NonNull,
    sync::atomic::{Ordering, fence},
};

/// Bus byte address; not a CPU physical address or a pointer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DmaAddress(pub u64);

/// Which participant may write during a loan, independent of engine direction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DmaDirection {
    /// Device reads CPU data.
    ToDevice,
    /// Device produces data.
    FromDevice,
    /// Both request and response occupy the same allocation.
    Bidirectional,
}

type CacheSync = unsafe fn(usize, usize, DmaDirection, bool);

/// One validated, linear DMA aperture. Peripheral registers are not RAM.
#[derive(Clone, Copy)]
pub struct DmaDevice {
    cpu: u64,
    bus: u64,
    size: u64,
    cache: Option<CacheSync>,
}

impl DmaDevice {
    /// Validate both complete address intervals without allocation or I/O.
    /// # Arguments
    /// * `cpu` - First CPU physical byte.
    /// * `bus` - Corresponding device address.
    /// * `size` - Accessible bytes.
    /// * `cache` - None for coherent RAM, otherwise a nonblocking architecture
    ///   hook receiving an isolated CPU alias, byte count, direction and
    ///   true on publication, false on return. It must complete maintenance
    ///   and ordering before returning.
    /// # Returns
    /// A reusable mapping policy.
    /// # Errors
    /// Invalid for empty or wrapping windows.
    /// # Safety
    /// Bootstrap must establish addressability, coherence and cache line
    /// isolation (line size divides PAGE_SIZE) for this RAM and consumer.
    pub unsafe fn new(
        cpu: u64,
        bus: u64,
        size: u64,
        cache: Option<CacheSync>,
    ) -> Result<Self, DmaError> {
        if size == 0 || cpu.checked_add(size - 1).is_none() || bus.checked_add(size - 1).is_none() {
            return Err(DmaError::Invalid);
        }
        Ok(Self {
            cpu,
            bus,
            size,
            cache,
        })
    }

    /// Translate the whole physical interval. No allocation or I/O.
    /// # Arguments
    /// * `pa` - Start in CPU physical memory.
    /// * `len` - Nonzero extent in bytes.
    /// # Returns
    /// Device-visible first byte.
    /// # Errors
    /// Invalid for an empty or out-of-aperture interval.
    pub fn translate(&self, pa: u64, len: usize) -> Result<DmaAddress, DmaError> {
        let offset = pa.checked_sub(self.cpu).ok_or(DmaError::Invalid)?;
        if len == 0
            || offset
                .checked_add(len as u64)
                .is_none_or(|end| end > self.size)
        {
            return Err(DmaError::Invalid);
        }
        Ok(DmaAddress(self.bus + offset))
    }

    pub(super) fn compatible(&self, other: &Self) -> bool {
        self.cpu == other.cpu
            && self.bus == other.bus
            && self.size == other.size
            && self.cache.is_some() == other.cache.is_some()
    }
}

/// A page-exclusive contiguous allocation. Dropping an outstanding loan
/// deliberately retains its frames: only a confirmed return permits reuse.
pub struct DmaBuffer {
    device: DmaDevice,
    address: DmaAddress,
    va: usize,
    len: usize,
    owner: Option<DmaDirection>,
    #[cfg(not(test))]
    frames: FrameRange,
    #[cfg(test)]
    layout: std::alloc::Layout,
}

impl DmaBuffer {
    /// Allocate and zero isolated backing in bootstrap/task context, outside
    /// owner locks. Never borrows a caller's stack or heap data.
    /// # Arguments
    /// * `device` - Target aperture and cache policy.
    /// * `size` - Usable byte count.
    /// * `alignment` - Power of two required at CPU and bus addresses.
    /// # Returns
    /// CPU-owned, physically contiguous memory.
    /// # Errors
    /// Invalid for zero size, bad alignment, overflow or inaccessible RAM;
    /// Capacity if no suitable contiguous backing exists.
    pub fn allocate(device: &DmaDevice, size: usize, alignment: usize) -> Result<Self, DmaError> {
        let length = size
            .checked_next_multiple_of(PAGE_SIZE)
            .ok_or(DmaError::Invalid)?;
        if size == 0 || !alignment.is_power_of_two() || length > isize::MAX as usize {
            return Err(DmaError::Invalid);
        }
        let align = alignment.max(PAGE_SIZE);
        #[cfg(not(test))]
        let frames = memory::alloc_contiguous_frames_aligned(length / PAGE_SIZE, align)
            .ok_or(DmaError::Capacity)?;
        #[cfg(not(test))]
        let (pa, va) = (frames.start, vm::phys_to_virt(frames.start));
        #[cfg(test)]
        let layout =
            std::alloc::Layout::from_size_align(length, align).map_err(|_| DmaError::Invalid)?;
        #[cfg(test)]
        // SAFETY: nonempty page-aligned host stand-in for the frame allocator.
        let (pa, va) = unsafe {
            let p = NonNull::new(std::alloc::alloc_zeroed(layout)).ok_or(DmaError::Capacity)?;
            (p.as_ptr().addr(), p.as_ptr().addr())
        };
        let mut buffer = Self {
            device: *device,
            address: DmaAddress(0),
            va,
            len: size,
            owner: None,
            #[cfg(not(test))]
            frames,
            #[cfg(test)]
            layout,
        };
        buffer.address = device.translate(pa as u64, size)?;
        if !buffer.address.0.is_multiple_of(alignment as u64) || !va.is_multiple_of(alignment) {
            return Err(DmaError::Invalid);
        }
        #[cfg(not(test))]
        memory::zero_phys_range(frames);
        Ok(buffer)
    }

    /// # Returns
    /// Bus start, including during a loan. No synchronization or allocation.
    pub fn device_address(&self) -> DmaAddress {
        self.address
    }
    /// # Returns
    /// Usable byte count, excluding frame padding. Constant time.
    pub fn len(&self) -> usize {
        self.len
    }
    /// # Returns
    /// Always false: empty DMA allocations are rejected.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Borrow a CPU-owned allocation without synchronization or allocation.
    /// # Returns
    /// Exclusive bytes until the next handoff.
    /// # Errors
    /// Busy during hardware ownership.
    pub fn bytes(&mut self) -> Result<&mut [u8], DmaError> {
        if self.owner.is_some() {
            return Err(DmaError::Busy);
        }
        // SAFETY: exclusive CPU owner of initialized contiguous direct-map bytes.
        Ok(unsafe { core::slice::from_raw_parts_mut(self.va as *mut u8, self.len) })
    }

    /// Borrow the stable alias for a coherent ring protocol. No allocation.
    /// # Returns
    /// A raw pointer, never a slice shared with hardware.
    /// # Errors
    /// Unsupported for streaming mappings or Busy during an exclusive loan.
    /// # Safety
    /// The caller must enforce ring ownership, barriers and lifetime, stop the
    /// device before dropping the owner and never alias a live CPU borrow.
    pub unsafe fn coherent_ptr(&self) -> Result<NonNull<u8>, DmaError> {
        if self.device.cache.is_some() {
            return Err(DmaError::Unsupported);
        }
        if self.owner.is_some() {
            return Err(DmaError::Busy);
        }
        NonNull::new(self.va as *mut u8).ok_or(DmaError::Invalid)
    }

    /// Publish all bytes before programming hardware. Task context, no allocation.
    /// # Arguments
    /// * `direction` - Permitted device access.
    /// # Returns
    /// The bus address of the device-owned buffer.
    /// # Errors
    /// Busy for a second loan.
    pub fn publish(&mut self, direction: DmaDirection) -> Result<DmaAddress, DmaError> {
        if self.owner.is_some() {
            return Err(DmaError::Busy);
        }
        self.sync(direction, true);
        self.owner = Some(direction);
        Ok(self.address)
    }

    /// Synchronize a returned loan in task context, without allocation.
    /// # Returns
    /// CPU ownership after cache maintenance.
    /// # Safety
    /// The device must be quiescent with all outstanding accesses drained.
    pub unsafe fn reclaim(&mut self) {
        if let Some(direction) = self.owner.take() {
            self.sync(direction, false);
        }
    }

    fn sync(&self, direction: DmaDirection, publish: bool) {
        if let Some(cache) = self.device.cache {
            // SAFETY: page-isolated owner; bootstrap supplied the cache hook.
            unsafe { cache(self.va, self.len, direction, publish) }
        } else {
            fence(if publish {
                Ordering::Release
            } else {
                Ordering::Acquire
            });
        }
    }

    pub(super) fn available(&self, device: &DmaDevice) -> bool {
        self.owner.is_none() && self.device.compatible(device)
    }
}

impl Drop for DmaBuffer {
    fn drop(&mut self) {
        if self.owner.is_some() {
            return;
        }
        #[cfg(not(test))]
        memory::free_contiguous_frames(self.frames);
        #[cfg(test)]
        // SAFETY: unique CPU-owned host allocation with the original layout.
        unsafe {
            std::alloc::dealloc(self.va as *mut u8, self.layout);
        }
    }
}
