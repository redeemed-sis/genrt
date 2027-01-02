use super::*;
use crate::{
    fs::vfs::{Location, MutationKind, Namespace, creation_mode},
    test_arch_stubs::vm,
};

fn create(ns: &Namespace, name: &[u8]) -> Result<Location, Errno> {
    ns.resolve(
        ns.root(),
        name,
        OpenFlags {
            write: true,
            exclusive: true,
            create_mode: Some(creation_mode(0o666, 0o027)),
            ..OpenFlags::default()
        },
    )
}

fn rw() -> OpenFlags {
    OpenFlags {
        read: true,
        write: true,
        ..OpenFlags::default()
    }
}

#[test]
fn names_and_open_files_retain_their_own_objects() {
    let fs = Arc::new(TmpFs::new(false, None).unwrap());
    let ns = Namespace::new(fs.clone()).unwrap();
    let empty = fs.budget.used();
    let boundary = 1 << 30;
    let original = create(&ns, b"a").unwrap();
    let id = original.node();
    assert_eq!(original.stat().unwrap().attrs.permissions, 0o640);
    original
        .open(rw())
        .unwrap()
        .write(boundary, false, b"abc")
        .unwrap();
    drop(original);

    let reopened = ns.resolve(ns.root(), b"a", rw()).unwrap();
    assert_eq!(reopened.node(), id);
    assert_eq!(reopened.stat().unwrap().blocks, (PAGE_SIZE / 512) as u64);
    let mut old = reopened.open(rw()).unwrap();
    let mut second = reopened.open(rw()).unwrap();
    // The host frame pool cannot back this entire overwrite. No partial
    // data, file growth or extra charge should be visible after rollback.
    let before = fs.budget.used();
    assert_eq!(
        second.write(boundary, false, &[0; 5 * PAGE_SIZE]),
        Err(errno::ENOMEM)
    );
    assert_eq!(fs.budget.used(), before);
    assert_eq!(second.write(0, true, b"d").unwrap().next, boundary + 4);
    let mut data = [1; 5];
    assert_eq!(old.read(boundary - 1, &mut data).unwrap().count, 5);
    assert_eq!(&data, b"\0abcd");
    old.truncate(boundary + 1).unwrap();
    second.truncate(boundary + 4).unwrap();
    ns.mutate(ns.root(), b"a", MutationKind::Unlink).unwrap();
    assert_eq!(reopened.stat().unwrap().attrs.links, 0);
    drop(reopened);
    drop(second);

    let target = create(&ns, b"a").unwrap();
    assert_ne!(target.node(), id);
    target
        .open(rw())
        .unwrap()
        .write(0, false, b"target")
        .unwrap();
    let source = create(&ns, b"b").unwrap();
    ns.rename(ns.root(), b"b", ns.root(), b"a").unwrap();
    assert_eq!(
        ns.resolve(ns.root(), b"a", rw()).unwrap().node(),
        source.node()
    );
    assert_eq!(target.stat().unwrap().attrs.links, 0);
    assert_eq!(target.stat().unwrap().size, 6);
    assert_eq!(old.read(boundary - 1, &mut data).unwrap().count, 5);
    assert_eq!(&data, b"\0a\0\0\0");
    assert_eq!(vm::allocated(), 2);
    drop(old);
    assert_eq!(vm::allocated(), 1);
    drop(target);
    drop(source);
    ns.mutate(ns.root(), b"a", MutationKind::Unlink).unwrap();
    assert_eq!(vm::allocated(), 0);
    assert_eq!(fs.budget.used(), empty);
}

#[test]
fn data_and_metadata_share_a_recoverable_mount_quota() {
    let fs = Arc::new(TmpFs::new(false, Some(2 * PAGE_SIZE)).unwrap());
    let ns = Namespace::new(fs.clone()).unwrap();
    let empty = fs.budget.used();
    let mut old = create(&ns, b"x").unwrap().open(rw()).unwrap();
    old.write(0, false, b"kept").unwrap();
    ns.mutate(ns.root(), b"x", MutationKind::Unlink).unwrap();
    let mut file = create(&ns, b"x").unwrap().open(rw()).unwrap();
    let used = fs.budget.used();
    assert_eq!(file.write(0, false, b"retry"), Err(errno::ENOSPC));
    assert_eq!(fs.budget.used(), used);
    drop(old);
    file.write(0, false, b"retry").unwrap();
    assert_eq!(
        file.write(0, false, &[0; PAGE_SIZE + 1]),
        Err(errno::ENOSPC)
    );
    let mut out = [0; 8];
    assert_eq!(file.read(0, &mut out).unwrap().count, 5);
    assert_eq!(&out[..5], b"retry");
    drop(file);
    ns.mutate(ns.root(), b"x", MutationKind::Unlink).unwrap();
    assert_eq!(fs.budget.used(), empty);

    let small = Arc::new(TmpFs::new(false, Some(empty)).unwrap());
    let ns = Namespace::new(small.clone()).unwrap();
    assert!(matches!(create(&ns, b"x"), Err(errno::ENOSPC)));
    assert!(matches!(
        ns.resolve(ns.root(), b"x", rw()),
        Err(errno::ENOENT)
    ));
    assert_eq!(small.budget.used(), empty);

    // A generous mount quota cannot turn all available heap into metadata.
    let budget = Arc::new(Budget::new(usize::MAX));
    assert!(matches!(charge(&budget, usize::MAX), Err(errno::ENOMEM)));
    assert_eq!(budget.used(), 0);
}
