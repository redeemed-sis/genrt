//! Focused pure host contracts for namespace, backend, OFD and failure ownership.

use super::{
    backend::*,
    fd::FdTable,
    io::{Descriptor, IoTransaction as Transaction},
    ramfs::{MountedRamfs, RamFile},
    testfs::TestFs,
    vfs::{Location, Namespace},
};
use crate::errno;
use alloc::{sync::Arc, vec, vec::Vec};

fn root(directories: Vec<Vec<u8>>) -> Arc<dyn Backend> {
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
fn descriptor(ns: &Namespace, path: &[u8], flags: OpenFlags) -> Arc<Descriptor> {
    Arc::new(Descriptor::Vfs(open(ns, path, flags)))
}

fn table_vfs(table: &FdTable, fd: usize) -> Arc<super::fd::OpenDescription> {
    let descriptor = table.get(fd).unwrap();
    let Descriptor::Vfs(description) = descriptor.as_ref() else {
        panic!("VFS descriptor")
    };
    description.clone()
}

fn complete(tx: &mut Transaction) -> Result<Reply, isize> {
    tx.execute()
}
fn read(fd: Arc<super::fd::OpenDescription>, count: usize, commit: bool) -> Vec<u8> {
    let mut tx = Transaction::file(
        &fd,
        Operation::Read {
            offset: 0,
            limit: count,
        },
        count,
    )
    .unwrap();
    let Reply::Io { count, .. } = complete(&mut tx).unwrap() else {
        panic!("not IO");
    };
    let result = tx.buffer()[..count].to_vec();
    if commit {
        tx.commit();
    }
    result
}

fn write(fd: Arc<super::fd::OpenDescription>, data: &[u8]) {
    let mut tx = Transaction::file(
        &fd,
        Operation::Write {
            offset: 0,
            append: false,
        },
        data.len(),
    )
    .unwrap();
    tx.buffer_mut().copy_from_slice(data);
    assert!(matches!(complete(&mut tx), Ok(Reply::Io { count, .. }) if count == data.len()));
    tx.commit();
}

#[test]
fn traversal_mount_parent_relative_directory_and_conflicts() {
    let (mut ns, a, _) = fixture();
    let sub = resolve(&ns, ns.root(), b"/m/sub").unwrap();
    assert_eq!(
        resolve(&ns, sub.clone(), b"..//../n/./dynamic")
            .unwrap()
            .path(),
        b"/n/dynamic"
    );
    assert_eq!(
        resolve(&ns, sub, b"/../../m/../hello").unwrap().path(),
        b"/hello"
    );
    assert!(matches!(
        resolve(&ns, ns.root(), b"/missing/../hello"),
        Err(errno::ENOENT)
    ));
    assert!(matches!(
        resolve(&ns, ns.root(), b"/hello/../m"),
        Err(errno::ENOTDIR)
    ));
    assert!(matches!(
        resolve(&ns, ns.root(), b"/m/dynamic/"),
        Err(errno::ENOTDIR)
    ));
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
    assert_eq!(nested.path(), b"/m");
}

#[test]
fn location_dispatch_selects_the_mount_and_node_without_a_request_target() {
    let (ns, _, _) = fixture();
    let writable = OpenFlags {
        write: true,
        create: true,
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
    let mut request = Request::new(Operation::Stat);
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        for (location, size) in [(&a, 3), (&b, 7), (&other, 9), (&a, 3)] {
            let Ok(Reply::Stat(stat)) = location.execute(&mut request) else {
                panic!("stat completion");
            };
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
    assert!(matches!(
        resolve(&ns, ns.root(), b"/m/old"),
        Err(errno::ENOENT)
    ));
    assert!(resolve(&ns, ns.root(), b"/m/dynamic").is_ok());
    let mut directory = Transaction::file(&old_dir, Operation::Readdir { offset: 0 }, 512).unwrap();
    assert!(
        matches!(complete(&mut directory), Ok(Reply::Entry(Some(entry))) if entry.name == b"old")
    );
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
        .collect();
    let ns = Namespace::new(root(directories)).unwrap();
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
    assert_eq!(ns.mount_count(), 16);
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
        inner: Arc<dyn Backend>,
    }
    impl Backend for Paused {
        fn close(&self, node: Node, state: Option<alloc::boxed::Box<dyn core::any::Any + Send>>) {
            self.inner.close(node, state);
        }
        fn root(&self) -> Node {
            self.inner.root()
        }

        fn execute(&self, target: Node, request: &mut Request) -> Result<Reply, isize> {
            if self.pause.swap(false, Ordering::AcqRel) {
                self.barrier.wait();
                self.barrier.wait();
            }
            self.inner.execute(target, request)
        }
    }
    let backend = Arc::new(Paused {
        pause: AtomicBool::new(true),
        barrier: std::sync::Barrier::new(2),
        inner: Arc::new(
            MountedRamfs::new(
                vec![RamFile {
                    attrs: crate::fs::backend::Attributes::synthetic(0o644),
                    path: b"/gate/m/old".to_vec(),
                    data: b"old",
                }],
                Vec::new(),
            )
            .unwrap(),
        ),
    });
    let ns = Namespace::new(backend.clone()).unwrap();

    std::thread::scope(|scope| {
        let lookup = scope.spawn(|| resolve(&ns, ns.root(), b"/gate/m/old"));
        backend.barrier.wait();
        let target = resolve(&ns, ns.root(), b"/gate/m").unwrap();
        assert!(ns.attach(target, root(Vec::new())).unwrap());
        backend.barrier.wait();
        assert!(lookup.join().unwrap().is_ok());
    });
    assert!(matches!(
        resolve(&ns, ns.root(), b"/gate/m/old"),
        Err(errno::ENOENT)
    ));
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
            create: true,
            write: true,
            ..flags()
        },
    );
    assert!(matches!(op, Err(errno::EROFS)));
    let fd = open(&ns, b"/hello", flags());
    assert!(matches!(
        Transaction::file(
            &fd,
            Operation::Write {
                offset: 0,
                append: false
            },
            1
        ),
        Err(errno::EBADF)
    ));
    assert!(matches!(
        Transaction::file(&fd, Operation::Truncate { size: 0 }, 0),
        Err(errno::EBADF)
    ));
    assert_eq!(read(open(&ns, b"/hello", flags()), 8, true), b"hello");
    assert!(!read(open(&ns, b"/m/dynamic", flags()), 32, true).is_empty());
}

