//! Feature-only fixture. Suspend after observable effects to test exactly-once calls.
use super::backend::*;
use super::slot::Slot;
#[cfg(feature = "qemu-test-vfs")]
use super::vfs::Namespace;
use crate::{
    errno::{self, Errno},
    sync::{SpinLock, WaitQueue},
};
#[cfg(feature = "qemu-test-vfs")]
use alloc::sync::Arc;
use alloc::{boxed::Box, format, vec, vec::Vec};
use core::{
    any::Any,
    fmt::{self, Write},
    sync::atomic::{AtomicUsize, Ordering},
};

struct File {
    parent: u64,
    name: Vec<u8>,
    data: Vec<u8>,
}
struct Store {
    files: Vec<File>,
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
    unsafe extern "C" {
        fn arch_irq_state_allows_preemption(saved: u64) -> bool;
    }
    let guard = crate::sync::LocalIrqGuard::save_and_disable();
    // SAFETY: classify the opaque state returned by the paired architecture
    // IRQ hook; no architecture register encoding is interpreted here.
    let enabled = unsafe { arch_irq_state_allows_preemption(guard.saved_state()) };
    drop(guard);
    assert!(enabled, "testfs: backend callback entered IRQ-masked");
    assert!(
        !crate::sync::preempt::is_disabled(),
        "testfs: preemption disabled in blocking callback"
    );
}

/// Independently owned writable fixture instance with generated files and delay.
pub(crate) struct TestFs {
    label: &'static str,
    store: Slot<Store>,
    gate: SpinLock<Gate>,
    ready: WaitQueue,
    opens: AtomicUsize,
    closes: AtomicUsize,
    live: AtomicUsize,
    creates: AtomicUsize,
    pending: AtomicUsize,
    completed: AtomicUsize,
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
            opens: AtomicUsize::new(0),
            closes: AtomicUsize::new(0),
            live: AtomicUsize::new(0),
            creates: AtomicUsize::new(0),
            pending: AtomicUsize::new(0),
            completed: AtomicUsize::new(0),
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
const SPECIAL: [(&[u8], u64); 7] = [
    (b"sub", 2),
    (b"dynamic", 3),
    (b"pending", 4),
    (b"pending-control", 8),
    (b"errors", 5),
    (b"open-error", 6),
    (b"stats", 7),
];

impl Backend for TestFs {
    fn root(&self) -> Node {
        node(1)
    }

