#include <sys/stat.h>
#include <unistd.h>
#include <genrt/raw.h>
#include "abi.h"

_Static_assert(sizeof(off_t) == 8, "genrt lseek requires 64-bit offsets");
_Static_assert(SEEK_SET == 0 && SEEK_CUR == 1 && SEEK_END == 2, "seek ABI");

int open(const char *path, int flags, ...) {
    int raw = genrt_open_flags(flags);
    if (raw < 0) return genrt_result(raw);
    /* No permission model: SYS_OPEN reserves but ignores mode. */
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
