#include <sys/stat.h>
#include <unistd.h>
#include "syscall.h"

int mkdir(const char *path, mode_t mode) {
    return (int)genrt_syscall2(SYS_MKDIR, (long)path, mode);
}

int unlink(const char *path) {
    return (int)genrt_syscall1(SYS_UNLINK, (long)path);
}

int rmdir(const char *path) {
    return (int)genrt_syscall1(SYS_RMDIR, (long)path);
}
