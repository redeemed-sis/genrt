//! Focused pure host contracts for namespace, backend, OFD and failure ownership.

mod devfs;
mod procfs;

#[test]
fn terminal_is_pinned_across_a_read_lease_and_descriptor_replacement() {
    let ns = console_namespace();
    let mut table = FdTable::stdio(&ns).unwrap();
    let input = table.get(0).unwrap();
    let output = table.get(1).unwrap();
    let _read = Transaction::new(&input, Transfer::Read, 1).unwrap();
    let directory = table
        .install(&mut Some(open(&ns, b"/dev", flags())))
        .unwrap();
    drop(table.dup2(directory, 0).unwrap());
    assert!(table.get(0).unwrap().location().terminal().is_none());
    let terminal = input.location().terminal().unwrap();
    assert!(core::ptr::eq(
        terminal,
        output.location().terminal().unwrap()
    ));
    assert_eq!(terminal.name(), c"/dev/console");
}

#[test]
fn shared_status_and_stream_observation_do_not_lease_staging() {
    use super::{
        io::{O_APPEND, O_NONBLOCK},
        poll::{IN, OUT},
    };
    let (ns, _, _) = fixture();
    let rw = OpenFlags {
        read: true,
        write: true,
        ..OpenFlags::default()
    };
    let control = open(&ns, b"/m/stream-control", rw);
    write(control.clone(), b"enable");
    let file = open(&ns, b"/m/stream", rw);
    let other = open(&ns, b"/m/stream", rw);
    let mut table = FdTable::new();
    table
        .install_with_flags(&mut Some(file.clone()), true)
        .unwrap();
    let dup = table.dup(0).unwrap();
    let child = table.for_fork();
    let alias = child.get(dup).unwrap();
    alias.flags.set(O_NONBLOCK | O_APPEND | 1).unwrap();
    assert_eq!(file.flags.get(), 2 | O_NONBLOCK | O_APPEND);
    assert_eq!(other.flags.get(), 2);
    assert!(table.cloexec(0, None).unwrap());
    assert!(!table.cloexec(dup, None).unwrap());

    let description = table.get(0).unwrap();
    let source = description.readiness.as_ref().unwrap();
    let mut tx = Transaction::new(&file, Transfer::Read, 1).unwrap();
    assert_eq!(source.events(), 0);
    assert!(matches!(
        Transaction::new(&alias, Transfer::Read, 1),
        Err(errno::EAGAIN)
    ));
    write(control, b"supply");
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        assert_eq!(source.events(), IN | OUT);
        assert_eq!(tx.execute().unwrap().count, 1);
        assert_eq!(tx.buffer(), b"a");
        assert_eq!(source.events(), IN | OUT);
        drop(tx);
    });
    assert_eq!(counts, (0, 0, 0));
}

use super::{
    backend::*,
    fd::FdTable,
    io::{IoTransaction as Transaction, Transfer},
    ramfs::{MountedRamfs, RamFile},
    testfs::TestFs,
    vfs::{Location, Namespace},
};
use crate::errno;
use alloc::{sync::Arc, vec, vec::Vec};

fn root(directories: Vec<Vec<u8>>) -> Arc<MountedRamfs> {
    Arc::new(
        MountedRamfs::new(
            vec![RamFile {
                attrs: crate::fs::backend::Attributes::synthetic(0o644),
                path: b"/hello".to_vec(),
                data: b"hello",
            }],
            directories
                .into_iter()
                .map(|p| (p, crate::fs::backend::Attributes::synthetic(0o755)))
                .collect(),
        )
        .unwrap(),
    )
}

pub(crate) fn open_raw() -> Result<Arc<super::fd::OpenDescription>, isize> {
    let ns = console_namespace();
    super::fd::open(
        &ns,
        ns.root(),
        b"/dev/uart0",
        OpenFlags {
            read: true,
            write: true,
            nonblock: true,
            ..OpenFlags::default()
        },
    )
}

pub(crate) fn events(fd: &super::fd::OpenDescription) -> i16 {
    fd.readiness.as_ref().unwrap().events()
}

pub(crate) fn console_namespace() -> Namespace {
    let (ns, registry) = devfs::mounted();
    crate::console::register(&registry).unwrap();
    ns
}

fn fixture() -> (Namespace, Arc<TestFs>, Arc<TestFs>) {
    let mut namespace = Namespace::new(root(vec![b"/m".to_vec(), b"/n".to_vec()])).unwrap();
    let a = Arc::new(TestFs::new("a"));
    let b = Arc::new(TestFs::new("b"));
    namespace.mount(b"/m", a.clone()).unwrap();
    namespace.mount(b"/n", b.clone()).unwrap();
    (namespace, a, b)
}

fn resolve(ns: &Namespace, cwd: Location, path: &[u8]) -> Result<Location, isize> {
    ns.resolve(cwd, path, OpenFlags::default())
}
fn flags() -> OpenFlags {
    OpenFlags {
        read: true,
        ..OpenFlags::default()
    }
}

fn open(ns: &Namespace, path: &[u8], flags: OpenFlags) -> Arc<super::fd::OpenDescription> {
    super::fd::open(ns, ns.root(), path, flags).unwrap()
}
fn read(fd: Arc<super::fd::OpenDescription>, count: usize, commit: bool) -> Vec<u8> {
    let mut tx = Transaction::new(&fd, Transfer::Read, count).unwrap();
    let Progress { count, .. } = tx.execute().unwrap();
    let result = tx.buffer()[..count].to_vec();
    if commit {
        tx.commit();
    }
    result
}

fn write(fd: Arc<super::fd::OpenDescription>, data: &[u8]) {
    let mut tx = Transaction::new(&fd, Transfer::Write, data.len()).unwrap();
    tx.buffer_mut().copy_from_slice(data);
    assert!(matches!(tx.execute(), Ok(Progress { count, .. }) if count == data.len()));
    tx.commit();
}

