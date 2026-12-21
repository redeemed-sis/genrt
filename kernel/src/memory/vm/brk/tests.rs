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
        program_break: None,
    }
}

fn image() -> OwnedUserAddressSpace {
    let mut image = stage(PAGE_SIZE);
    image
        .init_brk(
            [(BASE - PAGE_SIZE, 37), (PAGE_SIZE, 2 * PAGE_SIZE)].into_iter(),
            STACK_BASE,
        )
        .unwrap();
    image.assign_owner(CpuId::from_index(1).unwrap())
}

#[test]
fn break_starts_after_the_highest_segment_and_stops_before_the_guard() {
    let mut owner = image();
    let mut brk = owner.take_brk_for(Some(owner.id())).unwrap();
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
            staged.init_brk([segment].into_iter(), stack),
            Err(VmError::InvalidRange)
        );
    }
    staged
        .init_brk([(PAGE_SIZE, BASE - PAGE_SIZE)].into_iter(), stack)
        .unwrap();
    let mut limited = staged.assign_owner(CpuId::from_index(0).unwrap());
    let mut brk = limited.take_brk_for(Some(limited.id())).unwrap();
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
    let mut brk = owner.take_brk_for(Some(id)).unwrap();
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
    other.install(occupied..occupied + PAGE_SIZE, None).unwrap();
    let existing = translate_user_va(id, occupied).unwrap();
    assert_eq!(brk.set(occupied + 1), Err(VmError::AlreadyMapped));
    assert_eq!(brk.set(0), Ok(BASE + 1));
    assert_eq!(translate_user_va(id, occupied), Some(existing));
    assert_eq!(translate_user_va(id, BASE + PAGE_SIZE), None);
    assert_eq!(host::allocated(), 2);
    assert_eq!(&host::bytes(first)[..2], &[42, 99]);
    other.remove(occupied..occupied + PAGE_SIZE);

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
    assert!(parent.take_brk_for(None).is_none());
    let wrong_cpu = AddressSpaceId {
        owner_cpu: cpu,
        ..id
    };
    assert!(parent.take_brk_for(Some(wrong_cpu)).is_none());
    let mut brk = parent.take_brk_for(Some(id)).unwrap();
    assert!(parent.take_brk_for(Some(id)).is_none());
    brk.set(BASE + 1).unwrap();
    let original = translate_user_va(id, BASE).unwrap();
    copy_bytes_to_phys(original, &[42]);

    let mut staged = stage(2 * PAGE_SIZE);
    staged.clone_brk(&brk).unwrap();
    parent.restore_brk(brk);
    let mut child = staged.assign_owner(cpu);
    let wrong_root = AddressSpaceId {
        owner_cpu: id.owner_cpu(),
        ..child.id()
    };
    assert!(parent.take_brk_for(Some(wrong_root)).is_none());
    let mut private = child.take_brk_for(Some(child.id())).unwrap();
    assert_eq!(private.set(0), Ok(BASE + 1));
    let copied = translate_user_va(child.id(), BASE).unwrap();
    assert_eq!(host::bytes(copied)[0], 42);
    copy_bytes_to_phys(copied, &[7]);
    private.set(BASE + PAGE_SIZE + 1).unwrap();
    assert_eq!(host::bytes(original)[0], 42);
    private.release();

    let mut brk = parent.take_brk_for(Some(id)).unwrap();
    assert_eq!(brk.set(0), Ok(BASE + 1));
    assert_eq!(translate_user_va(id, BASE), Some(original));
    brk.release();
    assert_eq!(host::allocated(), 0);
}
