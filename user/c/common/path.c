#include <stdarg.h>
#include <poll.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>
#include <genrt/raw.h>
#include "abi.h"

_Static_assert(sizeof(off_t) == 8, "genrt lseek requires 64-bit offsets");
_Static_assert(SEEK_SET == 0 && SEEK_CUR == 1 && SEEK_END == 2, "seek ABI");

/* This target can receive the private genrt stat record directly. Refuse
 * incompatible libc layouts instead of writing through a user pointer here. */
#define STAT_FIELD(field, pos, type) \
    _Static_assert(offsetof(struct stat, field) == (pos) && \
        __builtin_types_compatible_p(__typeof__(((struct stat *)0)->field), type), #field)
_Static_assert(sizeof(struct stat) == 120 && _Alignof(struct stat) == 8, "stat ABI");
STAT_FIELD(st_dev, 0, uint64_t);
STAT_FIELD(st_ino, 8, uint64_t);
STAT_FIELD(st_mode, 16, uint32_t);
STAT_FIELD(st_nlink, 24, uint64_t);
STAT_FIELD(st_uid, 32, uint32_t);
STAT_FIELD(st_gid, 36, uint32_t);
STAT_FIELD(st_rdev, 40, uint64_t);
STAT_FIELD(st_size, 48, int64_t);
STAT_FIELD(st_blksize, 56, int32_t);
STAT_FIELD(st_blocks, 64, int64_t);
STAT_FIELD(st_atim.tv_sec, 72, int64_t);
STAT_FIELD(st_atim.tv_nsec, 80, int64_t);
STAT_FIELD(st_mtim, 88, struct timespec);
STAT_FIELD(st_ctim, 104, struct timespec);
#undef STAT_FIELD
_Static_assert(S_IFREG == 0100000 && S_IFDIR == 0040000 && S_IFCHR == 0020000
               && S_IFBLK == 0060000 && S_IFLNK == 0120000 && S_IFIFO == 0010000
               && S_IFSOCK == 0140000 && S_IFMT == 0170000, "types");
_Static_assert(major(makedev(UINT32_MAX, 7)) == UINT32_MAX
               && minor(makedev(7, UINT32_MAX)) == UINT32_MAX, "device numbers");
_Static_assert(F_OK == 0 && R_OK == 4 && W_OK == 2 && X_OK == 1, "access ABI");

static long raw_dirfd(int fd) {
    if (fd == AT_FDCWD) return GENRT_AT_FDCWD;
    /* Other negative public fds must not alias the raw cwd sentinel. */
    return fd < 0 ? -1 : fd;
}

int fstat(int fd, struct stat *out) {
    return genrt_result(genrt_syscall2(SYS_FSTAT, fd, (long)out));
}

int fstatat(int fd, const char *path, struct stat *out, int flags) {
    if (flags & ~AT_SYMLINK_NOFOLLOW) return genrt_result(-GENRT_EINVAL);
    return genrt_result(genrt_syscall4(SYS_FSTATAT, raw_dirfd(fd), (long)path,
                                      (long)out, flags ? GENRT_AT_SYMLINK_NOFOLLOW : 0));
}

int stat(const char *path, struct stat *out) {
    return fstatat(AT_FDCWD, path, out, 0);
}

int lstat(const char *path, struct stat *out) {
    return fstatat(AT_FDCWD, path, out, AT_SYMLINK_NOFOLLOW);
}

/* Never treat a NULL pathname from a path call as a descriptor operation. */
int fchmodat(int fd, const char *path, mode_t mode, int flags) {
    if (flags & ~AT_SYMLINK_NOFOLLOW) return genrt_result(-GENRT_EINVAL);
    return genrt_result(genrt_syscall4(SYS_FCHMODAT, raw_dirfd(fd), (long)path,
                                      mode, flags ? GENRT_AT_SYMLINK_NOFOLLOW : 0));
}

int chmod(const char *path, mode_t mode) {
    return fchmodat(AT_FDCWD, path, mode, 0);
}

int fchmod(int fd, mode_t mode) {
    return genrt_result(genrt_syscall4(SYS_FCHMODAT, fd, 0, mode, GENRT_AT_FD));
}

int fchownat(int fd, const char *path, uid_t owner, gid_t group, int flags) {
    if (flags & ~AT_SYMLINK_NOFOLLOW) return genrt_result(-GENRT_EINVAL);
    return genrt_result(genrt_syscall5(SYS_FCHOWNAT, raw_dirfd(fd), (long)path,
                                      owner, group, flags ? GENRT_AT_SYMLINK_NOFOLLOW : 0));
}

int chown(const char *path, uid_t owner, gid_t group) {
    return fchownat(AT_FDCWD, path, owner, group, 0);
}

int lchown(const char *path, uid_t owner, gid_t group) {
    return fchownat(AT_FDCWD, path, owner, group, AT_SYMLINK_NOFOLLOW);
}

int fchown(int fd, uid_t owner, gid_t group) {
    return genrt_result(genrt_syscall5(SYS_FCHOWNAT, fd, 0, owner, group, GENRT_AT_FD));
}

_Static_assert(UTIME_NOW == 1073741823L && UTIME_OMIT == 1073741822L, "utimens ABI");

int utimensat(int fd, const char *path, const struct timespec times[2], int flags) {
    if (flags & ~AT_SYMLINK_NOFOLLOW) return genrt_result(-GENRT_EINVAL);
    return genrt_result(genrt_syscall4(SYS_UTIMENSAT, raw_dirfd(fd), (long)path,
                                      (long)times, flags ? GENRT_AT_SYMLINK_NOFOLLOW : 0));
}

int futimens(int fd, const struct timespec times[2]) {
    return genrt_result(genrt_syscall4(SYS_UTIMENSAT, fd, 0, (long)times, GENRT_AT_FD));
}

int faccessat(int fd, const char *path, int mode, int flags) {
    if (flags & ~AT_EACCESS) return genrt_result(-GENRT_EINVAL);
    return genrt_result(genrt_syscall4(SYS_FACCESSAT, raw_dirfd(fd), (long)path,
                                      mode, flags ? GENRT_AT_EACCESS : 0));
}

int access(const char *path, int mode) {
    return faccessat(AT_FDCWD, path, mode, 0);
}

int openat(int fd, const char *path, int flags, ...) {
    int raw = genrt_open_flags(flags);
    if (raw < 0) return genrt_result(raw);
    mode_t mode = 0;
    if (flags & O_CREAT) {
        va_list args;
        va_start(args, flags);
        mode = va_arg(args, mode_t);
        va_end(args);
    }
    return genrt_result(genrt_syscall4(SYS_OPENAT, raw_dirfd(fd), (long)path, raw, mode));
}

int open(const char *path, int flags, ...) {
    if (!(flags & O_CREAT)) return openat(AT_FDCWD, path, flags);
    va_list args;
    va_start(args, flags);
    mode_t mode = va_arg(args, mode_t);
    va_end(args);
    return openat(AT_FDCWD, path, flags, mode);
}

_Static_assert(sizeof(struct pollfd) == 8 && offsetof(struct pollfd, fd) == 0
               && offsetof(struct pollfd, events) == 4 && offsetof(struct pollfd, revents) == 6
               && sizeof(nfds_t) == 8 && sizeof(int) == 4 && sizeof(short) == 2, "poll ABI");

int poll(struct pollfd *fds, nfds_t nfds, int timeout) {
    return genrt_result(genrt_syscall3(SYS_POLL, (long)fds, (long)nfds, timeout));
}

int fcntl(int fd, int cmd, ...) {
    if (cmd == F_GETFD) {
        long flags = genrt_result(genrt_syscall2(SYS_FCNTL, fd, GENRT_F_GETFD));
        return flags > 0 ? FD_CLOEXEC : (int)flags;
    }
    if (cmd == F_GETFL) {
        long flags = genrt_result(genrt_syscall2(SYS_FCNTL, fd, GENRT_F_GETFL));
        return flags < 0 ? -1 : genrt_status_flags((int)flags);
    }
    if (cmd != F_SETFD && cmd != F_SETFL) return genrt_result(-GENRT_EINVAL);
    va_list args;
    va_start(args, cmd);
    int flags = va_arg(args, int);
    va_end(args);
    if (cmd == F_SETFL) {
        int raw = genrt_open_flags(flags);
        if (raw < 0 || flags & ~(O_ACCMODE | O_APPEND | O_NONBLOCK))
            return genrt_result(-GENRT_EINVAL);
        return genrt_result(genrt_syscall3(SYS_FCNTL, fd, GENRT_F_SETFL, raw));
    }
    if (flags & ~FD_CLOEXEC) return genrt_result(-GENRT_EINVAL);
    return genrt_result(genrt_syscall3(SYS_FCNTL, fd, GENRT_F_SETFD,
                                      flags ? GENRT_FD_CLOEXEC : 0));
}

ssize_t read(int fd, void *buf, size_t count) {
    return genrt_result(genrt_syscall3(SYS_READ, fd, (long)buf, count));
}

ssize_t write(int fd, const void *buf, size_t count) {
    return genrt_result(genrt_syscall3(SYS_WRITE, fd, (long)buf, count));
}

int close(int fd) {
    return genrt_result(genrt_syscall1(SYS_CLOSE, fd));
}

int umount(const char *target) {
    return genrt_umount_source(target, NULL);
}

int genrt_umount_source(const char *target, const char *source) {
    return (int)genrt_syscall2(SYS_UMOUNT, (long)target, (long)source);
}

int symlinkat(const char *target, int fd, const char *path) {
    return genrt_result(genrt_syscall3(SYS_SYMLINKAT, (long)target, raw_dirfd(fd), (long)path));
}

int symlink(const char *target, const char *path) {
    return symlinkat(target, AT_FDCWD, path);
}

ssize_t readlinkat(int fd, const char *path, char *out, size_t capacity) {
    return genrt_result(genrt_syscall4(SYS_READLINKAT, raw_dirfd(fd), (long)path,
                                      (long)out, capacity));
}

ssize_t readlink(const char *path, char *out, size_t capacity) {
    return readlinkat(AT_FDCWD, path, out, capacity);
}

int mknodat(int fd, const char *path, mode_t mode, dev_t device) {
    return genrt_result(genrt_syscall4(SYS_MKNODAT, raw_dirfd(fd), (long)path, mode, device));
}

int mknod(const char *path, mode_t mode, dev_t device) {
    return mknodat(AT_FDCWD, path, mode, device);
}

int renameat(int oldfd, const char *oldpath, int newfd, const char *newpath) {
    return genrt_result(genrt_syscall4(SYS_RENAMEAT, raw_dirfd(oldfd), (long)oldpath,
                                      raw_dirfd(newfd), (long)newpath));
}

int rename(const char *oldpath, const char *newpath) {
    return renameat(AT_FDCWD, oldpath, AT_FDCWD, newpath);
}

int truncate(const char *path, off_t length) {
    return genrt_result(genrt_syscall2(SYS_TRUNCATE, (long)path, length));
}

int ftruncate(int fd, off_t length) {
    return genrt_result(genrt_syscall2(SYS_FTRUNCATE, fd, length));
}

void sync(void) {
    (void)genrt_result(genrt_syscall0(SYS_SYNC));
}

int fsync(int fd) {
    return genrt_result(genrt_syscall1(SYS_FSYNC, fd));
}

off_t lseek(int fd, off_t offset, int whence) {
    return genrt_result(genrt_syscall3(SYS_LSEEK, fd, offset, whence));
}

int dup(int fd) {
    return genrt_result(genrt_syscall1(SYS_DUP, fd));
}

int dup2(int fd, int target) {
    return genrt_result(genrt_syscall2(SYS_DUP2, fd, target));
}

long getdents64(int fd, void *dirp, size_t count) {
    return genrt_result(genrt_syscall3(SYS_GETDENTS64, fd, (long)dirp, count));
}

int chdir(const char *path) {
    return genrt_result(genrt_syscall1(SYS_CHDIR, (long)path));
}

char *getcwd(char *buf, size_t size) {
    return genrt_result(genrt_syscall2(SYS_GETCWD, (long)buf, size)) < 0 ? NULL : buf;
}

mode_t umask(mode_t mask) {
    return (mode_t)genrt_result(genrt_syscall1(SYS_UMASK, mask));
}

int mkdirat(int fd, const char *path, mode_t mode) {
    return genrt_result(genrt_syscall3(SYS_MKDIRAT, raw_dirfd(fd), (long)path, mode));
}

int mkdir(const char *path, mode_t mode) {
    return mkdirat(AT_FDCWD, path, mode);
}

int unlinkat(int fd, const char *path, int flags) {
    if (flags & ~AT_REMOVEDIR) return genrt_result(-GENRT_EINVAL);
    return genrt_result(genrt_syscall3(SYS_UNLINKAT, raw_dirfd(fd), (long)path,
                                      flags ? GENRT_AT_REMOVEDIR : 0));
}

int unlink(const char *path) {
    return unlinkat(AT_FDCWD, path, 0);
}

int rmdir(const char *path) {
    return unlinkat(AT_FDCWD, path, AT_REMOVEDIR);
}