#[test]
fn traversal_mount_parent_relative_directory_and_conflicts() {
    let (mut ns, a, _) = fixture();
    let sub = resolve(&ns, ns.root(), b"/m/sub").unwrap();
    assert_eq!(
        ns.realpath(sub.clone(), b"..//../n/./dynamic").unwrap(),
        b"/n/dynamic"
    );
    assert_eq!(ns.realpath(sub, b"/../../m/../hello").unwrap(), b"/hello");
    assert_eq!(
        ns.realpath(ns.root(), b"/missing/../hello"),
        Err(errno::ENOENT)
    );
    assert_eq!(ns.realpath(ns.root(), b"/hello/../m"), Err(errno::ENOTDIR));
    assert_eq!(ns.realpath(ns.root(), b"/m/dynamic/"), Err(errno::ENOTDIR));
    assert_eq!(
        ns.mount(b"/m", Arc::new(TestFs::new("c"))),
        Err(errno::EBUSY)
    );
    assert_eq!(ns.mount(b"/m/sub", a), Err(errno::EINVAL));
    assert_eq!(
        ns.mount(b"relative", Arc::new(TestFs::new("c"))),
        Err(errno::EINVAL)
    );
    assert_eq!(
        ns.mount(b"/hello", Arc::new(TestFs::new("c"))),
        Err(errno::ENOTDIR)
    );
    assert_eq!(
        ns.mount(b"/missing", Arc::new(TestFs::new("c"))),
        Err(errno::ENOENT)
    );
    ns.mount(b"/m/sub", Arc::new(TestFs::new("nested")))
        .unwrap();
    let nested = resolve(&ns, ns.root(), b"/m/sub/sub/../..").unwrap();
    assert_eq!(nested.path().unwrap(), b"/m");
}

#[test]
fn stat_selects_the_pinned_inode_and_filesystem() {
    let (ns, _, _) = fixture();
    let writable = OpenFlags {
        write: true,
        create_mode: Some(0o644),
        ..flags()
    };
    write(open(&ns, b"/m/item", writable), b"one");
    write(open(&ns, b"/n/item", writable), b"two-two");
    write(open(&ns, b"/m/other", writable), b"different");

    let a = resolve(&ns, ns.root(), b"/m/item").unwrap();
    let b = resolve(&ns, ns.root(), b"/n/item").unwrap();
    let other = resolve(&ns, ns.root(), b"/m/other").unwrap();
    assert_eq!(a.node(), b.node()); // IDs are local to each backend instance.
    assert_ne!(a.node(), other.node());
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        for (location, size) in [(&a, 3), (&b, 7), (&other, 9), (&a, 3)] {
            let stat = location.stat().unwrap();
            assert_eq!(stat.node, location.node());
            assert_eq!(stat.size, size);
        }
    });
    assert_eq!(counts, (0, 0, 0));
}

#[test]
fn ancestor_mount_cannot_shadow_an_existing_mount() {
    let mut ns = Namespace::new(root(vec![b"/outer/inner".to_vec()])).unwrap();
    ns.mount(b"/outer/inner", Arc::new(TestFs::new("inner")))
        .unwrap();
    assert_eq!(
        ns.mount(b"/outer", Arc::new(TestFs::new("outer"))),
        Err(errno::EBUSY)
    );
}

#[test]
fn runtime_mount_keeps_old_locations_and_rejects_stale_publication() {
    let ns = Namespace::new(Arc::new(
        MountedRamfs::new(
            vec![RamFile {
                attrs: crate::fs::backend::Attributes::synthetic(0o644),
                path: b"/m/old".to_vec(),
                data: b"old",
            }],
            [b"/m/sub".to_vec(), b"/n".to_vec()]
                .map(|p| (p, crate::fs::backend::Attributes::synthetic(0o755)))
                .into(),
        )
        .unwrap(),
    ))
    .unwrap();
    let cwd = resolve(&ns, ns.root(), b"/m").unwrap();
    let old_file = open(&ns, b"/m/old", flags());
    let old_dir = open(
        &ns,
        b"/m",
        OpenFlags {
            directory: true,
            ..flags()
        },
    );
    let stale_child = resolve(&ns, ns.root(), b"/m/sub").unwrap();
    assert!(
        ns.attach(cwd.clone(), Arc::new(TestFs::new("new")))
            .unwrap()
    );
    assert!(!ns.attach(stale_child, root(Vec::new())).unwrap());
    assert_eq!(read(old_file, 16, true), b"old");
    assert!(resolve(&ns, cwd.clone(), b"old").is_ok());
    // The pinned cwd still works, but its old spelling names the overmount.
    assert_eq!(ns.realpath(cwd.clone(), b"."), Err(errno::ENOENT));
    assert_eq!(ns.realpath(cwd.clone(), b"old"), Err(errno::ENOENT));
    assert_eq!(ns.realpath(cwd, b"../m/dynamic").unwrap(), b"/m/dynamic");
    assert!(matches!(
        resolve(&ns, ns.root(), b"/m/old"),
        Err(errno::ENOENT)
    ));
    assert!(resolve(&ns, ns.root(), b"/m/dynamic").is_ok());
    let mut directory = Transaction::new(&old_dir, Transfer::Readdir, 512).unwrap();
    assert!(matches!(
        directory.execute(),
        Ok(Progress { count: 48, next: 2 })
    ));
    assert_eq!(&directory.buffer()[19..23], b"old\0");
    assert_eq!(&directory.buffer()[43..47], b"sub\0");
    let count = ns.mount_count();
    let current = resolve(&ns, ns.root(), b"/m").unwrap();
    assert_eq!(ns.attach(current, root(Vec::new())), Err(errno::EBUSY));
    assert_eq!(ns.mount_count(), count);
}

