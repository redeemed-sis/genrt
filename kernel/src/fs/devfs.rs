//! Device registry and the empty shm mountpoint. The VFS owns all live inodes,
//! bindings and offsets. Device I/O borrows the OFD buffer directly.

use super::{
    backend::{
        Attributes, Backend, Child, FileOps, Kind, Node, OpenFlags, Progress, Stat, seek_position,
    },
    dirent,
    inode::{Dentry, Inode},
};
use crate::{
    block::{SECTOR_SIZE, view::BlockView},
    device::{Access, DeviceFile, Driver, Registration, Registry},
    errno::{self, Errno},
};
use alloc::{boxed::Box, sync::Arc};

pub(super) struct DevFs(pub(super) Arc<Registry>);

const ROOT: Node = Node {
    id: 1,
    kind: Kind::Directory,
};

const SHM: Node = Node {
    id: 2,
    kind: Kind::Directory,
};

// The registry only appends, so neither existing inode numbers nor directory
// cookies change when the next device appears.
fn node(index: usize, entry: &Registration) -> Node {
    Node {
        id: index as u64 + 3,
        kind: Kind::Device(entry.kind),
    }
}

fn permissions(access: Access) -> u32 {
    match access {
        Access::Read => 0o444,
        Access::Write => 0o222,
        Access::ReadWrite => 0o666,
    }
}

impl Backend for DevFs {
    type InodeData = Option<Arc<Registration>>;
    type Open = Open;

    fn root(&self) -> (Node, Self::InodeData) {
        (ROOT, None)
    }

    fn lookup(&self, parent: &Inode<Self>, name: &[u8]) -> Result<Child<Self::InodeData>, Errno> {
        if parent.node == SHM {
            return Err(errno::ENOENT);
        }
        if parent.node != ROOT {
            return Err(errno::ENOTDIR);
        }
        if name == b"shm" {
            return Ok(Child {
                node: SHM,
                name: name.to_vec(),
                data: None,
            });
        }
        let (index, entry) = self
            .0
            .with_entries(|entries| {
                entries
                    .iter()
                    .enumerate()
                    .find(|(_, e)| e.name.as_bytes() == name)
                    .map(|(index, entry)| (index, entry.clone()))
            })
            .ok_or(errno::ENOENT)?;
        Ok(Child {
            node: node(index, &entry),
            name: name.to_vec(),
            data: Some(entry),
        })
    }

    fn block_view(&self, inode: &Inode<Self>) -> Option<Arc<BlockView>> {
        match &inode.data.as_ref()?.driver {
            Driver::Storage(view) => Some(view.clone()),
            Driver::Device(_) => None,
        }
    }

    fn terminal<'a>(&self, inode: &'a Inode<Self>) -> Option<&'a crate::tty::Terminal> {
        match &inode.data.as_ref()?.driver {
            Driver::Device(driver) => driver.terminal(),
            Driver::Storage(_) => None,
        }
    }

    fn stat(&self, inode: &Inode<Self>) -> Result<Stat, Errno> {
        let entry = inode.data.as_deref();
        let storage = self.block_view(inode);
        Ok(Stat {
            node: inode.node,
            rdev: entry.map(|e| e.id),
            size: storage
                .as_ref()
                .map_or(0, |v| v.sectors * SECTOR_SIZE as u64),
            blocks: 0,
            block_size: if storage.is_some() {
                SECTOR_SIZE as u32
            } else {
                1
            },
            attrs: Attributes::synthetic(entry.map_or(0o555, |e| permissions(e.access))),
            // Only the directory is read-only. Devices enforce their own modes.
            readonly: entry.is_none(),
        })
    }

    fn open(&self, inode: Arc<Inode<Self>>, _: &Dentry, flags: OpenFlags) -> Result<Open, Errno> {
        let Some(entry) = &inode.data else {
            return Ok(Open::Directory(
                (inode.node == ROOT).then(|| self.0.clone()),
            ));
        };
        if flags.truncate && self.terminal(&inode).is_none() {
            return Err(errno::EINVAL);
        }
        let access = match (flags.read, flags.write) {
            (true, false) => Access::Read,
            (false, true) => Access::Write,
            (true, true) => Access::ReadWrite,
            (false, false) => return Err(errno::EINVAL),
        };
        if entry.access != Access::ReadWrite && entry.access != access {
            return Err(errno::EACCES);
        }
        match &entry.driver {
            Driver::Device(driver) => driver
                .clone()
                .open(access, flags.nonblock)
                .map(Open::Device),
            Driver::Storage(view) => Ok(Open::Storage(Raw(view.clone()))),
        }
    }
}

