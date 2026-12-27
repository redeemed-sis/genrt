//! Kernel-published files. Entries are immutable, with one monotonically
//! assigned identity per publication. Only the VFS interns inodes and names.
mod backend;
mod files;
mod seq;

use super::{
    backend::{Kind, NAME_MAX, Node, OpenFlags},
    vfs::{Location, Namespace},
};
use crate::{
    config::GENRT_PATH_MAX,
    errno::{self, Errno},
    sched::ThreadId,
    sync::{OncePublication, Slot},
};
use alloc::{boxed::Box, sync::Arc, vec::Vec};

pub use files::snapshot;
pub use seq::sequential;

/// Current generation-checked thread, not the descriptor's original opener.
/// None means no schedulable caller. Privileged providers must fail closed.
pub type Caller = Option<ThreadId>;

fn caller() -> Caller {
    crate::cpu::current_id().ok()?;
    crate::sched::current_thread_id()
}

/// Access policy for a generated file. Commands are never clipped or split.
#[derive(Clone, Copy)]
pub enum Mode {
    /// Readable report or binary source.
    ReadOnly,
    /// Write-only control, with a nonzero byte limit per command.
    Control { max_bytes: usize },
    /// A readable report. Commands do not advance the report cursor.
    ReadWrite { max_bytes: usize },
}

impl Mode {
    fn limit(self) -> Option<usize> {
        match self {
            Self::ReadOnly => None,
            Self::Control { max_bytes } | Self::ReadWrite { max_bytes } => Some(max_bytes),
        }
    }
}

/// One session per open description. Calls may sleep, never hold a spinlock,
/// and use leased VFS buffers. Do not retain slices or allocate per transfer.
/// Drop releases private state without blocking. Check authorization on each
/// sensitive operation, including after descriptor inheritance.
pub trait File: Send + 'static {
    /// Read at the committed offset in task context.
    /// # Arguments
    /// * `caller` - Current task identity.
    /// * `offset` - Byte position; the same position may be retried on copyout failure.
    /// * `out` - Kernel staging to fill without consuming the source.
    /// # Returns
    /// Bytes produced, or zero at EOF.
    /// # Errors
    /// Provider access or read errors; unsupported by default.
    fn read(&mut self, caller: Caller, offset: u64, out: &mut [u8]) -> Result<usize, Errno> {
        let _ = (caller, offset, out);
        Err(errno::ENOTSUP)
    }

    /// Validate and apply one whole, nonempty command in task context.
    /// # Arguments
    /// * `caller` - Current task identity.
    /// * `command` - Complete bounded input, never a prefix.
    /// # Returns
    /// Success only after committing the command exactly once.
    /// # Errors
    /// Reject unauthorized, malformed or incomplete commands before mutation.
    /// Read-only by default.
    fn write(&mut self, caller: Caller, command: &[u8]) -> Result<(), Errno> {
        let _ = (caller, command);
        Err(errno::EROFS)
    }

    /// Admit a reset to byte zero in task context.
    /// # Arguments
    /// * `caller` - Current task identity.
    /// # Returns
    /// Success for a rewindable source, without refreshing its snapshot.
    /// # Errors
    /// `ESPIPE` by default, or provider authorization errors.
    fn rewind(&mut self, caller: Caller) -> Result<(), Errno> {
        let _ = caller;
        Err(errno::ESPIPE)
    }
}

type Factory = dyn Fn(Caller) -> Result<Box<dyn File>, Errno> + Send + Sync;

struct Entry {
    node: Node,
    parent: u64,
    name: Box<str>,
    source: Option<(Mode, Box<Factory>)>,
}

struct Table {
    last_id: u64,
    entries: Vec<Arc<Entry>>,
}

struct ProcFs {
    root: Arc<Entry>,
    table: Slot<Table>,
}

/// A publication handle, not a pathname or a VFS pin on the child.
/// Dropping it leaves the entry published. Withdrawal is explicit.
#[derive(Clone)]
pub struct Registration {
    fs: Arc<ProcFs>,
    mount: Location,
    node: Node,
    path_len: usize,
}

static ROOT: OncePublication<Registration> = OncePublication::new();

/// Borrow the boot registry to add a provider or subtree.
/// # Returns
/// Published root, without allocation, locking or blocking.
/// # Errors
/// `ENOENT` before namespace initialization.
pub fn root() -> Result<&'static Registration, Errno> {
    ROOT.get().ok_or(errno::ENOENT)
}

fn task_context() -> Result<(), Errno> {
    #[cfg(not(test))]
    if !crate::sync::preempt::is_preemptible() {
        return Err(errno::EPERM);
    }
    Ok(())
}