#[test]
fn fork_tables_share_exact_offsets_but_separate_opens_do_not() {
    let (ns, _, _) = fixture();
    let mut parent = crate::console::stdio().unwrap();
    assert_eq!(
        parent.install(&mut Some(descriptor(&ns, b"/hello", flags()))),
        Ok(3)
    );
    let mut child = parent.clone();
    assert!(Arc::ptr_eq(&parent.get(3).unwrap(), &child.get(3).unwrap()));
    assert_eq!(read(table_vfs(&parent, 3), 2, true), b"he");
    assert_eq!(read(table_vfs(&child, 3), 2, true), b"ll");
    assert_eq!(read(open(&ns, b"/hello", flags()), 2, true), b"he");
    drop(parent.take(3).unwrap());
    assert_eq!(read(table_vfs(&child, 3), 2, true), b"o");
    drop(child.take(3).unwrap());
    assert_eq!(
        child.install(&mut Some(descriptor(&ns, b"/m", flags()))),
        Ok(3)
    );
    let copied = child.clone();
    let dir = table_vfs(&child, 3);
    let mut tx = Transaction::file(&dir, Operation::Readdir { offset: 0 }, 0).unwrap();
    let Reply::Entry(Some(first)) = complete(&mut tx).unwrap() else {
        panic!("entry");
    };
    tx.commit();
    drop(tx);
    let dir = table_vfs(&copied, 3);
    let mut tx = Transaction::file(&dir, Operation::Readdir { offset: 0 }, 0).unwrap();
    let Reply::Entry(Some(second)) = complete(&mut tx).unwrap() else {
        panic!("entry");
    };
    assert_ne!(first.name, second.name);
}