#[test]
fn concurrent_mounts_publish_once_and_preserve_bounded_capacity() {
    use std::sync::Barrier;
    let directories = (0..17)
        .map(|index| alloc::format!("/d{index}").into_bytes())
        .chain([b"/dev".to_vec(), b"/proc".to_vec()])
        .collect();
    let mut ns = Namespace::new(root(directories)).unwrap();
    ns.mount(
        b"/dev",
        Arc::new(super::devfs::DevFs(
            Arc::new(crate::device::Registry::new()),
        )),
    )
    .unwrap();
    super::procfs::mount(&mut ns).unwrap();
    let barrier = Barrier::new(2);
    let successes = std::thread::scope(|scope| {
        let attempt = || {
            let target = resolve(&ns, ns.root(), b"/d0").unwrap();
            barrier.wait();
            ns.attach(target, root(Vec::new())).unwrap()
        };
        let first = scope.spawn(attempt);
        let second = scope.spawn(attempt);
        usize::from(first.join().unwrap()) + usize::from(second.join().unwrap())
    });
    assert_eq!(successes, 1);
    std::thread::scope(|scope| {
        for index in 1..16 {
            let ns = &ns;
            scope.spawn(move || {
                let path = alloc::format!("/d{index}");
                let backend = root(Vec::new());
                let target = resolve(ns, ns.root(), path.as_bytes()).unwrap();
                assert!(ns.attach(target, backend).unwrap());
                let file = alloc::format!("{path}/hello");
                assert_eq!(read(open(ns, file.as_bytes(), flags()), 8, true), b"hello");
            });
        }
    });
    assert_eq!(ns.mount_count(), 18);
    let target = resolve(&ns, ns.root(), b"/d16").unwrap();
    assert_eq!(ns.attach(target, root(Vec::new())), Err(errno::ENOMEM));
    assert!(matches!(
        resolve(&ns, ns.root(), b"/d16/hello"),
        Err(errno::ENOENT)
    ));
}

#[test]
fn traversal_retains_one_topology_snapshot_across_concurrent_mount() {
    use core::sync::atomic::{AtomicBool, Ordering};
    struct Paused {
        pause: AtomicBool,
        barrier: std::sync::Barrier,
    }
    use super::inode::{Dentry, Inode};
    impl Backend for Paused {
        type InodeData = ();
        type Open = Arc<Inode<Self>>;
        const MAX_COMPONENT_BYTES: usize = 14;
        const MAX_PATH_BYTES: usize = 1024;
        fn root(&self) -> (Node, ()) {
            (
                Node {
                    id: 1,
                    kind: Kind::Directory,
                },
                (),
            )
        }
        fn lookup(&self, parent: &Inode<Self>, name: &[u8]) -> Result<Child<()>, isize> {
            if self.pause.swap(false, Ordering::AcqRel) {
                self.barrier.wait();
                self.barrier.wait();
            }
            let id = match (parent.node.id, name) {
                (1, b"gate") => 2,
                (2, b"m") => 3,
                (3, b"old") => 4,
                _ => return Err(errno::ENOENT),
            };
            Ok(Child {
                node: Node {
                    id,
                    kind: if id == 4 { Kind::File } else { Kind::Directory },
                },
                name: name.to_vec(),
                data: (),
            })
        }
        fn stat(&self, _: &Inode<Self>) -> Result<Stat, isize> {
            unreachable!()
        }
        fn open(&self, _: Arc<Inode<Self>>, _: &Dentry, _: OpenFlags) -> Result<Self::Open, isize> {
            unreachable!()
        }
    }
    impl FileOps for Arc<Inode<Paused>> {}
    let backend = Arc::new(Paused {
        pause: AtomicBool::new(false),
        barrier: std::sync::Barrier::new(2),
    });
    let ns = Namespace::new(backend.clone()).unwrap();
    // Resolve before pausing a peer that holds this filesystem's publication lease.
    let target = resolve(&ns, ns.root(), b"/gate/m").unwrap();
    backend.pause.store(true, Ordering::Release);

    std::thread::scope(|scope| {
        let lookup = scope.spawn(|| resolve(&ns, ns.root(), b"/gate/m/old"));
        backend.barrier.wait();
        assert!(ns.attach(target, root(Vec::new())).unwrap());
        backend.barrier.wait();
        assert!(lookup.join().unwrap().is_ok());
    });
    assert!(matches!(
        resolve(&ns, ns.root(), b"/gate/m/old"),
        Err(errno::ENOENT)
    ));

    // Conversely, an old walk has no right to enter a replacement at the
    // same binding. Resolve both sides before pausing filesystem lookup.
    let ns = Namespace::new(backend.clone()).unwrap();
    let lower = resolve(&ns, ns.root(), b"/gate/m").unwrap();
    ns.mount_device(b"/gate/m", root(Vec::new()), b"test".to_vec(), b"testfs")
        .unwrap();
    let upper = resolve(&ns, ns.root(), b"/gate/m").unwrap();
    assert_eq!(lower.path_limits(), (14, 1024));
    assert_eq!(
        upper.path_limits(),
        (super::backend::NAME_MAX, crate::config::GENRT_PATH_MAX)
    );
    backend.pause.store(true, Ordering::Release);
    std::thread::scope(|scope| {
        let lookup = scope.spawn(|| resolve(&ns, ns.root(), b"/gate/m"));
        backend.barrier.wait();
        let removed = ns.unmount(upper, None);
        let replaced = ns.attach(lower, root(Vec::new()));
        backend.barrier.wait();
        assert_eq!(removed, Ok(()));
        assert_eq!(replaced, Ok(true));
        assert!(matches!(lookup.join().unwrap(), Err(errno::EBUSY)));
    });
}

