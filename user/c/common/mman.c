#include <sys/mman.h>
#include <genrt/raw.h>
#include "abi.h"

_Static_assert(sizeof(off_t) == sizeof(long), "mmap byte offset ABI");

void *mmap(void *address, size_t length, int prot, int flags, int fd, off_t offset) {
    return (void *)genrt_result(genrt_syscall6(SYS_MMAP, (long)address, length,
                                              prot, flags, fd, offset));
}

int munmap(void *address, size_t length) {
    return genrt_result(genrt_syscall2(SYS_MUNMAP, (long)address, length));
}

/* The kernel validates the entire component after copying it exactly once.
 * The private dirfd pins the tmpfs root, never a fallback directory. */
int shm_open(const char *name, int flags, mode_t mode) {
    const int allowed = O_ACCMODE | O_CREAT | O_EXCL | O_TRUNC | O_CLOEXEC;
    if (!name || name[0] != '/' || (flags & ~allowed)
        || ((flags & O_ACCMODE) != O_RDONLY && (flags & O_ACCMODE) != O_RDWR)
        || ((flags & O_TRUNC) && (flags & O_ACCMODE) != O_RDWR))
        return genrt_result(-GENRT_EINVAL);
    int raw = genrt_open_flags(flags | O_NOFOLLOW | O_CLOEXEC);
    if (raw < 0) return genrt_result(raw);
    return genrt_result(genrt_syscall4(SYS_OPENAT, GENRT_AT_SHM, (long)(name + 1), raw, mode));
}

int shm_unlink(const char *name) {
    if (!name || name[0] != '/') return genrt_result(-GENRT_EINVAL);
    return genrt_result(genrt_syscall3(SYS_UNLINKAT, GENRT_AT_SHM, (long)(name + 1), 0));
}