#[test]
fn dup_and_child_stdout_replacement_share_vfs_offsets_without_changing_parent_console() {
    let (ns, backend, _) = fixture();
    let mut parent = crate::console::stdio().unwrap();
    let console = parent.get(1).unwrap();
    let file = parent
        .install(&mut Some(descriptor(&ns, b"/m/dynamic", flags())))
        .unwrap();
    let duplicate = parent.dup(file).unwrap();
    assert_eq!(read(table_vfs(&parent, file), 2, true), b"dy");
    assert_eq!(read(table_vfs(&parent, duplicate), 2, true), b"na");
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
    assert_eq!(read(table_vfs(&child, 1), 3, true), b"mic");
    let before = backend.counts();
    drop(child.take(duplicate).unwrap());
    assert_eq!(backend.counts(), before);
    drop(child.take(1).unwrap());
    assert_eq!(backend.counts().1, before.1 + 1);
    drop(parent.take(0).unwrap());
    assert_eq!(
        parent.install(&mut Some(descriptor(&ns, b"/hello", flags()))),
        Ok(0)
    );
    assert_eq!(read(table_vfs(&parent, 0), 5, true), b"hello");
}

#[test]
fn unsuccessful_copy_rolls_back_file_and_directory_positions() {
    let (ns, _, _) = fixture();
    let fd = open(&ns, b"/hello", flags());
    assert_eq!(read(fd.clone(), 2, false), b"he");
    assert_eq!(read(fd, 2, true), b"he");
    let fd = open(&ns, b"/m", flags());
    let mut tx = Transaction::file(&fd, Operation::Readdir { offset: 0 }, 0).unwrap();
    let Reply::Entry(Some(first)) = complete(&mut tx).unwrap() else {
        panic!("entry");
    };
    drop(tx); // EFAULT/too-small output never calls commit.
    let mut tx = Transaction::file(&fd, Operation::Readdir { offset: 0 }, 0).unwrap();
    let Reply::Entry(Some(retry)) = complete(&mut tx).unwrap() else {
        panic!("entry");
    };
    assert_eq!(first.name, retry.name);
}

#[test]
fn create_truncate_append_seek_sync_stat_and_instance_isolation() {
    let (ns, _, _) = fixture();
    let writable = OpenFlags {
        read: true,
        write: true,
        create: true,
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
    let mut tx = Transaction::file(
        &fd,
        Operation::Seek {
            current: 0,
            displacement: -2,
            whence: 2,
        },
        0,
    )
    .unwrap();
    assert!(matches!(complete(&mut tx), Ok(Reply::Position(6))));
    tx.commit();
    drop(tx);
    assert_eq!(read(fd.clone(), 99, true), b"12");
    let mut tx = Transaction::file(&fd, Operation::Stat, 0).unwrap();
    assert!(matches!(
        complete(&mut tx),
        Ok(Reply::Stat(Stat { size: 8, .. }))
    ));
    drop(tx);
    let mut tx = Transaction::file(&fd, Operation::Sync, 0).unwrap();
    assert!(matches!(complete(&mut tx), Ok(Reply::Done)));
    drop(tx);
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
                create: true,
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
    let op = super::fd::open(
        &ns,
        cwd,
        b"xx",
        OpenFlags {
            create: true,
            write: true,
            ..flags()
        },
    );
    assert!(matches!(op, Err(errno::ENAMETOOLONG)));
    assert_eq!(a.creates(), 0);
}

#[test]
fn bounded_names_reject_before_creation_and_remain_enumerable() {
    let (ns, a, _) = fixture();
    let writable = OpenFlags {
        create: true,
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
    let mut found = false;
    for _ in 0..16 {
        let mut tx = Transaction::file(&directory, Operation::Readdir { offset: 0 }, 0).unwrap();
        let Reply::Entry(entry) = complete(&mut tx).unwrap() else {
            panic!("not a directory entry");
        };
        let Some(entry) = entry else { break };
        assert!(entry.name.len() <= NAME_MAX);
        let mut encoded = [0; IO_CAPACITY];
        assert!(
            crate::syscall::encode_dirent64(&mut encoded, entry.node.id, 1, 8, &entry.name)
                .is_some()
        );
        found |= entry.name == path[3..];
        tx.commit();
    }
    assert!(found);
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
    let mut tx = Transaction::file(&root_dir, Operation::Readdir { offset: 0 }, 0).unwrap();
    let Reply::Entry(Some(entry)) = complete(&mut tx).unwrap() else {
        panic!("missing archive entry");
    };
    assert_eq!(entry.name, b"hello");
    assert_eq!(entry.node, file.node());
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
    assert!(matches!(empty.execute(), Ok(Reply::Io { count: 0, .. })));
    assert!(empty.staging_identity().is_none());
}
#[test]
fn fixed_fd_capacity_rejection_keeps_owned_description_for_unlocked_cleanup() {
    let (ns, _, _) = fixture();
    let mut fds = crate::console::stdio().unwrap();
    for expected in 3..32 {
        assert_eq!(
            fds.install(&mut Some(descriptor(&ns, b"/m/dynamic", flags()))),
            Ok(expected)
        );
    }
    assert_eq!(fds.next_free(), Err(errno::EMFILE));
    let mut staged = Some(descriptor(&ns, b"/m/dynamic", flags()));
    assert_eq!(fds.install(&mut staged), Err(errno::EMFILE));
    assert!(staged.is_some());
    assert!(matches!(
        fds.get(0).unwrap().as_ref(),
        Descriptor::Endpoint(_)
    ));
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
    let mut tx = Transaction::file(
        &errors,
        Operation::Read {
            offset: 0,
            limit: 1,
        },
        1,
    )
    .unwrap();
    assert!(matches!(complete(&mut tx), Err(errno::EIO)));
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
        create: true,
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
            create: true,
            truncate: true,
            write: true,
            ..flags()
        },
    );
    write(fd, b"record");
    assert_eq!(a.deferred_counts(), ([1; 4], [1; 4]));
}

