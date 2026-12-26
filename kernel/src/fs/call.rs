//! Blocking file syscalls. The caller's kernel stack owns all work until return.
use super::{
    backend::{Kind, NAME_MAX, OpenFlags, Operation, Reply},
    fd::open,
    io::{Descriptor, IoTransaction},
    mounts::mount,
    read::read_file,
    vfs::{MutationKind, namespace},
};
use crate::{
    arch::{ActiveContext, SyscallRequest},
    console,
    errno::{self, Errno},
    memory::user,
    process,
    sync::preempt::PreemptGuard,
    syscall::*,
};
use alloc::{sync::Arc, vec::Vec};

const DIRENT_BUFFER_BYTES: usize = (19 + NAME_MAX + 1).next_multiple_of(8);

mod metadata;
#[cfg(test)]
mod tests;

fn flags(raw: usize) -> Result<OpenFlags, Errno> {
    const O_CREAT: usize = 0o100;
    const O_EXCL: usize = 0o200;
    const ALLOWED: usize = 3 | O_CREAT | O_EXCL | 0o1000 | 0o2000 | 0o200000;
    if raw & !ALLOWED != 0 || raw & 3 == 3 || raw & O_EXCL != 0 && raw & O_CREAT == 0 {
        return Err(errno::EINVAL);
    }
    Ok(OpenFlags {
        read: raw & 3 != 1,
        write: raw & 3 != 0,
        create: raw & O_CREAT != 0,
        exclusive: raw & O_EXCL != 0,
        truncate: raw & 0o1000 != 0,
        append: raw & 0o2000 != 0,
        directory: raw & 0o200000 != 0,
    })
}

// User mappings are borrowed only during each copy, never during a wait.
fn copy_path(ptr: usize) -> Result<Vec<u8>, Errno> {
    let _copy = PreemptGuard::enter();
    user::copy_path_cstr_from_user(ptr).map_err(path_copy_errno)
}

/// Execute on the preemptible syscall stack, keeping the original EL0 frame.
fn execute(context: &mut ActiveContext<'_>, request: SyscallRequest) -> Result<usize, Errno> {
    match request.number() {
        SYS_FSTAT | SYS_FSTATAT | SYS_FACCESSAT => metadata::query(request),
        SYS_UART_RAW_OPEN => {
            process::current_next_fd()?;
            let endpoint = console::open_raw(request.arg(0), request.arg(1), request.arg(2))?;
            process::install_current_fd(&mut Some(endpoint))
        }
        SYS_MKDIR | SYS_UNLINK | SYS_RMDIR => {
            let path = copy_path(request.arg(0))?;
            let operation = match request.number() {
                SYS_MKDIR => MutationKind::Mkdir,
                SYS_UNLINK => MutationKind::Unlink,
                _ => MutationKind::Rmdir,
            };

            namespace()?.mutate(process::current_cwd_dir()?, &path, operation)?;
            Ok(0)
        }
        SYS_MOUNT => {
            if request.arg(3) > 1 || request.arg(4) != 0 {
                return Err(errno::EINVAL);
            }
            let source = copy_path(request.arg(0))?;
            let target = copy_path(request.arg(1))?;
            let fstype = copy_path(request.arg(2))?;

            mount(
                namespace()?,
                &source,
                &target,
                &fstype,
                request.arg(3),
                request.arg(4),
            )?;
            Ok(0)
        }
        SYS_OPEN | SYS_CHDIR | SYS_EXECVE => {
            let open_flags = if request.number() == SYS_OPEN {
                let flags = flags(request.arg(1))?;
                // One user thread owns this table, so this slot stays free over
                // waits. No backend side effect may precede this capacity check.
                process::current_next_fd()?;
                Some(flags)
            } else {
                None
            };
            let path = copy_path(request.arg(0))?;
            let cwd = process::current_cwd_dir()?;

            if let Some(flags) = open_flags {
                let description = open(namespace()?, cwd, &path, flags)?;
                process::install_current_fd(&mut Some(Arc::new(Descriptor::Vfs(description))))
            } else if request.number() == SYS_CHDIR {
                let location = namespace()?.resolve(cwd, &path, OpenFlags::default())?;
                process::set_current_cwd(location)?;
                Ok(0)
            } else {
                let file = open(
                    namespace()?,
                    cwd,
                    &path,
                    OpenFlags {
                        read: true,
                        ..OpenFlags::default()
                    },
                )?;
                if file.location().node().kind == Kind::Directory {
                    return Err(errno::EACCES);
                }
                let args = {
                    let _copy = PreemptGuard::enter();
                    process::copy_exec_args_from_user(
                        file.location().path(),
                        request.arg(1),
                        request.arg(2),
                    )?
                };
                let image = read_file(&file)?;
                process::execve_current(context, &image, args)?;
                Ok(0)
            }
        }
        SYS_LSEEK => {
            let description = process::current_fd(request.arg(0))?;
            let whence = request.arg(2);
            if whence > 2 {
                return Err(errno::EINVAL);
            }
            transfer(
                request,
                IoTransaction::new(
                    &description,
                    Operation::Seek {
                        current: 0,
                        displacement: request.arg(1) as i64,
                        whence: whence as u8,
                    },
                    0,
                )?,
            )
        }
        SYS_READ | SYS_WRITE | SYS_GETDENTS64 | SYS_FSYNC => {
            let count = if request.number() == SYS_FSYNC {
                0
            } else {
                request.arg(2)
            };
            if count > isize::MAX as usize {
                return Err(errno::EINVAL);
            }
            // A directory call emits one bounded record, not the caller's
            // complete buffer. Regular read/write lease the requested size.
            let count = if request.number() == SYS_GETDENTS64 {
                count.min(DIRENT_BUFFER_BYTES)
            } else {
                count
            };
            if request.number() == SYS_GETDENTS64 && count == 0 {
                return Err(errno::EINVAL);
            }
            let description = process::current_fd(request.arg(0))?;
            let operation = match request.number() {
                SYS_WRITE => Operation::Write {
                    offset: 0,
                    append: false,
                },
                SYS_READ => Operation::Read {
                    offset: 0,
                    limit: count,
                },
                SYS_FSYNC => Operation::Sync,
                _ => Operation::Readdir { offset: 0 },
            };

            transfer(request, IoTransaction::new(&description, operation, count)?)
        }
        _ => Err(errno::ENOSYS),
    }
}

