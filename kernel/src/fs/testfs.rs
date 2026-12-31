//! Feature-only fixture. Suspend after observable effects to test exactly-once calls.
#[cfg(feature = "qemu-test-vfs")]
mod devices;
#[cfg(feature = "qemu-test-vfs")]
mod proc;
mod stream;

use super::backend::*;
use super::inode::{Dentry, Inode};
#[cfg(feature = "qemu-test-vfs")]
use super::vfs::Namespace;
use crate::{
    device::{DeviceId, DeviceKind},
    errno::{self, Errno},
    sync::{Slot, SpinLock, WaitQueue},
};
use alloc::sync::Arc;
use alloc::{format, vec, vec::Vec};
use core::{
    fmt::{self, Write},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

struct File {
    node: Node,
    attrs: Attributes,
    rdev: Option<DeviceId>,
    parent: u64,
    name: Vec<u8>,
    data: Vec<u8>,
}
struct Store {
    files: Vec<File>,
}

impl Store {
    fn mutable_index(&self, node: Node) -> Result<usize, Errno> {
        let index = node.id.checked_sub(16).ok_or(errno::EROFS)? as usize;
        if self.files.get(index).is_none_or(|f| f.parent == 0) {
            return Err(errno::ENOENT);
        }
        Ok(index)
    }

    fn detach(&mut self, node: Node) -> Result<(), Errno> {
        let index = self.mutable_index(node)?;
        if node.kind == Kind::Directory && self.files.iter().any(|f| f.parent == node.id) {
            return Err(errno::ENOTEMPTY);
        }
        // Zero is never a directory ID. Keep the fixture slot until unmount:
        // pinned inodes can still read it and indices must never be reused.
        self.files[index].parent = 0;
        Ok(())
    }
}

struct Gate {
    released: bool,
    sleepers: usize,
}

struct Generated {
    bytes: [u8; 512],
    length: usize,
}

impl Write for Generated {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let end = self.length.checked_add(value.len()).ok_or(fmt::Error)?;
        let target = self.bytes.get_mut(self.length..end).ok_or(fmt::Error)?;
        target.copy_from_slice(value.as_bytes());
        self.length = end;
        Ok(())
    }
}

#[cfg(not(test))]
fn assert_task_callback() {
    assert!(
        crate::sync::preempt::is_preemptible(),
        "testfs: blocking callback outside preemptible task context"
    );
}

/// Independently owned writable fixture instance with generated files and delay.
pub(crate) struct TestFs {
    label: &'static str,
    store: Slot<Store>,
    gate: SpinLock<Gate>,
    ready: WaitQueue,
    stream: Arc<stream::Stream>,
    opens: AtomicUsize,
    closes: AtomicUsize,
    live: AtomicUsize,
    creates: AtomicUsize,
    pending: AtomicUsize,
    completed: AtomicUsize,
    fail_unmount: AtomicBool,
    deferred: [AtomicUsize; 4],
    resumed: [AtomicUsize; 4],
}

impl TestFs {
    /// Allocate fixture metadata outside shared locks.
    /// # Arguments
    /// * `label` - Static instance label appearing in generated content.
    /// # Returns
    /// Independent fixture with empty mutable root and one subdirectory seed.
    pub(crate) fn new(label: &'static str) -> Self {
        Self {
            label,
            store: Slot::new(Store {
                files: vec![File {
                    node: node(16),
                    attrs: Attributes::synthetic(0o644),
                    rdev: None,
                    parent: 2,
                    name: b"seed".to_vec(),
                    data: format!("seed:{label}\n").into_bytes(),
                }],
            }),
            gate: SpinLock::new(Gate {
                released: false,
                sleepers: 0,
            }),
            ready: WaitQueue::new(),
            stream: Arc::new(stream::Stream::default()),
            opens: AtomicUsize::new(0),
            closes: AtomicUsize::new(0),
            live: AtomicUsize::new(0),
            creates: AtomicUsize::new(0),
            pending: AtomicUsize::new(0),
            completed: AtomicUsize::new(0),
            fail_unmount: AtomicBool::new(false),
            deferred: core::array::from_fn(|_| AtomicUsize::new(0)),
            resumed: core::array::from_fn(|_| AtomicUsize::new(0)),
        }
    }

    /// Count actual create submissions for side-effect regression tests.
    /// # Returns
    /// Create count without allocation or owner locking.
    #[cfg(test)]
    pub(crate) fn creates(&self) -> usize {
        self.creates.load(Ordering::Relaxed)
    }

