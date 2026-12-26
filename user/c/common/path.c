#include <stddef.h>
#include <stdint.h>
#include <sys/stat.h>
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
_Static_assert(S_IFREG == 0100000 && S_IFDIR == 0040000 && S_IFCHR == 0020000, "types");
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

int faccessat(int fd, const char *path, int mode, int flags) {
    if (flags & ~AT_EACCESS) return genrt_result(-GENRT_EINVAL);
    return genrt_result(genrt_syscall4(SYS_FACCESSAT, raw_dirfd(fd), (long)path,
                                      mode, flags ? GENRT_AT_EACCESS : 0));
}

int access(const char *path, int mode) {
    return faccessat(AT_FDCWD, path, mode, 0);
}

int open(const char *path, int flags, ...) {
    int raw = genrt_open_flags(flags);
    if (raw < 0) return genrt_result(raw);
    /* SYS_OPEN reserves mode; permissions are not mutable. */
    return genrt_result(genrt_syscall3(SYS_OPEN, (long)path, raw, 0));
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

int mkdir(const char *path, mode_t mode) {
    return genrt_result(genrt_syscall2(SYS_MKDIR, (long)path, mode));
}

int unlink(const char *path) {
    return genrt_result(genrt_syscall1(SYS_UNLINK, (long)path));
}

int rmdir(const char *path) {
    return genrt_result(genrt_syscall1(SYS_RMDIR, (long)path));
}