fn transfer(request: SyscallRequest, mut transaction: IoTransaction<'_>) -> Result<usize, Errno> {
    if request.arg(2) == 0 && matches!(request.number(), SYS_READ | SYS_WRITE) {
        return Ok(0);
    }
    if request.number() == SYS_WRITE {
        let _copy = PreemptGuard::enter();
        user::copy_from_user(transaction.buffer_mut(), request.arg(1)).map_err(copy_errno)?;
    }
    if let Some(length) = transaction.consuming_read_len() {
        let _copy = PreemptGuard::enter();
        user::validate_user_write_range(request.arg(1), length).map_err(copy_errno)?;
    }
    let reply = transaction.execute()?;
    let count = match reply {
        Reply::Done if request.number() == SYS_FSYNC => 0,
        Reply::Position(position) if request.number() == SYS_LSEEK => {
            // Negative syscall results encode errno, not offsets.
            isize::try_from(position).map_err(|_| errno::EOVERFLOW)? as usize
        }
        _ if request.number() == SYS_LSEEK => return Err(errno::EIO),
        Reply::Io { count, .. } => {
            if request.number() == SYS_READ {
                let _copy = PreemptGuard::enter();
                user::copy_to_user(request.arg(1), &transaction.buffer()[..count])
                    .map_err(copy_errno)?;
            }
            count
        }
        Reply::Entry(None) => return Ok(0),
        Reply::Entry(Some(entry)) => {
            if entry.name.is_empty()
                || entry.name.len() > NAME_MAX
                || entry.name.contains(&0)
                || entry.name.contains(&b'/')
            {
                return Err(errno::EIO);
            }
            // A single record is a valid bounded partial directory read.
            // It also keeps an unencodable record out of committed offsets.
            let kind = if entry.node.kind == Kind::Directory {
                4
            } else {
                8
            };
            let offset = i64::try_from(transaction.next_offset().ok_or(errno::EOVERFLOW)?)
                .map_err(|_| errno::EOVERFLOW)?;
            let length = encode_dirent64(
                transaction.buffer_mut(),
                entry.node.id,
                offset,
                kind,
                &entry.name,
            )
            .ok_or(errno::EINVAL)?;
            let _copy = PreemptGuard::enter();
            user::copy_to_user(request.arg(1), &transaction.buffer()[..length])
                .map_err(copy_errno)?;
            length
        }
        _ => return Err(errno::EIO),
    };
    transaction.commit();

    Ok(count)
}

/// Dispatch once inside the syscall IRQ window. May sleep and allocate.
/// # Arguments
/// * `context` - Live EL0 return frame, replaced only on successful exec.
/// * `request` - Decoded syscall and user arguments.
/// # Returns
/// Nothing; publishes the result or the new process entry frame.
pub(crate) fn dispatch(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    let result = execute(context, request);
    if request.number() != SYS_EXECVE || result.is_err() {
        context.set_syscall_result(errno::syscall_ret(result));
    }
}

fn copy_errno(error: user::UserCopyError) -> Errno {
    match error {
        user::UserCopyError::OutOfMemory => errno::ENOMEM,
        _ => errno::EFAULT,
    }
}

fn path_copy_errno(error: user::UserCopyError) -> Errno {
    match error {
        user::UserCopyError::Empty => errno::ENOENT,
        user::UserCopyError::NameTooLong => errno::ENAMETOOLONG,
        _ => copy_errno(error),
    }
}