pub(super) struct Raw(Arc<BlockView>);

impl DeviceFile for Raw {
    fn read(&mut self, offset: u64, out: &mut [u8], _: bool) -> Result<usize, Errno> {
        self.0.read_at(offset, out).map_err(super::block_errno)
    }

    fn seek(&mut self, current: u64, displacement: i64, whence: u8) -> Result<u64, Errno> {
        seek_position(
            current,
            self.0.sectors * SECTOR_SIZE as u64,
            displacement,
            whence,
        )
    }
}

pub(super) enum Open {
    Directory(Option<Arc<Registry>>),
    Device(Box<dyn DeviceFile>),
    Storage(Raw),
}

impl Open {
    fn device(&mut self) -> Result<&mut dyn DeviceFile, Errno> {
        match self {
            Self::Device(session) => Ok(session.as_mut()),
            Self::Storage(raw) => Ok(raw),
            Self::Directory(_) => Err(errno::EISDIR),
        }
    }
}

fn progress(offset: u64, count: usize) -> Result<Progress, Errno> {
    let next = offset.checked_add(count as u64).ok_or(errno::EOVERFLOW)?;
    Ok(Progress { count, next })
}

impl FileOps for Open {
    fn private_owner(&self) -> Option<Arc<dyn crate::device::ImagePrivate>> {
        match self {
            Self::Device(session) => session.private_owner(),
            _ => None,
        }
    }

    fn staging_capacity(&self, flags: OpenFlags) -> usize {
        let mut size = super::backend::IO_CAPACITY;
        if let Self::Device(session) = self {
            for (enabled, write) in [(flags.read, false), (flags.write, true)] {
                if enabled && let Some(n) = session.transfer_limit(write) {
                    size = size.max(n);
                }
            }
        }
        size
    }

    fn readiness(&self) -> Option<Arc<dyn super::poll::Readiness>> {
        match self {
            Self::Device(session) => session.readiness(),
            _ => None,
        }
    }

    fn try_read(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        progress(offset, self.device()?.read(offset, out, true)?)
    }

    fn try_write(&mut self, offset: u64, _: bool, bytes: &[u8]) -> Result<Progress, Errno> {
        progress(offset, self.device()?.write(offset, bytes, true)?)
    }

    fn transfer_len(&self, offset: u64, write: bool, length: usize) -> Result<usize, Errno> {
        if let Self::Device(session) = self
            && let Some(n) = session.transfer_limit(write)
        {
            return Ok(length.min(n));
        }
        if let Self::Storage(raw) = self
            && !write
        {
            let capacity = raw.0.sectors * SECTOR_SIZE as u64;
            return Ok(length.min(capacity.saturating_sub(offset) as usize));
        }
        Ok(length)
    }

    fn consumes_input(&self) -> bool {
        matches!(self, Self::Device(_))
    }

    fn readdir(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        let Self::Directory(registry) = self else {
            return Err(errno::ENOTDIR);
        };
        let Some(registry) = registry else {
            return progress(offset, 0);
        };
        registry.with_entries(|entries| {
            dirent::batch(
                out,
                offset,
                core::iter::once((b"shm".as_slice(), SHM)).chain(
                    entries
                        .iter()
                        .enumerate()
                        .map(|(i, e)| (e.name.as_bytes(), node(i, e))),
                ),
                Ok,
            )
        })
    }

    fn read(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        progress(offset, self.device()?.read(offset, out, false)?)
    }

    fn write(&mut self, offset: u64, _: bool, bytes: &[u8]) -> Result<Progress, Errno> {
        // Devices have no regular-file EOF to append to.
        progress(offset, self.device()?.write(offset, bytes, false)?)
    }

    fn seek(&mut self, current: u64, displacement: i64, whence: u8) -> Result<u64, Errno> {
        self.device()?.seek(current, displacement, whence)
    }

    fn sync(&mut self) -> Result<(), Errno> {
        match self {
            Self::Directory(_) => Ok(()),
            Self::Device(session) => session.sync(),
            Self::Storage(raw) => raw.sync(),
        }
    }
}