    /// Inspect exact quiescent release counters in focused host tests.
    /// # Returns
    /// Open, close and live counts; individual loads are diagnostic snapshots.
    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize, usize) {
        (
            self.opens.load(Ordering::Relaxed),
            self.closes.load(Ordering::Relaxed),
            self.live.load(Ordering::Relaxed),
        )
    }

    /// Inspect exact deferred submissions and resumes after host fixture work.
    /// # Returns
    /// Stage counts (create/open/truncate/write); no allocation or locking.
    #[cfg(test)]
    pub(crate) fn deferred_counts(&self) -> ([usize; 4], [usize; 4]) {
        (
            self.deferred.each_ref().map(|v| v.load(Ordering::SeqCst)),
            self.resumed.each_ref().map(|v| v.load(Ordering::SeqCst)),
        )
    }

    fn control_pending(&self, release: bool) -> Result<(), Errno> {
        let mut gate = self.gate.lock();
        if !release && gate.sleepers != 0 {
            return Err(errno::EBUSY);
        }
        gate.released = release;
        drop(gate);
        if release {
            self.ready.wake_all();
        }
        Ok(())
    }

    fn wait_for_peer(&self) {
        let mut gate = self.gate.lock();
        if !gate.released {
            gate.sleepers += 1;
            self.pending.fetch_add(1, Ordering::SeqCst);
            drop(gate);
            self.ready.wait_until(|| self.gate.lock().released);
            self.gate.lock().sleepers -= 1;
        }
    }
}

fn node(id: u64) -> Node {
    Node {
        id,
        kind: if id <= 2 { Kind::Directory } else { Kind::File },
    }
}
const STREAM: u64 = 9;
const CONTROL: u64 = 10;
const SPECIAL: [(&[u8], u64); 9] = [
    (b"dynamic", 3),
    (b"errors", 5),
    (b"open-error", 6),
    (b"pending", 4),
    (b"pending-control", 8),
    (b"stats", 7),
    (b"stream", STREAM),
    (b"stream-control", CONTROL),
    (b"sub", 2),
];

pub(super) struct TestFile(Arc<Inode<TestFs>>);

impl Drop for TestFile {
    fn drop(&mut self) {
        let fs = self.0.backend();
        fs.live.fetch_sub(1, Ordering::Relaxed);
        fs.closes.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Delays {
    deferred: bool,
    capture: bool,
    seek: bool,
}

fn entry(node: Node, name: &[u8]) -> Child<Delays> {
    Child {
        node,
        name: name.to_vec(),
        data: Delays {
            deferred: name.starts_with(b"deferred-"),
            capture: name == b"deferred-exec",
            seek: name == b"deferred-record",
        },
    }
}

impl TestFs {
    fn delay(&self, stage: Option<usize>) {
        if let Some(stage) = stage {
            self.deferred[stage].fetch_add(1, Ordering::SeqCst);
        }
        #[cfg(not(test))]
        crate::sched::msleep(10);
        if let Some(stage) = stage {
            self.resumed[stage].fetch_add(1, Ordering::SeqCst);
        }
    }

    fn metadata(&self, node: Node) -> Result<Stat, Errno> {
        if node.id < 16 {
            return Ok(Stat::generated(node, 0));
        }
        self.store.with(|store| {
            let file = store
                .files
                .get((node.id - 16) as usize)
                .ok_or(errno::ENOENT)?;
            let mut stat = Stat::generated(node, file.data.len() as u64);
            stat.attrs = file.attrs;
            stat.rdev = file.rdev;
            Ok(stat)
        })
    }

    fn insert(
        &self,
        parent: u64,
        name: &[u8],
        kind: Kind,
        permissions: u32,
        contents: &[u8],
        rdev: Option<DeviceId>,
    ) -> Result<Node, Errno> {
        self.store.with(|store| {
            store.files.try_reserve(1).map_err(|_| errno::ENOMEM)?;
            let node = Node {
                id: 16 + store.files.len() as u64,
                kind,
            };
            let mut data = Vec::new();
            let capacity = if kind == Kind::File {
                IO_CAPACITY
            } else {
                contents.len()
            };
            data.try_reserve_exact(capacity)
                .map_err(|_| errno::ENOMEM)?;
            data.extend_from_slice(contents);
            store.files.push(File {
                node,
                attrs: Attributes::synthetic(permissions),
                rdev,
                parent,
                name: name.to_vec(),
                data,
            });
            Ok(node)
        })
    }
}

impl Backend for TestFs {
    type InodeData = Delays;
    type Open = TestFile;

    fn readonly(&self) -> bool {
        false
    }

    fn prepare_unmount(&self) -> Result<(), Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        if self.fail_unmount.swap(false, Ordering::Relaxed) {
            return Err(errno::EIO);
        }
        Ok(())
    }

    fn root(&self) -> (Node, Delays) {
        (node(1), Delays::default())
    }

    fn lookup(&self, parent: &Inode<Self>, name: &[u8]) -> Result<Child<Delays>, Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        if parent.node.id == 1
            && let Some((_, id)) = SPECIAL.iter().find(|(n, _)| *n == name)
        {
            return Ok(entry(node(*id), name));
        }
        self.store.with(|store| {
            let file = store
                .files
                .iter()
                .find(|f| f.parent == parent.node.id && f.name == name)
                .ok_or(errno::ENOENT)?;
            Ok(entry(file.node, name))
        })
    }

