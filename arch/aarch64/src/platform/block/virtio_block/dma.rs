//! QEMU virt's coherent DMA and direct physical-address HAL.

use core::ptr::NonNull;
use kernel::{
    block::MAX_BOOT_DEVICES,
    dma::{DmaBuffer, DmaDevice},
    memory::{PAGE_SIZE, vm},
    sync::SpinLock,
};
use virtio_drivers::{BufferDirection, Hal};

// The stateless HAL returns raw aliases, not owner objects. Keep the two
// split-ring allocations and one request per transport until dma_dealloc.
const OWNERS: usize = 3 * MAX_BOOT_DEVICES;
static PAGES: SpinLock<[Option<DmaBuffer>; OWNERS]> = SpinLock::new([const { None }; OWNERS]);
static DEVICE: SpinLock<Option<DmaDevice>> = SpinLock::new(None);

pub(super) struct Dma;
impl Dma {
    pub(super) fn configure(device: DmaDevice) {
        *DEVICE.lock() = Some(device);
    }
}

// SAFETY: coherent aliases belong exclusively to the split queue or its
// request. The ring protocol supplies publication/acquire barriers. An
// uncertain completion forgets Resources and therefore keeps every owner.
unsafe impl Hal for Dma {
    fn dma_alloc(pages: usize, _direction: BufferDirection) -> (u64, NonNull<u8>) {
        let allocate = || {
            let device = (*DEVICE.lock())?;
            let buffer =
                DmaBuffer::allocate(&device, pages.checked_mul(PAGE_SIZE)?, PAGE_SIZE).ok()?;
            let pa = buffer.device_address().0;
            if pa == 0 {
                return None;
            }
            // SAFETY: permanent owner retained below until the HAL returns it.
            let va = unsafe { buffer.coherent_ptr().ok()? };
            *PAGES.lock().iter_mut().find(|p| p.is_none())? = Some(buffer);
            Some((pa, va))
        };
        allocate().unwrap_or((0, NonNull::dangling()))
    }

    unsafe fn dma_dealloc(pa: u64, va: NonNull<u8>, pages: usize) -> i32 {
        let old = {
            let mut owners = PAGES.lock();
            owners
                .iter_mut()
                .find(|p| {
                    p.as_ref().is_some_and(|b| {
                        // SAFETY: compare aliases only; caller has quiesced the queue.
                        b.device_address().0 == pa
                            && unsafe { b.coherent_ptr() } == Ok(va)
                            && Some(b.len()) == pages.checked_mul(PAGE_SIZE)
                    })
                })
                .and_then(Option::take)
        };
        if old.is_some() { 0 } else { -1 }
    }

    unsafe fn mmio_phys_to_virt(pa: u64, _size: usize) -> NonNull<u8> {
        // Unused for MMIO transports; bootstrap maps registers, not DMA RAM.
        NonNull::new(vm::phys_to_virt(pa as usize) as *mut u8).unwrap()
    }

    unsafe fn share(buffer: NonNull<[u8]>, _direction: BufferDirection) -> u64 {
        let va = buffer.as_ptr().cast::<u8>().addr();
        PAGES
            .lock()
            .iter()
            .flatten()
            .find_map(|owner| {
                // SAFETY: compare raw aliases only. Never share caller memory.
                let base = unsafe { owner.coherent_ptr().ok()? }.as_ptr().addr();
                let offset = va.checked_sub(base)?;
                (offset.checked_add(buffer.len())? <= owner.len())
                    .then(|| owner.device_address().0 + offset as u64)
            })
            .expect("virtio: buffer outside owned DMA pages")
    }

    unsafe fn unshare(_pa: u64, _buffer: NonNull<[u8]>, _direction: BufferDirection) {
        // Queue acquire/release fences suffice for QEMU's coherent DMA RAM.
    }
}
