use super::*;
use crate::fs::procfs::{self, Caller, File, Mode};
use alloc::boxed::Box;
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};

fn mounted() -> (Namespace, procfs::Registration) {
    let mut ns = Namespace::new(root(vec![b"/proc".to_vec()])).unwrap();
    let reg = procfs::mount(&mut ns).unwrap();
    (ns, reg)
}

#[test]
fn withdrawal_detaches_the_name_not_the_open_snapshot() {
    let (ns, root) = mounted();
    let group = root.create_dir("group").unwrap();
    let blob: Arc<[u8]> = Arc::from(&b"a\0\xffz"[..]);
    let data = blob.clone();
    let file = group
        .register_file("data", Mode::ReadOnly, move |_| {
            Ok(procfs::snapshot(data.clone()))
        })
        .unwrap();
    let path = b"/proc/group/data";
    assert!(matches!(root.create_dir("../bad"), Err(errno::EINVAL)));
    assert!(matches!(group.create_dir("data"), Err(errno::EEXIST)));
    assert!(matches!(file.create_dir("bad"), Err(errno::ENOTDIR)));
    assert_eq!(group.unregister(), Err(errno::ENOTEMPTY));
    let old = open(&ns, path, flags());
    let old_id = old.location().node();
    assert_eq!(read(old.clone(), 2, true), b"a\0");
    file.unregister().unwrap();
    assert_eq!(old.location().stat().unwrap().attrs.links, 0);
    assert!(matches!(resolve(&ns, ns.root(), path), Err(errno::ENOENT)));
    let replacement = group
        .register_file("data", Mode::ReadOnly, |_| Ok(procfs::snapshot(b"new")))
        .unwrap();
    assert_eq!(file.unregister(), Err(errno::ENOENT));
    let new = open(&ns, path, flags());
    assert_ne!(old_id, new.location().node());
    assert_eq!(read(new, 32, true), b"new");
    assert_eq!(read(old, 32, true), b"\xffz");
    assert_eq!(Arc::strong_count(&blob), 1);
    let cwd = resolve(&ns, ns.root(), b"/proc/group").unwrap();
    replacement.unregister().unwrap();
    assert_eq!(group.unregister(), Err(errno::EBUSY));
    drop(cwd);
    group.unregister().unwrap();
    assert!(matches!(group.create_dir("lost"), Err(errno::ENOENT)));
}

#[test]
fn directory_batches_use_the_requested_size_not_the_report_buffer() {
    let (ns, root) = mounted();
    for i in 0..200 {
        root.create_dir(&alloc::format!("d{i:03}")).unwrap();
    }
    let dir = open(&ns, b"/proc", flags());
    let mut batch = Transaction::file(&dir, Transfer::Readdir, 2 * IO_CAPACITY).unwrap();
    let progress = batch.execute().unwrap();
    assert!(progress.count > IO_CAPACITY);
    assert_eq!(progress.next, 200);
}

#[test]
fn sequential_report_retries_from_committed_cursor_without_replaying_prefixes() {
    let (ns, root) = mounted();
    let renders = Arc::new(AtomicUsize::new(0));
    let calls = renders.clone();
    let long = "x".repeat(IO_CAPACITY + 5);
    let expected = alloc::format!("head\n{long}\ntail\n");
    root.register_file("report", Mode::ReadOnly, move |_| {
        let calls = calls.clone();
        let long = long.clone();
        procfs::sequential(IO_CAPACITY + 6, move |index, out| {
            let line = match index {
                0 => "head",
                1 => &long,
                2 => "tail",
                _ => return Ok(false),
            };
            calls.fetch_add(1, SeqCst);
            writeln!(out, "{line}").map_err(|_| errno::EOVERFLOW)?;
            Ok(true)
        })
    })
    .unwrap();
    let path = b"/proc/report";
    let mut table = FdTable::new();
    let fd = table
        .install(&mut Some(descriptor(&ns, path, flags())))
        .unwrap();
    let alias = table.dup(fd).unwrap();
    let file = table_vfs(&table, fd);
    assert_eq!(read(file.clone(), 2, true), b"he");
    assert_eq!(read(table_vfs(&table, alias), 8, false), b"ad\nxxxxx");
    assert_eq!(read(table_vfs(&table.clone(), alias), 5, true), b"ad\nxx");
    let before = renders.load(SeqCst);
    let (_, allocations) = crate::test_arch_stubs::allocations(|| {
        for _ in 0..32 {
            let mut tx = Transaction::file(&file, Transfer::Read, 1).unwrap();
            assert_eq!(tx.execute().unwrap().count, 1);
            assert_eq!(tx.buffer(), b"x");
            tx.commit();
        }
    });
    assert_eq!(allocations, (0, 0, 0));
    assert_eq!(before, renders.load(SeqCst));
    assert_eq!(
        read(file.clone(), IO_CAPACITY, true),
        &expected.as_bytes()[b"head\nxx".len() + 32..]
    );
    assert!(read(file.clone(), 8, true).is_empty());
    assert!(read(file.clone(), 8, true).is_empty());
    assert_eq!(read(open(&ns, path, flags()), 5, true), b"head\n");
    assert_eq!(file.seek(1, 0), Err(errno::ESPIPE));
    file.seek(0, 0).unwrap();
    let mut bytes = read(file.clone(), IO_CAPACITY * 2, true);
    assert_eq!(bytes.len(), IO_CAPACITY);
    bytes.extend(read(file, IO_CAPACITY, true));
    assert_eq!(bytes, expected.as_bytes());
}

struct Control {
    effects: Arc<AtomicUsize>,
    report: Box<dyn File>,
}

impl File for Control {
    fn read(&mut self, caller: Caller, offset: u64, out: &mut [u8]) -> Result<usize, isize> {
        self.report.read(caller, offset, out)
    }

    fn write(&mut self, _: Caller, command: &[u8]) -> Result<(), isize> {
        if command != b"on\n" {
            return Err(errno::EINVAL);
        }
        self.effects.fetch_add(1, SeqCst);
        Ok(())
    }
}

#[test]
fn control_rejects_oversize_before_growth_and_commits_one_whole_message() {
    let (ns, root) = mounted();
    let operations = Arc::new(AtomicUsize::new(0));
    let effects = operations.clone();
    root.register_file("control", Mode::ReadWrite { max_bytes: 3 }, move |_| {
        Ok(Box::new(Control {
            effects: effects.clone(),
            report: procfs::sequential(8, |index, out| {
                if index != 0 {
                    return Ok(false);
                }
                out.write_str("status\n").map_err(|_| errno::EOVERFLOW)?;
                Ok(true)
            })?,
        }))
    })
    .unwrap();
    let fd = open(
        &ns,
        b"/proc/control",
        OpenFlags {
            write: true,
            ..flags()
        },
    );
    assert_eq!(read(fd.clone(), 2, true), b"st");
    let (_, allocations) = crate::test_arch_stubs::allocations(|| {
        assert!(matches!(
            Transaction::file(&fd, Transfer::Write, IO_CAPACITY + 1),
            Err(errno::E2BIG)
        ));
        let mut tx = Transaction::file(&fd, Transfer::Write, 2).unwrap();
        tx.buffer_mut().copy_from_slice(b"on");
        assert_eq!(tx.execute(), Err(errno::EINVAL));
        drop(tx);
        assert_eq!(operations.load(SeqCst), 0);
        write(fd.clone(), b"on\n");
    });
    assert_eq!(allocations, (0, 0, 0));
    assert_eq!(operations.load(SeqCst), 1);
    assert_eq!(read(fd, 8, true), b"atus\n");
}