    fn create(
        &self,
        parent: &Inode<Self>,
        _: &Dentry,
        name: &[u8],
        mode: u32,
    ) -> Result<Child<Delays>, Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        let child = entry(
            self.insert(parent.node.id, name, Kind::File, mode, &[], None)?,
            name,
        );
        self.creates.fetch_add(1, Ordering::Relaxed);
        if child.data.deferred {
            self.delay(Some(0));
        }
        Ok(child)
    }

    fn mkdir(&self, parent: &Inode<Self>, _: &Dentry, name: &[u8], mode: u32) -> Result<(), Errno> {
        if self.exists(parent, name)? {
            return Err(errno::EEXIST);
        }
        self.insert(parent.node.id, name, Kind::Directory, mode, &[], None)?;
        Ok(())
    }

    fn check_search(&self, directory: &Inode<Self>) -> Result<(), Errno> {
        self.metadata(directory.node)?.check_access(1)
    }

    fn symlink(&self, parent: &Inode<Self>, name: &[u8], target: &[u8]) -> Result<(), Errno> {
        self.insert(parent.node.id, name, Kind::Symlink, 0o777, target, None)?;
        Ok(())
    }

    fn readlink(&self, inode: &Inode<Self>) -> Result<Vec<u8>, Errno> {
        self.store.with(|store| {
            let file = store
                .files
                .get((inode.node.id - 16) as usize)
                .ok_or(errno::EIO)?;
            let mut target = Vec::new();
            target
                .try_reserve_exact(file.data.len())
                .map_err(|_| errno::ENOMEM)?;
            target.extend_from_slice(&file.data);
            Ok(target)
        })
    }

    fn mknod(
        &self,
        parent: &Inode<Self>,
        name: &[u8],
        kind: DeviceKind,
        id: DeviceId,
        mode: u32,
    ) -> Result<(), Errno> {
        self.insert(
            parent.node.id,
            name,
            Kind::Device(kind),
            mode,
            &[],
            Some(id),
        )?;
        Ok(())
    }

    fn remove(
        &self,
        _: &Inode<Self>,
        _: &Dentry,
        _: &[u8],
        target: &Inode<Self>,
    ) -> Result<(), Errno> {
        self.store.with(|store| store.detach(target.node))
    }

    fn rename(
        &self,
        source: &Inode<Self>,
        _: (&Dentry, &[u8]),
        parent: &Inode<Self>,
        (_, name): (&Dentry, &[u8]),
        target: Option<&Inode<Self>>,
    ) -> Result<Vec<u8>, Errno> {
        let stored = name.to_vec();
        let binding = name.to_vec();
        self.store.with(|store| {
            let index = store.mutable_index(source.node)?;
            if let Some(target) = target {
                store.detach(target.node)?;
            }
            let file = &mut store.files[index];
            file.parent = parent.node.id;
            file.name = stored;
            Ok(binding)
        })
    }

    fn open(
        &self,
        inode: Arc<Inode<Self>>,
        _: &Dentry,
        flags: OpenFlags,
    ) -> Result<TestFile, Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        // Only devfs can supply a live device. Matching its rdev is not enough.
        match inode.node.kind {
            Kind::Device(_) => return Err(errno::ENOTSUP),
            Kind::Symlink => return Err(errno::ELOOP),
            _ => {}
        }
        self.opens.fetch_add(1, Ordering::Relaxed);
        self.live.fetch_add(1, Ordering::Relaxed);
        let id = inode.node.id;
        let file = TestFile(inode);
        if id == 6 {
            return Err(errno::EIO);
        }
        if id == STREAM {
            self.stream.open(flags.nonblock)?;
        }
        if flags.write && id < 16 && !matches!(id, 5 | 8 | STREAM | CONTROL) {
            return Err(errno::EROFS);
        }
        if id >= 16 && file.0.node.kind == Kind::File {
            self.store.with(|store| {
                let data = &mut store.files[(id - 16) as usize].data;
                data.try_reserve_exact(IO_CAPACITY.saturating_sub(data.len()))
                    .map_err(|_| errno::ENOMEM)
            })?;
        }
        if file.0.data.deferred {
            self.delay(Some(1));
        }
        Ok(file)
    }

    fn setattr(&self, inode: &Inode<Self>, change: SetAttr) -> Result<(), Errno> {
        let index = inode.node.id.checked_sub(16).ok_or(errno::ENOTSUP)?;
        self.store.with(|store| {
            let file = store.files.get_mut(index as usize).ok_or(errno::ENOENT)?;
            file.attrs = file.attrs.changed(change)?;
            Ok(())
        })
    }

    fn stat(&self, inode: &Inode<Self>) -> Result<Stat, Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        let stat = self.metadata(inode.node)?;
        if inode.data.capture {
            self.delay(None);
        }
        Ok(stat)
    }
}