#[test]
fn readonly_errors_and_ordinary_reads_preserve_archive_bytes() {
    let (ns, _, _) = fixture();
    let op = super::fd::open(
        &ns,
        ns.root(),
        b"/hello",
        OpenFlags {
            write: true,
            ..flags()
        },
    );
    assert!(matches!(op, Err(errno::EROFS)));
    let op = super::fd::open(
        &ns,
        ns.root(),
        b"/missing",
        OpenFlags {
            create_mode: Some(0o644),
            write: true,
            ..flags()
        },
    );
    assert!(matches!(op, Err(errno::EROFS)));
    let fd = open(&ns, b"/hello", flags());
    assert!(matches!(
        Transaction::new(&fd, Transfer::Write, 1),
        Err(errno::EBADF)
    ));

    assert_eq!(read(open(&ns, b"/hello", flags()), 8, true), b"hello");
    assert!(!read(open(&ns, b"/m/dynamic", flags()), 32, true).is_empty());
}

#[test]
fn fork_tables_share_exact_offsets_but_separate_opens_do_not() {
    let (ns, _, _) = fixture();
    let mut parent = FdTable::stdio(&console_namespace()).unwrap();
    assert_eq!(
        parent.install(&mut Some(open(&ns, b"/hello", flags()))),
        Ok(3)
    );
    let mut child = parent.clone();
    assert!(Arc::ptr_eq(&parent.get(3).unwrap(), &child.get(3).unwrap()));
    assert_eq!(read(parent.get(3).unwrap(), 2, true), b"he");
    assert_eq!(read(child.get(3).unwrap(), 2, true), b"ll");
    assert_eq!(read(open(&ns, b"/hello", flags()), 2, true), b"he");
    drop(parent.take(3).unwrap());
    assert_eq!(read(child.get(3).unwrap(), 2, true), b"o");
    drop(child.take(3).unwrap());
    assert_eq!(child.install(&mut Some(open(&ns, b"/m", flags()))), Ok(3));
    let copied = child.clone();
    let dir = child.get(3).unwrap();
    let mut tx = Transaction::new(&dir, Transfer::Readdir, 32).unwrap();
    assert!(matches!(tx.execute(), Ok(Progress { count: 32, next: 1 })));
    assert_eq!(&tx.buffer()[19..27], b"dynamic\0");
    tx.commit();
    drop(tx);
    let dir = copied.get(3).unwrap();
    let mut tx = Transaction::new(&dir, Transfer::Readdir, 64).unwrap();
    assert!(matches!(tx.execute(), Ok(Progress { count: 64, next: 3 })));
    assert_eq!(&tx.buffer()[19..26], b"errors\0");
    assert_eq!(&tx.buffer()[51..62], b"open-error\0");
}

#[test]
fn dup_and_child_stdout_replacement_share_vfs_offsets_without_changing_parent_console() {
    let (ns, backend, _) = fixture();
    let mut parent = FdTable::stdio(&console_namespace()).unwrap();
    let console = parent.get(1).unwrap();
    let file = parent
        .install(&mut Some(open(&ns, b"/m/dynamic", flags())))
        .unwrap();
    let duplicate = parent.dup(file).unwrap();
    assert_eq!(read(parent.get(file).unwrap(), 2, true), b"dy");
    assert_eq!(read(parent.get(duplicate).unwrap(), 2, true), b"na");
    let mut child = parent.clone();
    drop(child.dup2(file, 1).unwrap());
    assert!(Arc::ptr_eq(&console, &parent.get(1).unwrap()));
    assert!(Arc::ptr_eq(
        &child.get(1).unwrap(),
        &parent.get(file).unwrap()
    ));
    drop(child.take(file).unwrap());
    drop(parent.take(file).unwrap());
    drop(parent.take(duplicate).unwrap());
    assert_eq!(read(child.get(1).unwrap(), 3, true), b"mic");
    let before = backend.counts();
    drop(child.take(duplicate).unwrap());
    assert_eq!(backend.counts(), before);
    drop(child.take(1).unwrap());
    assert_eq!(backend.counts().1, before.1 + 1);
    drop(parent.take(0).unwrap());
    assert_eq!(
        parent.install(&mut Some(open(&ns, b"/hello", flags()))),
        Ok(0)
    );
    assert_eq!(read(parent.get(0).unwrap(), 5, true), b"hello");
}

#[test]
fn unsuccessful_copy_rolls_back_file_and_directory_positions() {
    let (ns, _, _) = fixture();
    let fd = open(&ns, b"/hello", flags());
    assert_eq!(read(fd.clone(), 2, false), b"he");
    assert_eq!(read(fd, 2, true), b"he");
    let fd = open(&ns, b"/m", flags());
    let mut tx = Transaction::new(&fd, Transfer::Readdir, 64).unwrap();
    assert!(matches!(tx.execute(), Ok(Progress { count: 64, next: 2 })));
    let first = tx.buffer().to_vec();
    drop(tx); // Failed copyout never calls commit.
    let mut tx = Transaction::new(&fd, Transfer::Readdir, 64).unwrap();
    assert!(matches!(tx.execute(), Ok(Progress { count: 64, next: 2 })));
    assert_eq!(first, tx.buffer());
}

#[test]
fn link_target_is_pinned_across_replacement_and_mount_crossings() {
    let (ns, _, _) = fixture();
    let link = |name: &[u8], target: &[u8]| {
        ns.create_special(ns.root(), name, Special::Symlink(target))
            .unwrap()
    };
    link(b"/m/alias", b"sub/seed");
    let old = ns.resolve_nofollow(ns.root(), b"/m/alias").unwrap();
    link(b"/m/new", b"../n/sub");
    ns.rename(ns.root(), b"/m/new", ns.root(), b"/m/alias")
        .unwrap();
    assert_eq!(old.readlink().unwrap(), b"sub/seed");
    assert_eq!(old.stat().unwrap().attrs.links, 0);
    assert_eq!(
        ns.realpath(ns.root(), b"/m/alias/seed").unwrap(),
        b"/n/sub/seed"
    );
    assert_eq!(ns.realpath(ns.root(), b"/m/alias/../..").unwrap(), b"/");
    assert_eq!(
        read(open(&ns, b"/m/sub/seed", flags()), 16, true),
        b"seed:a\n"
    );
}

