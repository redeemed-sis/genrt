//! Blocking file syscalls. The caller's kernel stack owns all work until return.
use super::{
    backend::{Kind, OpenFlags},
    fd::open,
    io::{IoTransaction, O_APPEND, O_NONBLOCK, Transfer},
    mounts::mount,
    read::read_file,
    vfs::{Location, MutationKind, creation_mode, namespace},
};
use crate::{
    arch::{ActiveContext, SyscallRequest},
    errno::{self, Errno},
    memory::user,
    process,
    sync::preempt::PreemptGuard,
    syscall::*,
};
use alloc::vec::Vec;

const O_CLOEXEC: usize = 0o2000000;
const AT_FDCWD: isize = -100;
// Private libc adapter for single-component openat/unlinkat beneath a
// verified tmpfs mount. The retained base prevents an unmount race.
const AT_SHM: isize = -101;
const AT_REMOVEDIR: usize = 0x200;
const F_GETFD: usize = 1;
const F_SETFD: usize = 2;
const F_GETFL: usize = 3;
const F_SETFL: usize = 4;
const FD_CLOEXEC: usize = 1;

mod metadata;
#[cfg(test)]
mod tests;

fn prepare_open_flags(raw: usize, mode: usize) -> Result<OpenFlags, Errno> {
    const O_CREAT: usize = 0o100;
    const O_EXCL: usize = 0o200;
    const O_NOFOLLOW: usize = 0o400000;
    const ALLOWED: usize =
        3 | O_CREAT | O_EXCL | 0o1000 | O_APPEND | O_NONBLOCK | 0o200000 | O_NOFOLLOW;
    if raw & !ALLOWED != 0 || raw & 3 == 3 || raw & O_EXCL != 0 && raw & O_CREAT == 0 {
        return Err(errno::EINVAL);
    }
    let mask = process::prepare_open()?;
    Ok(OpenFlags {
        read: raw & 3 != 1,
        write: raw & 3 != 0,
        create_mode: (raw & O_CREAT != 0).then(|| creation_mode(mode, mask)),
        exclusive: raw & O_EXCL != 0,
        no_follow: raw & O_NOFOLLOW != 0,
        truncate: raw & 0o1000 != 0,
        append: raw & O_APPEND != 0,
        nonblock: raw & O_NONBLOCK != 0,
        directory: raw & 0o200000 != 0,
    })
}

// User mappings are borrowed only during each copy, never during a wait.
fn copy_path(ptr: usize) -> Result<Vec<u8>, Errno> {
    let _copy = PreemptGuard::enter();
    user::copy_path_cstr_from_user(ptr).map_err(path_copy_errno)
}

fn copy_path_out(path: &[u8], destination: usize, capacity: usize) -> Result<usize, Errno> {
    let _copy = PreemptGuard::enter();
    user::copy_cstr_to_user(destination, path, capacity).map_err(|error| match error {
        user::UserCopyError::TooLarge => errno::ERANGE,
        _ => copy_errno(error),
    })
}

/// Snapshot the actual base, not its pathname. Absolute lookups never consult
/// the descriptor table, even when the caller supplied an invalid descriptor.
fn path_base(dirfd: isize, path: &[u8]) -> Result<Location, Errno> {
    if path.starts_with(b"/") {
        return Ok(namespace()?.root());
    }
    if dirfd == AT_FDCWD {
        return process::current_cwd_dir();
    }
    let entry = process::current_fd(dirfd as usize)?;
    if entry.location().node().kind != Kind::Directory {
        return Err(errno::ENOTDIR);
    }
    Ok(entry.location().clone())
}

fn shm_base(name: &[u8]) -> Result<Location, Errno> {
    if matches!(name, b"" | b"." | b"..") || name.contains(&b'/') {
        return Err(errno::EINVAL);
    }
    let ns = namespace()?;
    let base = ns.resolve_nofollow(ns.root(), b"/dev/shm")?;
    if !base.is_tmpfs_root() {
        return Err(errno::ENOENT);
    }
    Ok(base)
}

fn pathconf(request: SyscallRequest) -> Result<usize, Errno> {
    const BY_PATH: usize = 0;
    const BY_FD: usize = 1;
    const COMPONENT_BYTES: usize = 1;
    const PATH_BUFFER_BYTES: usize = 2;

    let selector = request.arg(2);
    if !matches!(selector, COMPONENT_BYTES | PATH_BUFFER_BYTES) {
        return Err(errno::EINVAL);
    }
    let target = request.arg(1);
    let (component, path_bytes) = match request.arg(0) {
        BY_PATH => {
            let path = copy_path(target)?;
            let base = path_base(AT_FDCWD, &path)?;
            namespace()?.resolve_query(base, &path)?.path_limits()
        }
        BY_FD => process::current_fd(target)?.location().path_limits(),
        _ => return Err(errno::EINVAL),
    };
    // Only PATH_MAX counts the trailing NUL.
    Ok(if selector == COMPONENT_BYTES {
        component
    } else {
        path_bytes + 1
    })
}