impl FileOps for TestFile {
    fn readiness(&self) -> Option<Arc<dyn super::poll::Readiness>> {
        (self.0.node.id == STREAM)
            .then(|| self.0.backend().stream.clone() as Arc<dyn super::poll::Readiness>)
    }

    fn consumes_input(&self) -> bool {
        self.0.node.id == STREAM
    }

    fn try_read(&mut self, _: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        self.0.backend().stream.read(out, true)
    }

    fn try_write(&mut self, _: u64, _: bool, bytes: &[u8]) -> Result<Progress, Errno> {
        self.0.backend().stream.write(bytes, true)
    }

    fn read(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        let fs = self.0.backend();
        let id = self.0.node.id;
        if id == STREAM {
            return fs.stream.read(out, false);
        }
        if id == 4 {
            fs.wait_for_peer();
        }
        let progress = fs.store.with(|store| {
            if id == 5 {
                return Err(errno::EIO);
            }
            if id == 8 {
                return Err(errno::ENOTSUP);
            }
            if self.0.node.kind == Kind::Directory {
                return Err(errno::EISDIR);
            }
            let mut generated = Generated {
                bytes: [0; 512],
                length: 0,
            };
            match id {
                3 => writeln!(generated, "dynamic:{}", fs.label).map_err(|_| errno::EIO)?,
                4 => writeln!(generated, "pending:{}", fs.label).map_err(|_| errno::EIO)?,
                7 => {
                    let opens = fs.opens.load(Ordering::Relaxed);
                    let closes = fs.closes.load(Ordering::Relaxed);
                    let live = fs.live.load(Ordering::Relaxed);
                    let pending = fs.pending.load(Ordering::SeqCst);
                    let completed = fs.completed.load(Ordering::SeqCst);
                    let d = fs.deferred.each_ref().map(|c| c.load(Ordering::SeqCst));
                    let r = fs.resumed.each_ref().map(|c| c.load(Ordering::SeqCst));
                    writeln!(
                        generated,
                        "opens={opens} closes={closes} live={live} pending={pending} \
                         completed={completed} dc={} do={} dt={} dw={} rc={} ro={} rt={} rw={}",
                        d[0], d[1], d[2], d[3], r[0], r[1], r[2], r[3]
                    )
                    .map_err(|_| errno::EIO)?;
                }
                _ => {}
            }
            let bytes = if matches!(id, 3 | 4 | 7) {
                &generated.bytes[..generated.length]
            } else {
                &store
                    .files
                    .get(id.checked_sub(16).ok_or(errno::ENOENT)? as usize)
                    .ok_or(errno::ENOENT)?
                    .data
            };
            let start = usize::try_from(offset)
                .unwrap_or(usize::MAX)
                .min(bytes.len());
            let count = out.len().min(bytes.len() - start);
            out[..count].copy_from_slice(&bytes[start..start + count]);
            if id == 4 {
                fs.completed.fetch_add(1, Ordering::SeqCst);
            }
            Ok(Progress {
                count,
                next: offset.checked_add(count as u64).ok_or(errno::EOVERFLOW)?,
            })
        })?;
        if self.0.data.capture {
            fs.delay(None);
        }
        Ok(progress)
    }
    fn write(&mut self, offset: u64, append: bool, bytes: &[u8]) -> Result<Progress, Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        let fs = self.0.backend();
        let id = self.0.node.id;
        if id == STREAM {
            return fs.stream.write(bytes, false);
        }
        if id == CONTROL {
            return fs.stream.control(bytes);
        }
        if id == 8 {
            #[cfg(feature = "qemu-test-vfs")]
            if bytes == b"tty" {
                if !crate::console::reader_blocked_for_test() {
                    return Err(errno::EAGAIN);
                }
                return Ok(Progress {
                    count: bytes.len(),
                    next: offset
                        .checked_add(bytes.len() as u64)
                        .ok_or(errno::EOVERFLOW)?,
                });
            }
            // The supervisor's final case has joined its workers at this point.
            #[cfg(all(feature = "qemu-test-vfs", not(test)))]
            if bytes == b"stack" {
                if !crate::sched::stack_margin_for_test() {
                    return Err(errno::EOVERFLOW);
                }
                return Ok(Progress {
                    count: 5,
                    next: offset.checked_add(5).ok_or(errno::EOVERFLOW)?,
                });
            }
            let release = match bytes {
                b"0" => false,
                b"1" => true,
                _ => return Err(errno::EINVAL),
            };
            let next = offset.checked_add(1).ok_or(errno::EOVERFLOW)?;
            fs.control_pending(release)?;
            return Ok(Progress { count: 1, next });
        }
        if id == 4 {
            fs.wait_for_peer();
        }
        let progress = fs.store.with(|store| {
            if id == 5 {
                return Err(errno::EIO);
            }
            let file = store
                .files
                .get_mut(id.checked_sub(16).ok_or(errno::EROFS)? as usize)
                .ok_or(errno::ENOENT)?;
            let start = if append {
                file.data.len()
            } else {
                usize::try_from(offset).map_err(|_| errno::EOVERFLOW)?
            };
            let end = start.checked_add(bytes.len()).ok_or(errno::EOVERFLOW)?;
            if end > file.data.capacity() {
                assert!(end > IO_CAPACITY);
                file.data
                    .try_reserve(end - file.data.len())
                    .map_err(|_| errno::ENOMEM)?;
            }
            if end > file.data.len() {
                file.data.resize(end, 0);
            }
            file.data[start..end].copy_from_slice(bytes);
            Ok(Progress {
                count: bytes.len(),
                next: end as u64,
            })
        })?;
        if self.0.data.deferred {
            fs.delay(Some(3));
        }
        Ok(progress)
    }

    fn truncate(&mut self, size: u64) -> Result<(), Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        let fs = self.0.backend();
        let id = self.0.node.id;
        fs.store.with(|store| {
            let file = store
                .files
                .get_mut(id.checked_sub(16).ok_or(errno::EROFS)? as usize)
                .ok_or(errno::ENOENT)?;
            let size = usize::try_from(size).map_err(|_| errno::EOVERFLOW)?;
            if size > file.data.len() {
                file.data
                    .try_reserve(size - file.data.len())
                    .map_err(|_| errno::ENOMEM)?;
            }
            file.data.resize(size, 0);
            Ok::<_, Errno>(())
        })?;
        if self.0.data.deferred {
            fs.delay(Some(2));
        }
        Ok(())
    }

    fn readdir(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        let id = self.0.node.id;
        self.0.backend().store.with(|store| {
            let special = SPECIAL
                .iter()
                .filter(|_| id == 1)
                .map(|(name, n)| (*name, node(*n)));
            let files = store
                .files
                .iter()
                .filter(|file| file.parent == id)
                .map(|file| (file.name.as_slice(), file.node));
            super::dirent::batch(out, offset, special.chain(files), Ok)
        })
    }

    fn seek(&mut self, current: u64, displacement: i64, whence: u8) -> Result<u64, Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        let fs = self.0.backend();
        let next = seek_position(
            current,
            fs.metadata(self.0.node)?.size,
            displacement,
            whence,
        )?;
        if self.0.data.seek {
            fs.delay(None);
        }
        Ok(next)
    }
    fn sync(&mut self) -> Result<(), Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        if self.0.node.id == 5 {
            Err(errno::EIO)
        } else {
            Ok(())
        }
    }
}

/// Register synthetic devices and mount the opt-in filesystem instances.
/// # Arguments
/// * `namespace` - Exclusively owned boot namespace, not yet published.
/// # Returns
/// Success after publishing all fixtures; allocates in the init task.
/// # Errors
/// Registration, mount or path errors, including missing fixture directories.
#[cfg(feature = "qemu-test-vfs")]
pub(crate) fn install(namespace: &mut Namespace) -> Result<(), Errno> {
    devices::install()?;
    proc::install()?;
    namespace.mount(b"/.__genrt_test__/mount-a", Arc::new(TestFs::new("a")))?;
    let b = Arc::new(TestFs::new("b"));
    b.fail_unmount.store(true, Ordering::Relaxed);
    namespace.mount_device(
        b"/.__genrt_test__/mount-b",
        b,
        b"test-b".to_vec(),
        b"testfs",
    )
}