#[test]
fn link_expansion_bounds_include_the_unconsumed_suffix() {
    let (ns, _, _) = fixture();
    let target = vec![b'/'; crate::config::GENRT_PATH_MAX - 1];
    ns.create_special(ns.root(), b"/m/root", Special::Symlink(&target))
        .unwrap();
    assert_eq!(ns.realpath(ns.root(), b"/m/root").unwrap(), b"/");
    assert_eq!(
        ns.realpath(ns.root(), b"/m/root/x"),
        Err(errno::ENAMETOOLONG)
    );
    assert_eq!(
        ns.create_special(ns.root(), b"/m/root/x", Special::Symlink(b"target")),
        Err(errno::ENAMETOOLONG)
    );
    ns.create_special(ns.root(), b"/m/self", Special::Symlink(b"self"))
        .unwrap();
    assert_eq!(ns.realpath(ns.root(), b"/m/self"), Err(errno::ELOOP));
}

#[test]
fn umask_applies_to_new_entries_only() {
    use super::vfs::{MutationKind, creation_mode};

    let (ns, fs, _) = fixture();
    ns.mutate(
        ns.root(),
        b"/m/newdir",
        MutationKind::Mkdir(creation_mode(0o777, 0o022)),
    )
    .unwrap();
    let dir = resolve(&ns, ns.root(), b"/m/newdir").unwrap();
    assert_eq!(dir.stat().unwrap().attrs.permissions, 0o755);

    let new = OpenFlags {
        write: true,
        create_mode: Some(creation_mode(0o666, 0o022)),
        ..OpenFlags::default()
    };
    let path = b"/m/newdir/file";
    let file = open(&ns, path, new);
    assert_eq!(file.location().stat().unwrap().attrs.permissions, 0o644);
    write(file, b"contents");
    let reopen = OpenFlags {
        create_mode: Some(creation_mode(0o666, 0o077)),
        truncate: true,
        ..new
    };
    let stat = open(&ns, path, reopen).location().stat().unwrap();
    assert_eq!(
        (stat.size, stat.attrs.permissions, fs.creates()),
        (0, 0o644, 1)
    );
}

#[test]
fn create_truncate_append_seek_sync_stat_and_instance_isolation() {
    let (ns, _, _) = fixture();
    let writable = OpenFlags {
        read: true,
        write: true,
        create_mode: Some(0o644),
        ..OpenFlags::default()
    };
    let fd = open(&ns, b"/m/new", writable);
    write(fd.clone(), b"abc");
    write(fd, b"def");
    let first = open(
        &ns,
        b"/m/new",
        OpenFlags {
            append: true,
            ..writable
        },
    );
    let second = open(
        &ns,
        b"/m/new",
        OpenFlags {
            append: true,
            ..writable
        },
    );
    write(first, b"1");
    write(second, b"2");
    assert_eq!(read(open(&ns, b"/m/new", flags()), 99, true), b"abcdef12");
    assert!(matches!(
        resolve(&ns, ns.root(), b"/n/new"),
        Err(errno::ENOENT)
    ));
    assert_eq!(
        read(open(&ns, b"/m/dynamic", flags()), 99, true),
        b"dynamic:a\n"
    );
    assert_eq!(
        read(open(&ns, b"/n/dynamic", flags()), 99, true),
        b"dynamic:b\n"
    );
    let fd = open(&ns, b"/m/new", writable);
    assert_eq!(fd.seek(-2, 2), Ok(6));
    assert_eq!(read(fd.clone(), 99, true), b"12");
    assert_eq!(fd.location().stat().unwrap().size, 8);
    fd.sync().unwrap();
    drop(open(
        &ns,
        b"/m/new",
        OpenFlags {
            truncate: true,
            ..writable
        },
    ));
    assert_eq!(read(open(&ns, b"/m/new", flags()), 99, true), b"");
}

#[test]
fn no_create_side_effect_for_invalid_directory_flags_or_overlong_canonical_path() {
    let (ns, a, _) = fixture();
    assert!(matches!(
        super::fd::open(
            &ns,
            ns.root(),
            b"/m/missing",
            OpenFlags {
                create_mode: Some(0o644),
                directory: true,
                ..flags()
            }
        ),
        Err(errno::EINVAL)
    ));
    assert_eq!(a.creates(), 0);
    let mut long = Vec::new();
    while long.len() < crate::config::GENRT_PATH_MAX - 2 {
        long.push(b'/');
        let length = (crate::config::GENRT_PATH_MAX - 2 - long.len()).min(NAME_MAX);
        long.resize(long.len() + length, b'a');
    }
    let mut ns = Namespace::new(root(vec![long.clone()])).unwrap();
    let a = Arc::new(TestFs::new("a"));
    ns.mount(&long, a.clone()).unwrap();
    let cwd = resolve(&ns, ns.root(), &long).unwrap();
    let exact = [long.as_slice(), b"/x"].concat();
    open(
        &ns,
        &exact,
        OpenFlags {
            create_mode: Some(0o644),
            ..flags()
        },
    );
    assert_eq!(ns.realpath(cwd.clone(), b"x").unwrap(), exact);
    assert_eq!(
        ns.realpath(cwd.clone(), b"dynamic"),
        Err(errno::ENAMETOOLONG)
    );
    let op = super::fd::open(
        &ns,
        cwd,
        b"xx",
        OpenFlags {
            create_mode: Some(0o644),
            write: true,
            ..flags()
        },
    );
    assert!(matches!(op, Err(errno::ENAMETOOLONG)));
    assert_eq!(a.creates(), 1);
}