    fn execute(&self, target: Node, request: &mut Request) -> Result<Reply, Errno> {
        #[cfg(not(test))]
        assert_task_callback();
        if target.id == 8
            && let Operation::Write { offset, .. } = request.operation
        {
            // The supervisor's final case has joined its workers at this point.
            #[cfg(all(feature = "qemu-test-vfs", not(test)))]
            if request.buffer == b"stack" {
                if !crate::sched::stack_margin_for_test() {
                    return Err(errno::EOVERFLOW);
                }
                return Ok(Reply::Io {
                    count: 5,
                    next: offset.checked_add(5).ok_or(errno::EOVERFLOW)?,
                });
            }
            let release = match request.buffer.as_slice() {
                b"0" => false,
                b"1" => true,
                _ => return Err(errno::EINVAL),
            };
            let next = offset.checked_add(1).ok_or(errno::EOVERFLOW)?;
            self.control_pending(release)?;
            return Ok(Reply::Io { count: 1, next });
        }
        if target.id == 4
            && matches!(
                request.operation,
                Operation::Read { .. } | Operation::Write { .. }
            )
        {
            self.wait_for_peer();
        }
        let mut store = self.store.take();
        let id = target.id;
        let deferred_name = match &request.operation {
            Operation::Create(name) | Operation::CreateExclusive(name) => {
                name.starts_with(b"deferred-")
            }
            _ => id
                .checked_sub(16)
                .and_then(|i| store.files.get(i as usize))
                .is_some_and(|f| f.name.starts_with(b"deferred-")),
        };
        let stage = if deferred_name {
            match request.operation {
                Operation::Create(_) | Operation::CreateExclusive(_) => Some(0),
                Operation::Open(_) => Some(1),
                Operation::Truncate { .. } => Some(2),
                Operation::Write { .. } => Some(3),
                _ => None,
            }
        } else {
            None
        };
        // The executable fixture suspends each capture boundary, not only Open.
        let deferred_capture =
            matches!(request.operation, Operation::Stat | Operation::Read { .. })
                && id
                    .checked_sub(16)
                    .and_then(|i| store.files.get(i as usize))
                    .is_some_and(|file| file.name == b"deferred-exec");
        let deferred_seek = matches!(request.operation, Operation::Seek { .. })
            && id
                .checked_sub(16)
                .and_then(|i| store.files.get(i as usize))
                .is_some_and(|file| file.name == b"deferred-record");

        let result = (|| match &request.operation {
            Operation::Mkdir(_) | Operation::Remove { .. } => Err(errno::ENOTSUP),
            Operation::Lookup(name)
            | Operation::Create(name)
            | Operation::CreateExclusive(name) => {
                let existing = |id| {
                    if matches!(request.operation, Operation::CreateExclusive(_)) {
                        Err(errno::EEXIST)
                    } else {
                        Ok(Reply::Node(node(id)))
                    }
                };
                if target.kind != Kind::Directory {
                    return Err(errno::ENOTDIR);
                }
                if id == 1
                    && let Some((_, id)) = SPECIAL.iter().find(|(n, _)| *n == name)
                {
                    return existing(*id);
                }
                if let Some(i) = store
                    .files
                    .iter()
                    .position(|f| f.parent == id && f.name == *name)
                {
                    return existing(16 + i as u64);
                }
                if matches!(request.operation, Operation::Lookup(_)) {
                    return Err(errno::ENOENT);
                }
                if name.is_empty() || name.contains(&b'/') || name.contains(&0) {
                    return Err(errno::EINVAL);
                }
                if name.len() > NAME_MAX {
                    return Err(errno::ENAMETOOLONG);
                }
                store.files.try_reserve(1).map_err(|_| errno::ENOMEM)?;
                let index = store.files.len();
                let mut data = Vec::new();
                data.try_reserve_exact(IO_CAPACITY)
                    .map_err(|_| errno::ENOMEM)?;
                store.files.push(File {
                    parent: id,
                    name: name.clone(),
                    data,
                });
                self.creates.fetch_add(1, Ordering::Relaxed);
                Ok(Reply::Node(node(16 + index as u64)))
            }
            Operation::Open(flags) => {
                self.opens.fetch_add(1, Ordering::Relaxed);
                self.live.fetch_add(1, Ordering::Relaxed);
                request.open = Some(Box::new(()));
                if let Some(file) = id
                    .checked_sub(16)
                    .and_then(|i| store.files.get_mut(i as usize))
                    && file.data.capacity() < IO_CAPACITY
                {
                    file.data
                        .try_reserve_exact(IO_CAPACITY - file.data.len())
                        .map_err(|_| errno::ENOMEM)?;
                }
                if id == 6 {
                    return Err(errno::EIO);
                }
                if flags.write && id < 16 && !matches!(id, 5 | 8) {
                    return Err(errno::EROFS);
                }
                Ok(Reply::Done)
            }
            Operation::Read { offset, limit } => {
                if id == 5 {
                    return Err(errno::EIO);
                }
                if id == 8 {
                    return Err(errno::ENOTSUP);
                }
                if target.kind == Kind::Directory {
                    return Err(errno::EISDIR);
                }
                let mut generated = Generated {
                    bytes: [0; 512],
                    length: 0,
                };
                match id {
                    3 => writeln!(generated, "dynamic:{}", self.label).map_err(|_| errno::EIO)?,
                    4 => writeln!(generated, "pending:{}", self.label).map_err(|_| errno::EIO)?,
                    7 => {
                        let opens = self.opens.load(Ordering::Relaxed);
                        let closes = self.closes.load(Ordering::Relaxed);
                        let live = self.live.load(Ordering::Relaxed);
                        let pending = self.pending.load(Ordering::SeqCst);
                        let completed = self.completed.load(Ordering::SeqCst);
                        let d = self.deferred.each_ref().map(|c| c.load(Ordering::SeqCst));
                        let r = self.resumed.each_ref().map(|c| c.load(Ordering::SeqCst));
                        writeln!(generated, "opens={opens} closes={closes} live={live} pending={pending} completed={completed} dc={} do={} dt={} dw={} rc={} ro={} rt={} rw={}", d[0], d[1], d[2], d[3], r[0], r[1], r[2], r[3]).map_err(|_| errno::EIO)?;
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
                let start = usize::try_from(*offset)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                let count = (*limit).min(request.buffer.len()).min(bytes.len() - start);
                request.buffer[..count].copy_from_slice(&bytes[start..start + count]);
                if id == 4 {
                    self.completed.fetch_add(1, Ordering::SeqCst);
                }
                Ok(Reply::Io {
                    count,
                    next: offset.checked_add(count as u64).ok_or(errno::EOVERFLOW)?,
                })
            }
            Operation::Write { offset, append } => {
                if id == 5 {
                    return Err(errno::EIO);
                }
                let file = store
                    .files
                    .get_mut(id.checked_sub(16).ok_or(errno::EROFS)? as usize)
                    .ok_or(errno::ENOENT)?;
                let start = if *append {
                    file.data.len()
                } else {
                    usize::try_from(*offset).map_err(|_| errno::EOVERFLOW)?
                };
                let end = start
                    .checked_add(request.buffer.len())
                    .ok_or(errno::EOVERFLOW)?;
                if end > file.data.capacity() {
                    assert!(end > IO_CAPACITY);
                    file.data
                        .try_reserve(end - file.data.len())
                        .map_err(|_| errno::ENOMEM)?;
                }
                if end > file.data.len() {
                    file.data.resize(end, 0);
                }
                file.data[start..end].copy_from_slice(&request.buffer);
                Ok(Reply::Io {
                    count: request.buffer.len(),
                    next: end as u64,
                })
            }
            Operation::Truncate { size } => {
                let file = store
                    .files
                    .get_mut(id.checked_sub(16).ok_or(errno::EROFS)? as usize)
                    .ok_or(errno::ENOENT)?;
                let size = usize::try_from(*size).map_err(|_| errno::EOVERFLOW)?;
                if size > file.data.len() {
                    file.data
                        .try_reserve(size - file.data.len())
                        .map_err(|_| errno::ENOMEM)?;
                }
                file.data.resize(size, 0);
                Ok(Reply::Done)
            }
            Operation::Readdir { offset } => {
                if target.kind != Kind::Directory {
                    return Err(errno::ENOTDIR);
                }
                let mut entries: Vec<DirEntry> = if id == 1 {
                    SPECIAL
                        .iter()
                        .map(|(name, id)| DirEntry {
                            name: name.to_vec(),
                            node: node(*id),
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                entries.extend(
                    store
                        .files
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| f.parent == id)
                        .map(|(i, f)| DirEntry {
                            name: f.name.clone(),
                            node: node(16 + i as u64),
                        }),
                );
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(Reply::Entry(
                    usize::try_from(*offset)
                        .ok()
                        .and_then(|i| entries.into_iter().nth(i)),
                ))
            }
            Operation::Stat | Operation::Seek { .. } => {
                let size = if id >= 16 {
                    store
                        .files
                        .get((id - 16) as usize)
                        .ok_or(errno::ENOENT)?
                        .data
                        .len() as u64
                } else {
                    0
                };
                if let Operation::Seek {
                    current,
                    displacement,
                    whence,
                } = request.operation
                {
                    seek_position(current, size, displacement, whence)
                } else {
                    Ok(Reply::Stat(Stat::generated(target, size)))
                }
            }
            Operation::Sync => {
                if id == 5 {
                    Err(errno::EIO)
                } else {
                    Ok(Reply::Done)
                }
            }
        })();

        self.store.put(store);
        if result.is_ok() && (stage.is_some() || deferred_capture || deferred_seek) {
            if let Some(stage) = stage {
                self.deferred[stage].fetch_add(1, Ordering::SeqCst);
            }
            // The completed reply stays on this thread's stack through a real switch.
            #[cfg(not(test))]
            crate::sched::msleep(10);
            if let Some(stage) = stage {
                self.resumed[stage].fetch_add(1, Ordering::SeqCst);
            }
        }
        result
    }

    fn close(&self, _node: Node, state: Option<Box<dyn Any + Send>>) {
        if state.is_some() {
            self.live.fetch_sub(1, Ordering::Relaxed);
            self.closes.fetch_add(1, Ordering::Relaxed);
        }
        drop(state);
    }
}

/// Install independent opt-in instances on archive-supplied existing directories.
/// # Arguments
/// * `namespace` - Exclusively owned boot namespace, not yet published.
/// # Returns
/// Success after pinning both fixtures; allocates during bootstrap only.
/// # Errors
/// Mount/path errors, including missing fixture directories.
#[cfg(feature = "qemu-test-vfs")]
pub(crate) fn install(namespace: &mut Namespace) -> Result<(), Errno> {
    namespace.mount(b"/.__genrt_test__/mount-a", Arc::new(TestFs::new("a")))?;
    namespace.mount(b"/.__genrt_test__/mount-b", Arc::new(TestFs::new("b")))
}