fn read_transaction(fd: &Arc<super::fd::OpenDescription>, length: usize) -> Transaction<'_> {
    Transaction::file(
        &fd,
        Operation::Read {
            offset: 0,
            limit: length,
        },
        length,
    )
    .unwrap()
}

fn write_transaction(fd: &Arc<super::fd::OpenDescription>, length: usize) -> Transaction<'_> {
    Transaction::file(
        &fd,
        Operation::Write {
            offset: 0,
            append: false,
        },
        length,
    )
    .unwrap()
}

#[test]
fn first_and_repeated_small_io_reuse_request_without_any_heap_operations() {
    let (ns, _, _) = fixture();
    let fd = open(
        &ns,
        b"/m/reuse",
        OpenFlags {
            write: true,
            create: true,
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
            assert!(matches!(complete(&mut write), Ok(Reply::Io { count, .. }) if count == length));
            drop(write); // No offset commit: overwrite instead of growing backing.
            let mut read = read_transaction(&fd, length);
            assert!(matches!(complete(&mut read), Ok(Reply::Io { count, .. }) if count == length));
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
                    matches!(complete(&mut tx), Ok(Reply::Io { count, .. }) if count == expected.len())
                );
                assert_eq!(&tx.buffer()[..expected.len()], expected);
            }
            let mut tx = read_transaction(&stats, IO_CAPACITY);
            assert!(matches!(complete(&mut tx), Ok(Reply::Io { count, .. }) if count > 0));
            drop(tx);
            let mut tx = read_transaction(&errors, 1);
            assert!(matches!(complete(&mut tx), Err(errno::EIO)));
            drop(tx);
            let mut tx = write_transaction(&errors, 1);
            tx.buffer_mut()[0] = 1;
            assert!(matches!(complete(&mut tx), Err(errno::EIO)));
            assert!(matches!(
                Transaction::file(
                    &archive,
                    Operation::Write {
                        offset: 0,
                        append: false
                    },
                    0
                ),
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
            create: true,
            ..flags()
        },
    );
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        let mut tx = write_transaction(&fd, IO_CAPACITY);
        tx.buffer_mut().fill(0xa5);
        drop(tx); // Failed syscall never submits a backend operation.
        let mut tx = read_transaction(&fd, IO_CAPACITY);
        assert!(matches!(
            complete(&mut tx),
            Ok(Reply::Io { count: 0, next: 0 })
        ));
        // Same-size reuse retains initialization instead of clearing 4 KiB.
        // EOF exposes none of those old staging bytes to the output copy.
        assert!(tx.buffer().iter().all(|b| *b == 0xa5));
        drop(tx);
        let mut tx = write_transaction(&fd, 3);
        tx.buffer_mut().copy_from_slice(b"abc");
        assert!(matches!(
            complete(&mut tx),
            Ok(Reply::Io { count: 3, next: 3 })
        ));
        drop(tx);
        for _ in 0..2 {
            let mut tx = read_transaction(&fd, IO_CAPACITY);
            let Reply::Io { count, next: 3 } = complete(&mut tx).unwrap() else {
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
        assert!(matches!(
            complete(&mut tx),
            Ok(Reply::Io { count: 2, next: 2 })
        ));
        tx.commit();
        drop(tx);
        let mut tx = read_transaction(&fd, IO_CAPACITY);
        assert!(matches!(
            complete(&mut tx),
            Ok(Reply::Io { count: 1, next: 3 })
        ));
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
            create: true,
            ..flags()
        },
    );
    let (before, counts) = crate::test_arch_stubs::allocations(|| {
        let mut tx = read_transaction(&fd, 1);
        complete(&mut tx).unwrap();
        tx.staging_identity().unwrap()
    });
    assert_eq!(counts, (0, 0, 0));
    assert!(before.2 >= IO_CAPACITY);
    let length = IO_CAPACITY * 2 + 1;
    let (grown, counts) = crate::test_arch_stubs::allocations(|| {
        let mut tx = write_transaction(&fd, length);
        tx.buffer_mut().fill(0x37);
        assert!(matches!(complete(&mut tx), Ok(Reply::Io { count, .. }) if count == length));
        tx.staging_identity().unwrap()
    });
    assert_eq!(counts, (0, 2, 0)); // One retained staging and one backing growth.
    assert_eq!(before.0, grown.0);
    assert!(grown.2 >= length);
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        for size in [length, 1, IO_CAPACITY, length, 17] {
            let mut tx = read_transaction(&fd, size);
            assert!(matches!(complete(&mut tx), Ok(Reply::Io { count, .. }) if count == size));
            assert_eq!(tx.staging_identity(), Some(grown));
            assert!(tx.buffer().iter().all(|b| *b == 0x37));
            drop(tx);
            let mut tx = write_transaction(&fd, size);
            tx.buffer_mut().fill(0x37);
            complete(&mut tx).unwrap();
            assert_eq!(tx.staging_identity(), Some(grown));
        }
        // Deterministic capacity overflow must return the acquired lease on drop.
        assert!(matches!(
            Transaction::file(
                &fd,
                Operation::Read {
                    offset: 0,
                    limit: usize::MAX
                },
                usize::MAX
            ),
            Err(errno::ENOMEM)
        ));
        let mut tx = read_transaction(&fd, 1);
        complete(&mut tx).unwrap();
        assert_eq!(tx.staging_identity(), Some(grown));
    });
    assert_eq!(counts, (0, 0, 0));
}

