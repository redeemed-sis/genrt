//! VFS adapter. No registry access or namespace work on provider I/O.
use super::{Entry, File, Mode, ProcFs, caller};
use crate::{
    errno::{self, Errno},
    fs::{
        backend::{
            Attributes, Backend, Child, FileOps, IO_CAPACITY, Kind, Node, OpenFlags, Progress, Stat,
        },
        dirent,
        inode::{Dentry, Inode},
    },
};
use alloc::{boxed::Box, sync::Arc};

impl Mode {
    fn permissions(self) -> u32 {
        match self {
            Self::ReadOnly => 0o444,
            Self::Control { .. } => 0o200,
            Self::ReadWrite { .. } => 0o644,
        }
    }
}

impl Backend for ProcFs {
    type InodeData = Arc<Entry>;
    type Open = Open;

    fn root(&self) -> (Node, Self::InodeData) {
        (self.root.node, self.root.clone())
    }

    fn lookup(&self, parent: &Inode<Self>, name: &[u8]) -> Result<Child<Self::InodeData>, Errno> {
        if parent.node.kind != Kind::Directory {
            return Err(errno::ENOTDIR);
        }
        let data = self
            .table
            .with(|t| {
                t.entries
                    .iter()
                    .find(|e| e.parent == parent.node.id && e.name.as_bytes() == name)
                    .cloned()
            })
            .ok_or(errno::ENOENT)?;
        Ok(Child {
            node: data.node,
            name: name.to_vec(),
            data,
        })
    }

    fn stat(&self, inode: &Inode<Self>) -> Result<Stat, Errno> {
        let permissions = inode
            .data
            .source
            .as_ref()
            .map_or(0o555, |(m, _)| m.permissions());
        Ok(Stat {
            node: inode.node,
            rdev: None,
            size: 0,
            blocks: 0,
            block_size: IO_CAPACITY as u32,
            attrs: Attributes::synthetic(permissions),
            readonly: permissions & 0o222 == 0,
        })
    }

    fn open(&self, inode: Arc<Inode<Self>>, _: &Dentry, flags: OpenFlags) -> Result<Open, Errno> {
        if flags.truncate {
            return Err(errno::EROFS);
        }
        let Some((mode, factory)) = &inode.data.source else {
            return Ok(Open::Directory(inode));
        };
        if flags.read && matches!(mode, Mode::Control { .. }) {
            return Err(errno::EACCES);
        }
        if flags.write && mode.limit().is_none() {
            return Err(errno::EROFS);
        }
        Ok(Open::Session {
            file: factory(caller())?,
            mode: *mode,
        })
    }
}

pub(super) enum Open {
    Directory(Arc<Inode<ProcFs>>),
    Session { file: Box<dyn File>, mode: Mode },
}

impl FileOps for Open {
    fn readdir(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        let Self::Directory(dir) = self else {
            return Err(errno::ENOTDIR);
        };
        dir.backend().table.with(|table| {
            let entries = table
                .entries
                .iter()
                .filter(|e| e.parent == dir.node.id)
                .map(|e| (e.name.as_bytes(), e.node));
            dirent::batch(out, offset, entries, Ok)
        })
    }

    fn read(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        let Self::Session { file, .. } = self else {
            return Err(errno::EISDIR);
        };
        let count = file.read(caller(), offset, out)?;
        let next = offset.checked_add(count as u64).ok_or(errno::EOVERFLOW)?;
        Ok(Progress { count, next })
    }

    fn transfer_len(&self, _offset: u64, write: bool, length: usize) -> Result<usize, Errno> {
        if !write {
            return Ok(length.min(IO_CAPACITY));
        }
        let Self::Session { mode, .. } = self else {
            return Err(errno::EISDIR);
        };
        if length > mode.limit().ok_or(errno::EROFS)? {
            return Err(errno::E2BIG);
        }
        Ok(length)
    }

    fn write(&mut self, offset: u64, _: bool, bytes: &[u8]) -> Result<Progress, Errno> {
        let Self::Session { file, .. } = self else {
            return Err(errno::EISDIR);
        };
        // A command is not part of the readable byte stream.
        file.write(caller(), bytes)?;
        Ok(Progress {
            count: bytes.len(),
            next: offset,
        })
    }

    fn seek(&mut self, _: u64, displacement: i64, whence: u8) -> Result<u64, Errno> {
        let Self::Session { file, .. } = self else {
            return Err(errno::EISDIR);
        };
        if displacement != 0 || whence != 0 {
            return Err(errno::ESPIPE);
        }
        file.rewind(caller())?;
        Ok(0)
    }
}
