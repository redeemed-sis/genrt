//! Host-only physical frames and user mappings. The test direct map is the
//! identity, so the normal zero/copy code operates on the backing bytes.

use crate::memory::PAGE_SIZE;
use alloc::{collections::BTreeMap, vec, vec::Vec};
use core::cell::RefCell;

const CAPACITY: usize = 4;
const ALREADY_MAPPED: u64 = 5;
const MISSING_MAPPING: u64 = 6;

#[repr(align(4096))]
struct Frame([u8; PAGE_SIZE]);

std::thread_local! {
    static FRAMES: RefCell<BTreeMap<usize, Vec<Frame>>> = const { RefCell::new(BTreeMap::new()) };
    static LEAVES: RefCell<BTreeMap<(usize, usize), usize>> = const { RefCell::new(BTreeMap::new()) };
}

/// Allocate a dirty frame from the test thread's finite pool.
/// # Returns
/// Stable backing address or none when the pool is exhausted. Host heap only.
pub(crate) fn alloc_frame() -> Option<usize> {
    FRAMES.with_borrow_mut(|frames| {
        if frames.len() == CAPACITY {
            return None;
        }
        // A nonzero fill makes missing zero-initialization observable.
        let mut frame = vec![Frame([0xa5; PAGE_SIZE])];
        let pa = frame[0].0.as_mut_ptr() as usize;
        frames.insert(pa, frame);
        Some(pa)
    })
}

/// Reclaim an unmapped test frame on its allocating thread.
/// # Arguments
/// * `pa` - Address returned by this pool.
/// # Returns
/// Nothing. Releases host storage without waiting.
/// # Panics
/// Panics on unknown or still-mapped frames.
pub(crate) fn free_frame(pa: usize) {
    LEAVES.with_borrow(|entries| assert!(!entries.values().any(|&mapped| mapped == pa)));
    FRAMES.with_borrow_mut(|frames| assert!(frames.remove(&pa).is_some()));
}

/// Count live frames on this test thread.
/// # Returns
/// Current allocation count without allocating or blocking.
pub(crate) fn allocated() -> usize {
    FRAMES.with_borrow(BTreeMap::len)
}

/// Snapshot an allocated frame without borrowing across a VM operation.
/// # Arguments
/// * `pa` - Base address of a live test frame.
/// # Returns
/// The current contents without allocating or blocking.
/// # Panics
/// Panics if the frame has already been freed or was never allocated.
pub(crate) fn bytes(pa: usize) -> [u8; PAGE_SIZE] {
    FRAMES.with_borrow(|frames| frames[&pa][0].0)
}

#[unsafe(no_mangle)]
extern "C" fn arch_reserve_user_page(root: usize, va: usize) -> u64 {
    LEAVES.with_borrow_mut(|entries| match entries.entry((root, va)) {
        alloc::collections::btree_map::Entry::Vacant(slot) => {
            slot.insert(0);
            0
        }
        _ => ALREADY_MAPPED,
    })
}

#[unsafe(no_mangle)]
extern "C" fn arch_map_user_page(root: usize, va: usize, pa: usize, _flags: u64) -> u64 {
    LEAVES.with_borrow_mut(|entries| {
        if entries.get(&(root, va)).is_some_and(|&pa| pa != 0) {
            return ALREADY_MAPPED;
        }
        entries.insert((root, va), pa);
        0
    })
}

#[unsafe(no_mangle)]
extern "C" fn arch_sync_user_mappings(_root: usize) {
    // Host translations read LEAVES directly; there is no cached translation.
}

#[unsafe(no_mangle)]
extern "C" fn arch_retire_user_page(root: usize, va: usize) {
    LEAVES.with_borrow(|entries| assert!(entries.contains_key(&(root, va))));
}

#[unsafe(no_mangle)]
extern "C" fn arch_reclaim_user_page(root: usize, va: usize) -> usize {
    LEAVES.with_borrow_mut(|entries| entries.remove(&(root, va)).expect("unmapped page"))
}

#[unsafe(no_mangle)]
extern "C" fn arch_translate_user_va(root: usize, va: usize, out: *mut usize) -> u64 {
    let offset = va % PAGE_SIZE;
    LEAVES.with_borrow(|entries| {
        let Some(pa) = entries.get(&(root, va - offset)) else {
            return MISSING_MAPPING;
        };
        // SAFETY: the VM passes the address of a live usize for this call.
        unsafe { out.write(*pa + offset) };
        0
    })
}

#[unsafe(no_mangle)]
extern "C" fn arch_phys_to_virt(pa: usize) -> usize {
    pa
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_load_shared_u32(alias: usize) -> u32 {
    // SAFETY: host VM fixtures use exclusive, aligned frame storage.
    unsafe { (alias as *const u32).read() }
}
#[unsafe(no_mangle)]
extern "C" fn arch_query_user_mapping(
    _root_pa: usize,
    _va: usize,
    _out_info: *mut crate::memory::vm::UserMappingInfo,
) -> u64 {
    panic!("host test queried a hardware user mapping")
}
#[unsafe(no_mangle)]
extern "C" fn arch_current_user_page_readable(_va: usize) -> u64 {
    panic!("host test queried a live EL0 translation")
}
