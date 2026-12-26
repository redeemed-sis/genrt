//! Flat namespace over the device registry. The VFS owns all live inodes,
//! bindings and offsets. Device I/O borrows the OFD buffer directly.

use super::{
    backend::{Attributes, Backend, Child, FileOps, Kind, Node, OpenFlags, Progress, Stat},
    dirent,
    inode::{Dentry, Inode},
};
use crate::{
    device::{Access, DeviceFile, Registration, Registry},
    errno::{self, Errno},
};
use alloc::{boxed::Box, sync::Arc};

pub(super) struct DevFs(pub(super) Arc<Registry>);

const ROOT: Node = Node {
    id: 1,
    kind: Kind::Directory,
};

// The registry only appends, so neither existing inode numbers nor directory
// cookies change when the next device appears.
fn node(index: usize, entry: &Registration) -> Node {
    Node {
        id: index as u64 + 2,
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
        if parent.node != ROOT {
            return Err(errno::ENOTDIR);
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

    fn stat(&self, inode: &Inode<Self>) -> Result<Stat, Errno> {
        let entry = inode.data.as_deref();
        Ok(Stat {
            node: inode.node,
            rdev: entry.map(|e| e.id),
            size: 0,
            blocks: 0,
            block_size: 1,
            attrs: Attributes::synthetic(entry.map_or(0o555, |e| permissions(e.access))),
            // Only the directory is read-only. Devices enforce their own modes.
            readonly: entry.is_none(),
        })
    }

    fn open(&self, inode: Arc<Inode<Self>>, _: &Dentry, flags: OpenFlags) -> Result<Open, Errno> {
        let Some(entry) = &inode.data else {
            return Ok(Open::Directory(self.0.clone()));
        };
        if flags.truncate {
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
        entry.driver.clone().open(access).map(Open::Device)
    }
}

pub(super) enum Open {
    Directory(Arc<Registry>),
    Device(Box<dyn DeviceFile>),
}

impl Open {
    fn device(&mut self) -> Result<&mut dyn DeviceFile, Errno> {
        match self {
            Self::Device(session) => Ok(session.as_mut()),
            Self::Directory(_) => Err(errno::EISDIR),
        }
    }
}

fn progress(offset: u64, count: usize) -> Result<Progress, Errno> {
    let next = offset.checked_add(count as u64).ok_or(errno::EOVERFLOW)?;
    Ok(Progress { count, next })
}

impl FileOps for Open {
    fn readdir(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        let Self::Directory(registry) = self else {
            return Err(errno::ENOTDIR);
        };
        registry.with_entries(|entries| {
            dirent::batch(
                out,
                offset,
                entries
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.name.as_bytes(), node(i, e))),
                Ok,
            )
        })
    }

    fn read(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        progress(offset, self.device()?.read(offset, out)?)
    }

    fn write(&mut self, offset: u64, _: bool, bytes: &[u8]) -> Result<Progress, Errno> {
        // Devices have no regular-file EOF to append to.
        progress(offset, self.device()?.write(offset, bytes)?)
    }

    fn seek(&mut self, current: u64, displacement: i64, whence: u8) -> Result<u64, Errno> {
        self.device()?.seek(current, displacement, whence)
    }

    fn sync(&mut self) -> Result<(), Errno> {
        match self {
            Self::Directory(_) => Ok(()),
            Self::Device(session) => session.sync(),
        }
    }
}