#[test]
fn bounded_names_reject_before_creation_and_remain_enumerable() {
    let (ns, a, _) = fixture();
    let writable = OpenFlags {
        create_mode: Some(0o644),
        write: true,
        ..flags()
    };
    let mut path = b"/m/".to_vec();
    path.resize(path.len() + NAME_MAX + 1, b'q');
    let op = super::fd::open(&ns, ns.root(), &path, writable);
    assert!(matches!(op, Err(errno::ENAMETOOLONG)));
    assert_eq!(a.creates(), 0);
    path.pop();
    let file = open(&ns, &path, writable);
    write(file.clone(), b"boundary");
    assert_eq!(read(open(&ns, &path, flags()), 32, true), b"boundary");
    assert_eq!(a.creates(), 1);
    let directory = open(&ns, b"/m", flags());
    let mut tx = Transaction::new(&directory, Transfer::Readdir, IO_CAPACITY).unwrap();
    let Progress { count, .. } = tx.execute().unwrap();
    assert!(
        tx.buffer()[..count]
            .windows(NAME_MAX)
            .any(|name| name == &path[3..])
    );
}

#[test]
fn large_directory_batch_reuses_grown_staging_after_copyout_failure() {
    let dirs = (0..200)
        .map(|i| alloc::format!("/d{i:03}").into_bytes())
        .collect();
    let ns = Namespace::new(root(dirs)).unwrap();
    let fd = open(&ns, b"/", flags());
    let read = || Transaction::new(&fd, Transfer::Readdir, 8192).unwrap();
    let mut first = read();
    // 200 four-byte directory names plus the five-byte file name "hello".
    assert!(matches!(
        first.execute(),
        Ok(Progress {
            count: 4832,
            next: 201
        })
    ));
    let storage = first.staging_identity();
    drop(first);
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        let mut retry = read();
        assert_eq!(retry.staging_identity(), storage);
        assert!(matches!(
            retry.execute(),
            Ok(Progress {
                count: 4832,
                next: 201
            })
        ));
        retry.commit();
        drop(retry);
        assert!(matches!(
            read().execute(),
            Ok(Progress {
                count: 0,
                next: 201
            })
        ));
    });
    assert_eq!(counts, (0, 0, 0));
}

#[test]
fn ramfs_validates_components_and_preserves_nonzero_inode_identity() {
    let mut path = vec![b'/'];
    path.resize(NAME_MAX + 2, b'x');
    assert!(matches!(
        MountedRamfs::new(
            vec![RamFile {
                attrs: crate::fs::backend::Attributes::synthetic(0o644),
                path: path.clone(),
                data: b"x"
            }],
            vec![]
        ),
        Err(super::ramfs::MountError::InvalidPath)
    ));
    assert!(matches!(
        MountedRamfs::new(
            vec![],
            vec![(path, crate::fs::backend::Attributes::synthetic(0o755))]
        ),
        Err(super::ramfs::MountError::InvalidPath)
    ));
    let ns = Namespace::new(root(vec![])).unwrap();
    let file = resolve(&ns, ns.root(), b"/hello").unwrap();
    assert_eq!(file.node().id, 1);
    let root_dir = open(&ns, b"/", flags());
    let mut tx = Transaction::new(&root_dir, Transfer::Readdir, 32).unwrap();
    assert!(matches!(tx.execute(), Ok(Progress { count: 32, next: 1 })));
    assert_eq!(&tx.buffer()[19..25], b"hello\0");
    assert_eq!(&tx.buffer()[..8], &file.node().id.to_ne_bytes());
}

#[test]
fn shared_description_serializes_offset_across_host_threads() {
    let (ns, _, _) = fixture();
    let fd = open(&ns, b"/hello", flags());
    let bytes = std::thread::scope(|scope| {
        let first = scope.spawn(|| read(fd.clone(), 3, true));
        let second = read(fd.clone(), 3, true);
        let mut parts = [first.join().unwrap(), second];
        parts.sort_by_key(|bytes| core::cmp::Reverse(bytes.len()));
        parts.concat()
    });
    assert_eq!(bytes, b"hello");
    let mut empty = read_transaction(&fd, 0);
    assert!(matches!(empty.execute(), Ok(Progress { count: 0, .. })));
    assert!(empty.staging_identity().is_none());
}
#[test]
fn fixed_fd_capacity_rejection_keeps_owned_description_for_unlocked_cleanup() {
    let (ns, _, _) = fixture();
    let mut fds = FdTable::stdio(&console_namespace()).unwrap();
    for expected in 3..32 {
        assert_eq!(
            fds.install(&mut Some(open(&ns, b"/m/dynamic", flags()))),
            Ok(expected)
        );
    }
    assert_eq!(fds.next_free(), Err(errno::EMFILE));
    let mut staged = Some(open(&ns, b"/m/dynamic", flags()));
    assert_eq!(fds.install(&mut staged), Err(errno::EMFILE));
    assert!(staged.is_some());
    assert_eq!(
        fds.get(0).unwrap().location().path().unwrap(),
        b"/dev/console"
    );
    drop(fds.take(7).unwrap());
    assert_eq!(fds.install(&mut staged), Ok(7));
    assert!(staged.is_none());
}

#[test]
fn final_reference_and_partial_open_failure_release_private_state_exactly_once() {
    let (ns, a, _) = fixture();
    let fd = open(&ns, b"/m/dynamic", flags());
    let alias = fd.clone();
    assert_eq!(a.counts(), (1, 0, 1));
    drop(fd);
    assert_eq!(a.counts(), (1, 0, 1));
    drop(alias);
    assert_eq!(a.counts(), (1, 1, 0));
    let failed = super::fd::open(&ns, ns.root(), b"/m/open-error", flags());
    assert!(matches!(failed, Err(errno::EIO)));

    assert_eq!(a.counts(), (2, 2, 0));
    let errors = open(
        &ns,
        b"/m/errors",
        OpenFlags {
            write: true,
            ..flags()
        },
    );
    let mut tx = Transaction::new(&errors, Transfer::Read, 1).unwrap();
    assert!(matches!(tx.execute(), Err(errno::EIO)));
    drop(tx);
    drop(errors);
    assert_eq!(a.counts(), (3, 3, 0));
}