fn ttyname(fd: usize, destination: usize, capacity: usize) -> Result<usize, Errno> {
    // Pin once across usercopy. Neither FD reuse nor a sleeping read can
    // change the answer or require us to wait for the OFD's I/O buffer.
    let file = process::current_fd(fd)?;
    let terminal = file.location().terminal().ok_or(errno::ENOTTY)?;
    let name = terminal.name().to_bytes_with_nul();
    if capacity != 0 {
        if capacity < name.len() {
            return Err(errno::ERANGE);
        }
        let _copy = PreemptGuard::enter();
        user::copy_to_user(destination, name).map_err(copy_errno)?;
    }
    Ok(name.len())
}

/// Execute on the preemptible syscall stack, keeping the original EL0 frame.
fn execute(context: &mut ActiveContext<'_>, request: SyscallRequest) -> Result<usize, Errno> {
    match request.number() {
        SYS_FSTAT | SYS_FSTATAT | SYS_FACCESSAT => metadata::query(request),
        SYS_FCHMODAT | SYS_FCHOWNAT | SYS_UTIMENSAT => metadata::update(request),
        SYS_MKNODAT => metadata::mknod(request),
        SYS_SYMLINKAT => {
            let target = copy_path(request.arg(0))?;
            let path = copy_path(request.arg(2))?;
            let base = path_base(request.arg(1) as isize, &path)?;
            namespace()?.create_special(base, &path, super::backend::Special::Symlink(&target))?;
            Ok(0)
        }
        SYS_READLINKAT => {
            let [fd, path, out, capacity, ..] = *request.args();
            if capacity == 0 {
                return Err(errno::EINVAL);
            }
            let path = copy_path(path)?;
            let base = path_base(fd as isize, &path)?;
            let target = namespace()?.resolve_nofollow(base, &path)?.readlink()?;
            let len = capacity.min(target.len());
            let _copy = PreemptGuard::enter();
            user::copy_to_user(out, &target[..len]).map_err(copy_errno)?;
            Ok(len)
        }
        SYS_PATHCONF => pathconf(request),
        SYS_GETCWD => {
            let cwd = process::current_cwd_dir()?.path()?;
            copy_path_out(&cwd, request.arg(0), request.arg(1))
        }
        SYS_REALPATH => {
            let path = copy_path(request.arg(0))?;
            let base = path_base(AT_FDCWD, &path)?;
            let name = namespace()?.realpath(base, &path)?;
            copy_path_out(&name, request.arg(1), request.arg(2))
        }
        SYS_TTYNAME => ttyname(request.arg(0), request.arg(1), request.arg(2)),
        SYS_POLL => super::poll::poll(request.arg(0), request.arg(1), request.arg(2)),
        SYS_UMASK => Ok(process::current_umask(Some(request.arg(0) as u32))? as usize),
        SYS_FCNTL => {
            let fd = request.arg(0);
            match request.arg(1) {
                F_GETFD => Ok(usize::from(process::current_fd_cloexec(fd, None)?)),
                F_GETFL => Ok(process::current_fd(fd)?.flags.get()),
                F_SETFL => {
                    process::current_fd(fd)?.flags.set(request.arg(2))?;
                    Ok(0)
                }
                F_SETFD if request.arg(2) & !FD_CLOEXEC == 0 => {
                    process::current_fd_cloexec(fd, Some(request.arg(2) != 0))?;
                    Ok(0)
                }
                _ => Err(errno::EINVAL),
            }
        }
        SYS_OPENAT => {
            let raw = request.arg(2);
            let flags = prepare_open_flags(raw & !O_CLOEXEC, request.arg(3))?;
            let path = copy_path(request.arg(1))?;
            let dir = request.arg(0) as isize;
            let base = if dir == AT_SHM {
                if !flags.no_follow {
                    return Err(errno::EINVAL);
                }
                shm_base(&path)?
            } else {
                path_base(dir, &path)?
            };
            let description = open(namespace()?, base, &path, flags)?;
            if dir == AT_SHM && description.location().node().kind != Kind::File {
                return Err(errno::EINVAL);
            }
            process::install_current_fd(&mut Some(description), raw & O_CLOEXEC != 0)
        }
        SYS_RENAMEAT => {
            let old = copy_path(request.arg(1))?;
            let new = copy_path(request.arg(3))?;
            namespace()?.rename(
                path_base(request.arg(0) as isize, &old)?,
                &old,
                path_base(request.arg(2) as isize, &new)?,
                &new,
            )?;
            Ok(0)
        }
        SYS_TRUNCATE | SYS_FTRUNCATE => {
            let length = u64::try_from(request.arg(1) as i64).map_err(|_| errno::EINVAL)?;
            if request.number() == SYS_FTRUNCATE {
                process::current_fd(request.arg(0))?.truncate(length)?;
            } else {
                let path = copy_path(request.arg(0))?;
                let location = namespace()?.resolve(
                    path_base(AT_FDCWD, &path)?,
                    &path,
                    OpenFlags::default(),
                )?;
                match location.node().kind {
                    Kind::Directory => return Err(errno::EISDIR),
                    Kind::Device(_) | Kind::Symlink => return Err(errno::EINVAL),
                    Kind::File => {}
                }
                location
                    .open(OpenFlags {
                        write: true,
                        ..OpenFlags::default()
                    })?
                    .truncate(length)?;
            }
            Ok(0)
        }
        SYS_SYNC => {
            namespace()?.sync()?;
            Ok(0)
        }
        SYS_MKDIRAT | SYS_UNLINKAT => {
            let operation = match (request.number(), request.arg(2)) {
                (SYS_MKDIRAT, mode) => {
                    MutationKind::Mkdir(creation_mode(mode, process::current_umask(None)?))
                }
                (_, 0) => MutationKind::Unlink,
                (_, AT_REMOVEDIR) => MutationKind::Rmdir,
                _ => return Err(errno::EINVAL),
            };
            let path = copy_path(request.arg(1))?;
            let dir = request.arg(0) as isize;
            let base = if dir == AT_SHM && request.number() == SYS_UNLINKAT && request.arg(2) == 0 {
                shm_base(&path)?
            } else {
                path_base(dir, &path)?
            };
            namespace()?.mutate(base, &path, operation)?;
            Ok(0)
        }
        SYS_UMOUNT => {
            let path = copy_path(request.arg(0))?;
            let source = (request.arg(1) != 0)
                .then(|| copy_path(request.arg(1)))
                .transpose()?;
            let ns = namespace()?;
            let location = ns.resolve(path_base(AT_FDCWD, &path)?, &path, OpenFlags::default())?;
            ns.unmount(location, source.as_deref())?;
            Ok(0)
        }
        SYS_MOUNT => {
            if request.arg(3) > 1 {
                return Err(errno::EINVAL);
            }
            let source = copy_path(request.arg(0))?;
            let target = copy_path(request.arg(1))?;
            let fstype = copy_path(request.arg(2))?;
            let data = match request.arg(4) {
                0 => None,
                ptr if fstype == b"tmpfs" => Some(copy_path(ptr)?),
                _ => return Err(errno::EINVAL),
            };

            mount(
                namespace()?,
                path_base(AT_FDCWD, &source)?,
                &source,
                &target,
                &fstype,
                request.arg(3),
                data,
            )?;
            Ok(0)
        }
        SYS_CHDIR | SYS_EXECVE => {
            let path = copy_path(request.arg(0))?;
            let cwd = process::current_cwd_dir()?;
            if request.number() == SYS_CHDIR {
                let location = namespace()?.resolve(cwd, &path, OpenFlags::default())?;
                process::set_current_cwd(location)?;
                Ok(0)
            } else {
                let location = namespace()?.resolve(cwd, &path, OpenFlags::default())?;
                let file = super::fd::open_executable(location)?;
                // The opened image remains valid if its name disappears.
                let executable = if request.arg(1) == 0 {
                    match file.location().path() {
                        Err(errno::ENOENT) => path,
                        result => result?,
                    }
                } else {
                    path
                };
                let args = {
                    let _copy = PreemptGuard::enter();
                    process::copy_exec_args_from_user(&executable, request.arg(1), request.arg(2))?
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
            description.seek(request.arg(1) as i64, whence as u8)
        }
        SYS_FSYNC => {
            process::current_fd(request.arg(0))?.sync()?;
            Ok(0)
        }
        SYS_READ | SYS_WRITE | SYS_GETDENTS64 => {
            let count = request.arg(2);
            if count > isize::MAX as usize || (request.number() == SYS_GETDENTS64 && count == 0) {
                return Err(errno::EINVAL);
            }
            let description = process::current_fd(request.arg(0))?;
            let direction = match request.number() {
                SYS_WRITE => Transfer::Write,
                SYS_READ => Transfer::Read,
                _ => Transfer::Readdir,
            };
            transfer(request, IoTransaction::new(&description, direction, count)?)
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
    let count = transaction.execute()?.count;
    if matches!(request.number(), SYS_READ | SYS_GETDENTS64) {
        let _copy = PreemptGuard::enter();
        user::copy_to_user(request.arg(1), &transaction.buffer()[..count]).map_err(copy_errno)?;
    }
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
