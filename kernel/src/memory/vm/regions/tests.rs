use super::*;
use crate::{
    cpu::CpuId,
    memory::{
        copy_bytes_to_phys,
        vm::{AddressSpaceId, translate_user_va},
    },
    test_arch_stubs::vm as host,
};

const BASE: usize = 6 * PAGE_SIZE;
const STACK_BASE: usize = BASE + 8 * PAGE_SIZE;

fn stage(root_pa: usize) -> StagedUserAddressSpace {
    StagedUserAddressSpace {
        root_pa,
        regions: None,
    }
}

fn image() -> OwnedUserAddressSpace {
    let mut image = stage(PAGE_SIZE);
    image
        .init_regions(
            [(BASE - PAGE_SIZE, 37), (PAGE_SIZE, 2 * PAGE_SIZE)].into_iter(),
            STACK_BASE,
        )
        .unwrap();
    image.assign_owner(CpuId::from_index(1).unwrap())
}

#[test]
fn break_starts_after_the_highest_segment_and_stops_before_the_guard() {
    let mut owner = image();
    let mut brk = owner.take_regions_for(Some(owner.id())).unwrap();
    assert_eq!(brk.set(0), Ok(BASE));
    for bad in [BASE - 1, STACK_BASE, usize::MAX] {
        assert_eq!(brk.set(bad), Err(VmError::InvalidRange));
    }
    assert_eq!(brk.set(0), Ok(BASE));
    assert_eq!(host::allocated(), 0);

    let mut staged = stage(2 * PAGE_SIZE);
    let stack = BASE + 2 * PAGE_SIZE;
    for segment in [(usize::MAX, 1), (usize::MAX - 2, 1), (BASE, PAGE_SIZE * 2)] {
        assert_eq!(
            staged.init_regions([segment].into_iter(), stack),
            Err(VmError::InvalidRange)
        );
    }
    staged
        .init_regions([(PAGE_SIZE, BASE - PAGE_SIZE)].into_iter(), stack)
        .unwrap();
    let mut limited = staged.assign_owner(CpuId::from_index(0).unwrap());
    let mut brk = limited.take_regions_for(Some(limited.id())).unwrap();
    let guard = stack - PAGE_SIZE;
    assert_eq!(brk.set(guard), Ok(guard));
    assert_eq!(brk.set(guard + 1), Err(VmError::InvalidRange));
    assert_eq!(translate_user_va(limited.id(), guard), None);
    brk.release();
}

#[test]
fn failed_growth_preserves_old_bytes_and_unrelated_mappings() {
    let mut owner = image();
    let id = owner.id();
    let mut brk = owner.take_regions_for(Some(id)).unwrap();
    brk.set(BASE + 1).unwrap();
    let first = translate_user_va(id, BASE).unwrap();
    assert_eq!(host::bytes(first), [0; PAGE_SIZE]);
    // The last page remains writable beyond the byte break.
    copy_bytes_to_phys(first, &[42, 99]);

    assert_eq!(brk.set(STACK_BASE - PAGE_SIZE), Err(VmError::OutOfFrames));
    assert_eq!(brk.set(0), Ok(BASE + 1));
    assert_eq!(host::allocated(), 1);
    assert_eq!(translate_user_va(id, BASE + PAGE_SIZE), None);
    assert_eq!(&host::bytes(first)[..2], &[42, 99]);

    let occupied = BASE + 2 * PAGE_SIZE;
    let mut other = DataPages::new(id.root_pa());
    other
        .install_private(occupied..occupied + PAGE_SIZE, None, UserMapFlags::WRITE)
        .unwrap();
    let existing = translate_user_va(id, occupied).unwrap();
    assert_eq!(brk.set(occupied + 1), Err(VmError::AlreadyMapped));
    assert_eq!(brk.set(0), Ok(BASE + 1));
    assert_eq!(translate_user_va(id, occupied), Some(existing));
    assert_eq!(translate_user_va(id, BASE + PAGE_SIZE), None);
    assert_eq!(host::allocated(), 2);
    assert_eq!(&host::bytes(first)[..2], &[42, 99]);
    other.remove(occupied..occupied + PAGE_SIZE, true);

    brk.set(occupied + 1).unwrap();
    assert_eq!(&host::bytes(first)[..2], &[42, 0]);
    brk.set(BASE + 1).unwrap();
    assert_eq!(translate_user_va(id, BASE + PAGE_SIZE), None);
    assert_eq!(host::allocated(), 1);
    brk.release();
    assert_eq!(host::allocated(), 0);
}