#[test]
fn concurrent_distinct_append_descriptions_never_overwrite_or_split_records() {
    let (ns, _, _) = fixture();
    let writable = OpenFlags {
        read: true,
        write: true,
        create_mode: Some(0o644),
        append: true,
        ..OpenFlags::default()
    };
    let descriptions: Vec<_> = (0..4).map(|_| open(&ns, b"/m/append", writable)).collect();
    let handles: Vec<_> = descriptions
        .into_iter()
        .enumerate()
        .map(|(owner, fd)| {
            std::thread::spawn(move || {
                for _ in 0..64 {
                    write(fd.clone(), &[owner as u8; 8]);
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let fd = open(&ns, b"/m/append", flags());
    let mut bytes = Vec::new();
    loop {
        let chunk = read(fd.clone(), IO_CAPACITY, true);
        if chunk.is_empty() {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    assert_eq!(bytes.len(), 2048);
    let mut counts = [0; 4];
    for chunk in bytes.chunks_exact(8) {
        assert!(chunk.iter().all(|b| *b == chunk[0]));
        counts[chunk[0] as usize] += 1;
    }
    assert_eq!(counts, [64; 4]);
}

#[test]
fn deferred_operations_execute_once() {
    let (ns, a, _) = fixture();
    let fd = open(
        &ns,
        b"/m/deferred-record",
        OpenFlags {
            create_mode: Some(0o644),
            truncate: true,
            write: true,
            ..flags()
        },
    );
    write(fd, b"record");
    assert_eq!(a.deferred_counts(), ([1, 1, 0, 1], [1, 1, 0, 1]));
    let reopened = open(
        &ns,
        b"/m/deferred-record",
        OpenFlags {
            truncate: true,
            write: true,
            ..flags()
        },
    );
    assert!(read(reopened, 6, true).is_empty());
    assert_eq!(a.deferred_counts(), ([1, 2, 1, 1], [1, 2, 1, 1]));
}

fn read_transaction(fd: &Arc<super::fd::OpenDescription>, length: usize) -> Transaction<'_> {
    Transaction::new(fd, Transfer::Read, length).unwrap()
}

fn write_transaction(fd: &Arc<super::fd::OpenDescription>, length: usize) -> Transaction<'_> {
    Transaction::new(fd, Transfer::Write, length).unwrap()
}

#[test]
fn first_and_repeated_small_io_reuse_staging_without_any_heap_operations() {
    let (ns, _, _) = fixture();
    let fd = open(
        &ns,
        b"/m/reuse",
        OpenFlags {
            write: true,
            create_mode: Some(0o644),
            ..flags()
        },
    );
    let generated = open(&ns, b"/m/dynamic", flags());
    let stats = open(&ns, b"/m/stats", flags());
    let archive = open(&ns, b"/hello", flags());
    let errors = open(
        &ns,
        b"/m/errors",
        OpenFlags {
            write: true,
            ..flags()
        },
    );
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        let mut identity = None;
        for length in [1, 64, IO_CAPACITY, 7, IO_CAPACITY] {
            let mut write = write_transaction(&fd, length);
            write.buffer_mut().fill(0x5a);
            let current = write.staging_identity().unwrap();
            assert!(current.2 >= IO_CAPACITY);
            assert_eq!(*identity.get_or_insert(current), current);
            assert!(matches!(write.execute(), Ok(Progress { count, .. }) if count == length));
            drop(write); // No offset commit: overwrite instead of growing backing.
            let mut read = read_transaction(&fd, length);
            assert!(matches!(read.execute(), Ok(Progress { count, .. }) if count == length));
            assert_eq!(read.staging_identity(), identity);
            assert!(read.buffer().iter().all(|b| *b == 0x5a));
        }
        for _ in 0..3 {
            for (description, expected) in [
                (&generated, b"dynamic:a\n".as_slice()),
                (&archive, b"hello".as_slice()),
            ] {
                let mut tx = read_transaction(description, IO_CAPACITY);
                assert!(
                    matches!(tx.execute(), Ok(Progress { count, .. }) if count == expected.len())
                );
                assert_eq!(&tx.buffer()[..expected.len()], expected);
            }
            let mut tx = read_transaction(&stats, IO_CAPACITY);
            assert!(matches!(tx.execute(), Ok(Progress { count, .. }) if count > 0));
            drop(tx);
            let mut tx = read_transaction(&errors, 1);
            assert!(matches!(tx.execute(), Err(errno::EIO)));
            drop(tx);
            let mut tx = write_transaction(&errors, 1);
            tx.buffer_mut()[0] = 1;
            assert!(matches!(tx.execute(), Err(errno::EIO)));
            assert!(matches!(
                Transaction::new(&archive, Transfer::Write, 0),
                Err(errno::EBADF)
            ));
        }
    });
    assert_eq!(counts, (0, 0, 0));
}

#[test]
fn write_fault_submits_nothing_and_short_reads_do_not_expose_old_staging() {
    let (ns, _, _) = fixture();
    let fd = open(
        &ns,
        b"/m/fault",
        OpenFlags {
            write: true,
            create_mode: Some(0o644),
            ..flags()
        },
    );
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        let mut tx = write_transaction(&fd, IO_CAPACITY);
        tx.buffer_mut().fill(0xa5);
        drop(tx); // Failed syscall never submits a backend operation.
        let mut tx = read_transaction(&fd, IO_CAPACITY);
        assert!(matches!(tx.execute(), Ok(Progress { count: 0, next: 0 })));
        // Same-size reuse retains initialization instead of clearing 4 KiB.
        // EOF exposes none of those old staging bytes to the output copy.
        assert!(tx.buffer().iter().all(|b| *b == 0xa5));
        drop(tx);
        let mut tx = write_transaction(&fd, 3);
        tx.buffer_mut().copy_from_slice(b"abc");
        assert!(matches!(tx.execute(), Ok(Progress { count: 3, next: 3 })));
        drop(tx);
        for _ in 0..2 {
            let mut tx = read_transaction(&fd, IO_CAPACITY);
            let Progress { count, next: 3 } = tx.execute().unwrap() else {
                panic!("short read")
            };
            assert_eq!(count, 3);
            assert_eq!(&tx.buffer()[..3], b"abc");
            let mut output = [0xcc; 16];
            output[..count].copy_from_slice(&tx.buffer()[..count]);
            assert_eq!(&output[..3], b"abc");
            assert!(output[3..].iter().all(|b| *b == 0xcc));
            // Simulated failed read copy: drop without committing original offset.
        }
        let mut tx = read_transaction(&fd, 2);
        assert!(matches!(tx.execute(), Ok(Progress { count: 2, next: 2 })));
        tx.commit();
        drop(tx);
        let mut tx = read_transaction(&fd, IO_CAPACITY);
        assert!(matches!(tx.execute(), Ok(Progress { count: 1, next: 3 })));
        assert_eq!(tx.buffer()[0], b'c');
    });
    assert_eq!(counts, (0, 0, 0));
}

#[test]
fn large_io_grows_once_then_reuses_both_staging_and_backing_capacity() {
    let (ns, _, _) = fixture();
    let fd = open(
        &ns,
        b"/m/large",
        OpenFlags {
            write: true,
            create_mode: Some(0o644),
            ..flags()
        },
    );
    let (before, counts) = crate::test_arch_stubs::allocations(|| {
        let mut tx = read_transaction(&fd, 1);
        tx.execute().unwrap();
        tx.staging_identity().unwrap()
    });
    assert_eq!(counts, (0, 0, 0));
    assert!(before.2 >= IO_CAPACITY);
    let length = IO_CAPACITY * 2 + 1;
    let (grown, counts) = crate::test_arch_stubs::allocations(|| {
        let mut tx = write_transaction(&fd, length);
        tx.buffer_mut().fill(0x37);
        assert!(matches!(tx.execute(), Ok(Progress { count, .. }) if count == length));
        tx.staging_identity().unwrap()
    });
    assert_eq!(counts, (0, 2, 0)); // One retained staging and one backing growth.
    assert_eq!(before.0, grown.0);
    assert!(grown.2 >= length);
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        for size in [length, 1, IO_CAPACITY, length, 17] {
            let mut tx = read_transaction(&fd, size);
            assert!(matches!(tx.execute(), Ok(Progress { count, .. }) if count == size));
            assert_eq!(tx.staging_identity(), Some(grown));
            assert!(tx.buffer().iter().all(|b| *b == 0x37));
            drop(tx);
            let mut tx = write_transaction(&fd, size);
            tx.buffer_mut().fill(0x37);
            tx.execute().unwrap();
            assert_eq!(tx.staging_identity(), Some(grown));
        }
        // Deterministic capacity overflow must return the acquired lease on drop.
        assert!(matches!(
            Transaction::new(&fd, Transfer::Read, usize::MAX),
            Err(errno::ENOMEM)
        ));
        let mut tx = read_transaction(&fd, 1);
        tx.execute().unwrap();
        assert_eq!(tx.staging_identity(), Some(grown));
    });
    assert_eq!(counts, (0, 0, 0));
}

