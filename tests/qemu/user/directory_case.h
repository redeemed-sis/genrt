#pragma once

#include "syscall.h"
#include <dirent.h>
#include <stddef.h>
#include <string.h>
#include <sys/stat.h>

/* Both filesystems provide A, B and one maximum-length name in this order. */
static int record_matches(int fd, const unsigned char *bytes, size_t size,
                          const char *name, long cookie) {
    const struct genrt_dirent64 *e = (const void *)bytes;
    size_t end = offsetof(struct genrt_dirent64, d_name) + strlen(name) + 1;
    struct stat st;
    if (e->d_reclen != size || size != ((end + 7) & ~(size_t)7)
        || e->d_off != cookie || e->d_type != GENRT_DT_REG
        || memcmp(e->d_name, name, strlen(name) + 1) || !e->d_ino
        || fstatat(fd, name, &st, 0) || e->d_ino != st.st_ino) return 0;
    for (size_t i = end; i < size; i++) if (bytes[i]) return 0;
    return 1;
}

static int directory_batch(int parent, const char *path) {
    unsigned char bytes[512] __attribute__((aligned(8)));
    char longest[GENRT_NAME_MAX + 1];
    memset(longest, 'X', GENRT_NAME_MAX);
    longest[GENRT_NAME_MAX] = 0;
    int fd = openat(parent, path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    int alias = dup(fd);
    if (fd < 0 || alias < 0 || fcntl(fd, F_GETFD) != FD_CLOEXEC || fcntl(alias, F_GETFD)) return 1;
    memset(bytes, 0xa5, sizeof(bytes));
    if (getdents64(fd, bytes, 0) != -1 || errno != EINVAL
        || getdents64(fd, bytes, 23) != -1 || errno != EINVAL
        || getdents64(fd, (void *)0x6000000000UL, 48) != -1 || errno != EFAULT
        || genrt_syscall3(SYS_GETDENTS64, fd, (long)bytes, 48) != 48
        || !record_matches(fd, bytes, 24, "A", 1)
        || !record_matches(fd, bytes + 24, 24, "B", 2) || bytes[48] != 0xa5) return 2;
    if (getdents64(alias, bytes, 279) != -1 || errno != EINVAL
        || getdents64(alias, bytes, 280) != 280
        || !record_matches(fd, bytes, 280, longest, 3)
        || getdents64(fd, bytes, 1) || lseek(alias, 0, SEEK_SET)
        || getdents64(fd, bytes, 327) != 48) return 3;

    /* Adoption preserves flags and the nonzero position. Rewind invalidates
     * both EOF and any unread userspace entries, not just the OFD cookie. */
    DIR *dir = fdopendir(fd);
    if (!dir || dirfd(dir) != fd || fcntl(fd, F_GETFD) != FD_CLOEXEC) return 4;
    struct dirent *entry = readdir(dir);
    if (!entry || strcmp(entry->d_name, longest) || entry->d_type != DT_REG) return 5;
    errno = EBUSY;
    if (readdir(dir) || errno != EBUSY) return 6;
    rewinddir(dir);
    entry = readdir(dir);
    if (!entry || strcmp(entry->d_name, "A") || getdents64(alias, bytes, sizeof(bytes))) return 7;
    int second = openat(parent, path, O_DIRECTORY);
    if (second < 0) return 8;
    DIR *independent = fdopendir(second);
    if (!independent) {
        close(second);
        return 8;
    }
    if (fcntl(dirfd(independent), F_GETFD)) return 8;
    struct dirent *other = readdir(independent);
    if (!other || other == entry || strcmp(other->d_name, "A") || closedir(independent)) return 9;
    rewinddir(dir);
    unsigned n = 0;
    for (;;) {
        errno = 0;
        entry = readdir(dir);
        if (!entry) {
            if (errno) return 10;
            break;
        }
        struct stat st;
        const char *expected = n == 0 ? "A" : n == 1 ? "B" : longest;
        if (n >= 3 || strcmp(entry->d_name, expected) || entry->d_type != DT_REG
            || fstatat(dirfd(dir), entry->d_name, &st, AT_SYMLINK_NOFOLLOW)
            || entry->d_ino != st.st_ino || !S_ISREG(st.st_mode)) return 11;
        n++;
    }
    if (n != 3 || closedir(dir) || fcntl(fd, F_GETFD) != -1 || errno != EBADF || close(alias)) return 12;
    return 0;
}