#[test]
fn fork_copies_bytes_but_not_ownership() {
    let mut parent = image();
    let id = parent.id();
    let cpu = CpuId::from_index(0).unwrap();
    assert!(parent.take_regions_for(None).is_none());
    let wrong_cpu = AddressSpaceId {
        owner_cpu: cpu,
        ..id
    };
    assert!(parent.take_regions_for(Some(wrong_cpu)).is_none());
    let mut brk = parent.take_regions_for(Some(id)).unwrap();
    assert!(parent.take_regions_for(Some(id)).is_none());
    brk.set(BASE + 1).unwrap();
    let original = translate_user_va(id, BASE).unwrap();
    copy_bytes_to_phys(original, &[42]);

    let mut staged = stage(2 * PAGE_SIZE);
    staged.clone_regions(&brk).unwrap();
    parent.restore_regions(brk);
    let mut child = staged.assign_owner(cpu);
    let wrong_root = AddressSpaceId {
        owner_cpu: id.owner_cpu(),
        ..child.id()
    };
    assert!(parent.take_regions_for(Some(wrong_root)).is_none());
    let mut private = child.take_regions_for(Some(child.id())).unwrap();
    assert_eq!(private.set(0), Ok(BASE + 1));
    let copied = translate_user_va(child.id(), BASE).unwrap();
    assert_eq!(host::bytes(copied)[0], 42);
    copy_bytes_to_phys(copied, &[7]);
    private.set(BASE + PAGE_SIZE + 1).unwrap();
    assert_eq!(host::bytes(original)[0], 42);
    private.release();

    let mut brk = parent.take_regions_for(Some(id)).unwrap();
    assert_eq!(brk.set(0), Ok(BASE + 1));
    assert_eq!(translate_user_va(id, BASE), Some(original));
    brk.release();
    assert_eq!(host::allocated(), 0);
}

#[test]
fn shared_hole_reuse_preserves_offsets_and_releases_only_detached_frames() {
    let mut owner = image();
    let mut regions = owner.take_regions_for(Some(owner.id())).unwrap();
    let args = [0, 3 * PAGE_SIZE, 3, 0x21, usize::MAX, 0];
    let start = regions.map(args, |_, _| unreachable!()).unwrap();
    let hole = start + PAGE_SIZE;
    assert_eq!(regions.set(start + 1), Err(VmError::InvalidRange));
    let word = regions.shared_word(start).unwrap();
    let key = word.key();
    let store = word.store.clone();
    regions.unmap(hole, 1).unwrap();
    assert!(regions.shared_word(hole).is_err());
    let right = regions.shared_word(hole + PAGE_SIZE + 8).unwrap();
    assert_eq!(right.key(), (key.0, 2 * PAGE_SIZE + 8));
    assert_eq!(right.load(), 0);
    let args = [0, PAGE_SIZE, 1, 0x22, usize::MAX, 0];
    assert_eq!(regions.map(args, |_, _| unreachable!()), Ok(hole));
    assert_eq!(host::allocated(), 3);
    regions.unmap(start, 3 * PAGE_SIZE).unwrap();
    store.resize(0).unwrap();
    assert_eq!(host::allocated(), 0);
    regions.release();
}

#[test]
fn failed_fork_releases_child_pins_and_preserves_the_parent() {
    let mut parent = image();
    let id = parent.id();
    let mut regions = parent.take_regions_for(Some(id)).unwrap();
    // In address order, duplicate the shared pin before copying two private
    // pages. Only one free frame remains in the host pool during fork.
    let shared = [BASE, PAGE_SIZE, 3, 0x21, usize::MAX, 0];
    let private = [0, 2 * PAGE_SIZE, 3, 0x22, usize::MAX, 0];
    let start = regions.map(shared, |_, _| unreachable!()).unwrap();
    regions.map(private, |_, _| unreachable!()).unwrap();
    let data = translate_user_va(id, start).unwrap();
    copy_bytes_to_phys(data, &[37]);

    let mut child = stage(2 * PAGE_SIZE);
    assert_eq!(child.clone_regions(&regions), Err(VmError::OutOfFrames));
    assert_eq!(host::allocated(), 3);
    assert_eq!(translate_user_va(id, start), Some(data));
    assert_eq!(host::bytes(data)[0], 37);
    regions.release();
    assert_eq!(host::allocated(), 0);
}