#[test]
fn allocation_failure_on_open_closes_once_and_growth_failure_returns_the_lease() {
    let (ns, backend, _) = fixture();

    crate::test_arch_stubs::failing_allocation(IO_CAPACITY, || {
        assert!(matches!(
            super::fd::open(&ns, ns.root(), b"/m/dynamic", flags()),
            Err(errno::ENOMEM)
        ));
    });

    assert_eq!(backend.counts(), (1, 1, 0));
    let fd = open(&ns, b"/m/dynamic", flags());
    let mut tx = read_transaction(&fd, 1);
    complete(&mut tx).unwrap();
    let identity = tx.staging_identity();
    drop(tx);
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        crate::test_arch_stubs::failing_allocation(IO_CAPACITY + 1, || {
            assert!(matches!(
                Transaction::file(
                    &fd,
                    Operation::Read {
                        offset: 0,
                        limit: IO_CAPACITY + 1
                    },
                    IO_CAPACITY + 1
                ),
                Err(errno::ENOMEM)
            ));
        });
        let mut tx = read_transaction(&fd, 1);
        assert!(matches!(
            complete(&mut tx),
            Ok(Reply::Io { count: 1, next: 1 })
        ));
        assert_eq!(tx.staging_identity(), identity);
        assert_eq!(tx.buffer(), b"d");
    });
    assert_eq!(counts, (0, 1, 0));
    drop(fd);
    assert_eq!(backend.counts(), (2, 2, 0));
}