impl Registration {
    /// Publish an empty child directory. May allocate and sleep in task context.
    /// # Arguments
    /// * `name` - One nonempty component other than dot or dot-dot.
    /// # Returns
    /// Stable handle for registering children or withdrawing the directory.
    /// # Errors
    /// Invalid or oversized name, stale or non-directory parent, duplicate
    /// name, invalid context, allocation failure or exhausted identity space.
    pub fn create_dir(&self, name: &str) -> Result<Self, Errno> {
        task_context()?;
        self.insert(name, None)
    }

    /// Publish a factory, without calling it. May allocate and sleep in task context.
    /// # Arguments
    /// * `name` - One nonempty component other than dot or dot-dot.
    /// * `mode` - Access directions and command bound.
    /// * `open` - Creates a session outside namespace and registry ownership.
    /// # Returns
    /// Stable handle to this exact publication.
    /// # Errors
    /// Invalid name or command bound, stale or non-directory parent, duplicate,
    /// oversized path, invalid context, allocation failure or ID overflow.
    pub fn register_file(
        &self,
        name: &str,
        mode: Mode,
        open: impl Fn(Caller) -> Result<Box<dyn File>, Errno> + Send + Sync + 'static,
    ) -> Result<Self, Errno> {
        task_context()?;
        if mode
            .limit()
            .is_some_and(|n| n == 0 || n > isize::MAX as usize)
        {
            return Err(errno::EINVAL);
        }
        self.insert(name, Some((mode, Box::new(open))))
    }

    fn insert(&self, name: &str, source: Option<(Mode, Box<Factory>)>) -> Result<Self, Errno> {
        if self.node.kind != Kind::Directory {
            return Err(errno::ENOTDIR);
        }
        if matches!(name, "" | "." | "..") || name.contains(['/', '\0']) {
            return Err(errno::EINVAL);
        }
        if name.len() > NAME_MAX || self.path_len + 1 + name.len() > GENRT_PATH_MAX {
            return Err(errno::ENAMETOOLONG);
        }
        let parent = self.node.id;
        let kind = if source.is_some() {
            Kind::File
        } else {
            Kind::Directory
        };
        // Keep the factory outside the lease on error, including destructor work.
        let mut source = source;
        let node = self.fs.table.with(|table| {
            if self.node != self.fs.root.node && !table.entries.iter().any(|e| e.node == self.node)
            {
                return Err(errno::ENOENT);
            }
            if table
                .entries
                .iter()
                .any(|e| e.parent == parent && e.name.as_ref() == name)
            {
                return Err(errno::EEXIST);
            }
            let id = table.last_id.checked_add(1).ok_or(errno::EOVERFLOW)?;
            table.entries.try_reserve(1).map_err(|_| errno::ENOMEM)?;
            let node = Node { id, kind };
            table.entries.push(Arc::new(Entry {
                node,
                parent,
                name: name.into(),
                source: source.take(),
            }));
            table.last_id = id;
            Ok(node)
        })?;
        Ok(Self {
            node,
            path_len: self.path_len + 1 + name.len(),
            ..self.clone()
        })
    }

    /// Withdraw this exact name in task context. May wait for topology and
    /// namespace access. Existing readers retain their original sessions.
    /// # Returns
    /// Success after both the table entry and VFS binding have been detached.
    /// # Errors
    /// `EPERM` outside task context, `EBUSY` for root or a pinned directory,
    /// `ENOTEMPTY` for children, `ENOENT` for an already withdrawn handle.
    pub fn unregister(&self) -> Result<(), Errno> {
        task_context()?;
        if self.node == self.fs.root.node {
            return Err(errno::EBUSY);
        }
        let mut retired = None;
        self.mount.withdraw(self.node, || {
            self.fs.table.with(|table| {
                let index = table
                    .entries
                    .iter()
                    .position(|e| e.node == self.node)
                    .ok_or(errno::ENOENT)?;
                if table.entries.iter().any(|e| e.parent == self.node.id) {
                    return Err(errno::ENOTEMPTY);
                }
                retired = Some(table.entries.remove(index));
                Ok(())
            })
        })
    }
}

pub(super) fn mount(ns: &mut Namespace) -> Result<Registration, Errno> {
    let node = Node {
        id: 1,
        kind: Kind::Directory,
    };
    let fs = Arc::new(ProcFs {
        root: Arc::new(Entry {
            node,
            parent: 0,
            name: "".into(),
            source: None,
        }),
        table: Slot::new(Table {
            last_id: node.id,
            entries: Vec::new(),
        }),
    });
    ns.mount_system(b"/proc", fs.clone(), b"procfs", b"proc")?;
    let mount = ns.resolve(ns.root(), b"/proc", OpenFlags::default())?;
    Ok(Registration {
        fs,
        node,
        mount,
        path_len: "/proc".len(),
    })
}

pub(super) fn initialize(ns: &mut Namespace) -> Result<(), Errno> {
    let root = mount(ns)?;
    files::install(&root)?;
    ROOT.publish(root).map_err(|_| errno::EBUSY)
}