#[test]
fn allocation_failure_precedes_create_and_growth_failure_returns_the_lease() {
    let (ns, backend, _) = fixture();

    crate::test_arch_stubs::failing_allocation(IO_CAPACITY, || {
        assert!(matches!(
            super::fd::open(
                &ns,
                ns.root(),
                b"/m/untouched",
                OpenFlags {
                    create_mode: Some(0o644),
                    ..flags()
                }
            ),
            Err(errno::ENOMEM)
        ));
    });

    assert_eq!(backend.creates(), 0);
    assert_eq!(backend.counts(), (0, 0, 0));
    let fd = open(&ns, b"/m/dynamic", flags());
    let mut tx = read_transaction(&fd, 1);
    tx.execute().unwrap();
    let identity = tx.staging_identity();
    drop(tx);
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        crate::test_arch_stubs::failing_allocation(IO_CAPACITY + 1, || {
            assert!(matches!(
                Transaction::new(&fd, Transfer::Read, IO_CAPACITY + 1),
                Err(errno::ENOMEM)
            ));
        });
        let mut tx = read_transaction(&fd, 1);
        assert!(matches!(tx.execute(), Ok(Progress { count: 1, next: 1 })));
        assert_eq!(tx.staging_identity(), identity);
        assert_eq!(tx.buffer(), b"d");
    });
    assert_eq!(counts, (0, 1, 0));
    drop(fd);
    assert_eq!(backend.counts(), (1, 1, 0));
}

#[test]
fn dup_replacement_detaches_the_last_reference_for_unlocked_cleanup() {
    let (ns, _, _) = fixture();
    let mut table = FdTable::new();
    let source = open(&ns, b"/hello", flags());
    let replaced = open(&ns, b"/m/dynamic", flags());
    let weak = Arc::downgrade(&replaced);
    assert_eq!(table.install(&mut Some(source)), Ok(0));
    assert_eq!(table.install(&mut Some(replaced)), Ok(1));
    let limit = super::fd::MAX_FDS;
    assert!(table.dup2(limit, 1).is_err());
    assert!(table.dup2(0, limit).is_err());
    let removed = table.dup2(0, 1).unwrap();
    assert!(weak.upgrade().is_some());
    drop(removed);
    assert!(weak.upgrade().is_none());
    assert!(table.dup2(0, 0).unwrap().is_none());
    drop(table.take(0).unwrap());
    assert!(matches!(table.dup2(0, 0), Err(errno::EBADF)));
    assert_eq!(table.dup(1), Ok(0));
    for expected in 2..limit {
        assert_eq!(table.dup(0), Ok(expected));
    }
    assert_eq!(table.dup(limit), Err(errno::EBADF));
    assert_eq!(table.dup(0), Err(errno::EMFILE));
    assert_eq!(
        core::mem::size_of::<FdTable>(),
        (limit + 1) * core::mem::size_of::<usize>()
    );
}
