use super::*;
use crate::test_arch_stubs::{allocations, vm};
use core::sync::atomic::{AtomicU8, Ordering};

const PAGE_COST: usize = PAGE_SIZE + size_of::<Page>();

#[test]
fn sparse_io_preserves_holes_and_clears_the_retained_tail() {
    let budget = Arc::new(Budget::new(2 * PAGE_COST));
    let store = PageStore::new(budget.clone());
    let boundary = 1usize << 40;
    let mut out = [0xff; 8];
    let (_, counts) = allocations(|| {
        store.resize(boundary + 2).unwrap();
        assert_eq!(store.read(boundary - 4, &mut out), Ok(6));
    });
    assert_eq!(counts, (0, 0, 0));
    assert_eq!(out, [0, 0, 0, 0, 0, 0, 0xff, 0xff]);
    assert_eq!(budget.used(), 0);

    // Fill the earlier hole across a previously populated page boundary.
    store.write(boundary + 1, b"d").unwrap();
    store.write(boundary - 2, b"abc").unwrap();
    assert_eq!(budget.used(), 2 * PAGE_COST);
    let (_, counts) = allocations(|| {
        store.write(boundary - 1, b"BC").unwrap();
        assert_eq!(store.read(boundary - 3, &mut out), Ok(5));
    });
    assert_eq!(counts, (0, 0, 0));
    assert_eq!(&out[..5], b"\0aBCd");
    assert_eq!(store.write(usize::MAX, b"x"), Err(StoreError::InvalidRange));

    store.resize(boundary - 1).unwrap();
    assert_eq!(vm::allocated(), 1);
    store.resize(boundary + 2).unwrap();
    assert_eq!(store.read(boundary - 3, &mut out), Ok(5));
    assert_eq!(&out[..5], b"\0a\0\0\0");
    assert_eq!(store.read(boundary + 2, &mut out), Ok(0));
    store.resize(0).unwrap();
    assert_eq!(budget.used(), 0);
}

#[test]
fn overlapping_pins_share_data_and_outlive_the_creator() {
    let budget = Arc::new(Budget::new(2 * PAGE_COST));
    let store = Arc::new(PageStore::new(budget.clone()));
    let last = 2 * PAGE_SIZE;
    store.resize(last + 3).unwrap();
    let mut left = store.pin(PAGE_SIZE, PAGE_SIZE + 3).unwrap();
    let right = store.pin(last, 3).unwrap();
    let pa = right.frame(0).unwrap();
    assert_eq!(left.frame(1), Some(pa));
    assert_eq!(vm::allocated(), 2);
    assert_eq!(budget.used(), 2 * PAGE_COST);
    assert_eq!(store.len(), last + 3);

    // SAFETY: host direct map is the identity. Both pins retain this frame
    // and no other thread accesses it. Model a mapped write past logical EOF.
    unsafe {
        AtomicU8::from_ptr(pa as *mut u8).store(7, Ordering::Relaxed);
        AtomicU8::from_ptr((pa + 3) as *mut u8).store(8, Ordering::Relaxed);
    }
    store.write(last + 2, &[9]).unwrap();
    assert_eq!(vm::bytes(pa)[2], 9);
    assert_eq!(store.resize(last + 2), Err(StoreError::Busy));
    assert_eq!(store.len(), last + 3);
    store.resize(last + 4).unwrap();
    let mut out = [0xff; 4];
    assert_eq!(store.read(last, &mut out), Ok(4));
    assert_eq!(out, [7, 0, 9, 0]);

    let suffix = left.split_off(1).unwrap();
    assert_eq!(suffix.frame(0), Some(pa));
    assert_eq!(left.frame(1), None);
    drop(suffix);
    assert_eq!(store.resize(last), Err(StoreError::Busy));
    drop(right);
    store.resize(last).unwrap();
    assert_eq!(vm::allocated(), 1);
    store.write(PAGE_SIZE, b"x").unwrap();
    drop(store);
    assert_eq!(vm::bytes(left.frame(0).unwrap())[0], b'x');
    drop(left);
    assert_eq!(vm::allocated(), 0);
    assert_eq!(budget.used(), 0);
}

#[test]
fn failed_preparation_preserves_other_owners_and_can_be_retried() {
    let budget = Arc::new(Budget::new(5 * PAGE_COST));
    let store = Arc::new(PageStore::new(budget.clone()));
    let other = PageStore::new(budget.clone());
    store.write(0, b"old").unwrap();
    other.write(0, b"x").unwrap();
    let charge = budget.used();
    let data = [1; PAGE_SIZE * 3 + 1];
    // The host pool holds four frames. Two new allocations succeed before
    // the final page fails. No part of the overwrite may be committed.
    assert_eq!(store.write(0, &data), Err(StoreError::NoMemory));
    assert_eq!(store.len(), 3);
    let mut out = [0; 3];
    assert_eq!(store.read(0, &mut out), Ok(3));
    assert_eq!(&out, b"old");
    assert_eq!(vm::allocated(), 2);
    assert_eq!(budget.used(), charge);

    store.resize(5 * PAGE_SIZE).unwrap();
    assert!(matches!(
        store.pin(0, 5 * PAGE_SIZE),
        Err(StoreError::Quota)
    ));
    assert!(matches!(
        store.pin(0, 4 * PAGE_SIZE),
        Err(StoreError::NoMemory)
    ));
    assert_eq!(budget.used(), charge);
    assert_eq!(vm::allocated(), 2);
    store.resize(0).unwrap();
    assert_eq!(budget.used(), PAGE_COST);
    drop(other);
    assert_eq!(store.write(0, &data), Ok(data.len()));
    let pin = store.pin(0, data.len()).unwrap();
    assert_eq!(vm::bytes(pin.frame(3).unwrap())[0], 1);
    drop(pin);
    drop(store);
    assert_eq!(vm::allocated(), 0);
    assert_eq!(budget.used(), 0);
}

#[test]
fn concurrent_appends_commit_disjoint_records_at_the_reported_offsets() {
    let store = PageStore::new(Arc::new(Budget::new(PAGE_COST)));
    // Keep host frame allocation and reclamation on the test thread.
    store.append(b":").unwrap();
    std::thread::scope(|scope| {
        for byte in b"abcd" {
            let store = &store;
            scope.spawn(move || {
                let record = [*byte; 8];
                for _ in 0..64 {
                    let end = store.append(&record).unwrap();
                    let mut out = [0; 8];
                    assert_eq!(store.read(end - out.len(), &mut out), Ok(out.len()));
                    assert_eq!(out, record);
                }
            });
        }
    });
    assert_eq!(store.len(), 1 + 4 * 64 * 8);
}
