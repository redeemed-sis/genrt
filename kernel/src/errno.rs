pub type Errno = isize;

pub const EPERM: Errno = 1;
pub const ENOENT: Errno = 2;
pub const ESRCH: Errno = 3;
/// I/O or device operation failed after the request crossed its backend.
pub const EIO: Errno = 5;
pub const E2BIG: Errno = 7;
pub const ENOEXEC: Errno = 8;
pub const EBADF: Errno = 9;
pub const ECHILD: Errno = 10;
pub const EAGAIN: Errno = 11;
pub const ENOMEM: Errno = 12;
pub const EACCES: Errno = 13;
pub const EFAULT: Errno = 14;
/// An owned resource is active or belongs to another thread.
pub const EBUSY: Errno = 16;
/// A filesystem entry already exists.
pub const EEXIST: Errno = 17;
/// A namespace operation cannot span mounts.
pub const EXDEV: Errno = 18;
pub const ENOTDIR: Errno = 20;
pub const EISDIR: Errno = 21;
pub const EINVAL: Errno = 22;
pub const EMFILE: Errno = 24;
/// A valid descriptor does not refer to a terminal.
pub const ENOTTY: Errno = 25;
/// The filesystem has no free data or directory space.
pub const ENOSPC: Errno = 28;
/// A descriptor does not support seeking.
pub const ESPIPE: Errno = 29;
pub const EROFS: Errno = 30;
pub const ERANGE: Errno = 34;
pub const ENAMETOOLONG: Errno = 36;
pub const ENOSYS: Errno = 38;
/// An empty directory was required for removal.
pub const ENOTEMPTY: Errno = 39;
/// Too many symbolic link expansions or an O_NOFOLLOW final link.
pub const ELOOP: Errno = 40;
/// A checked arithmetic conversion cannot be represented by the target type.
pub const EOVERFLOW: Errno = 75;
pub const ENOTSUP: Errno = 95;
/// A bounded device or filesystem operation exceeded its deadline/budget.
pub const ETIMEDOUT: Errno = 110;

pub fn syscall_ret(result: Result<usize, Errno>) -> isize {
    match result {
        Ok(value) => value as isize,
        Err(errno) => -errno,
    }
}
