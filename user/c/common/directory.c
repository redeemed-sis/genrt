/* Picolibc owns the DIR layout. Only the underlying FD is kernel state. */
#include <dirent.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <sys/stat.h>
#include "syscall.h"

enum { HEADER = offsetof(struct genrt_dirent64, d_name), ALIGNMENT = 8 };
_Static_assert(HEADER == 19 && sizeof(ino_t) == 8, "genrt dirent ABI");
_Static_assert(sizeof(((DIR *)0)->buf) >= HEADER + GENRT_NAME_MAX + ALIGNMENT,
               "a maximum length name must fit one refill");

static DIR *stream(int fd) {
    DIR *dir = calloc(1, sizeof(*dir));
    if (dir) dir->fd = fd;
    else errno = ENOMEM;
    return dir;
}

DIR *opendir(const char *path) {
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (fd < 0) return NULL;
    DIR *dir = stream(fd);
    if (!dir) {
        int error = errno;
        close(fd);
        errno = error;
    }
    return dir;
}

DIR *fdopendir(int fd) {
    struct stat st;
    if (fstat(fd, &st) < 0) return NULL;
    if (!S_ISDIR(st.st_mode)) {
        errno = ENOTDIR;
        return NULL;
    }
    return stream(fd);
}

int dirfd(DIR *dir) {
    return dir->fd;
}

int closedir(DIR *dir) {
    int fd = dir->fd;
    free(dir);
    return close(fd);
}

void rewinddir(DIR *dir) {
    if (lseek(dir->fd, 0, SEEK_SET) == 0) dir->offset = dir->count = 0;
}

struct dirent *readdir(DIR *dir) {
    /* SIZE_MAX marks EOF until rewind. A failed refill remains retryable. */
    if (dir->count == SIZE_MAX) return NULL;
    if (dir->offset == dir->count) {
        long n = getdents64(dir->fd, dir->buf, sizeof(dir->buf));
        if (n < 0) return NULL;
        if (n == 0) {
            dir->count = SIZE_MAX;
            return NULL;
        }
        if ((size_t)n > sizeof(dir->buf) || n % ALIGNMENT) goto malformed;
        dir->count = (size_t)n;
        dir->offset = 0;
    }

    size_t left = dir->count - dir->offset;
    if (left <= HEADER) goto malformed;
    const char *bytes = dir->buf + dir->offset;
    struct genrt_dirent64 record;
    memcpy(&record, bytes, HEADER);
    size_t size = record.d_reclen;
    if (size <= HEADER || size > left || size % ALIGNMENT) goto malformed;

    const char *name = bytes + HEADER;
    size_t len = strnlen(name, size - HEADER);
    if (!len || len == size - HEADER || memchr(name, '/', len)) goto malformed;
    if (len >= sizeof(dir->dirent.d_name)) {
        errno = EOVERFLOW;
        return NULL;
    }
    if (size - HEADER - len > ALIGNMENT) goto malformed;
    switch (record.d_type) {
    case GENRT_DT_CHR: dir->dirent.d_type = DT_CHR; break;
    case GENRT_DT_DIR: dir->dirent.d_type = DT_DIR; break;
    case GENRT_DT_BLK: dir->dirent.d_type = DT_BLK; break;
    case GENRT_DT_LNK: dir->dirent.d_type = DT_LNK; break;
    case GENRT_DT_REG: dir->dirent.d_type = DT_REG; break;
    case GENRT_DT_UNKNOWN: dir->dirent.d_type = DT_UNKNOWN; break;
    default: goto malformed;
    }
    dir->dirent.d_ino = record.d_ino;
    memcpy(dir->dirent.d_name, name, len + 1);
    dir->offset += size;
    return &dir->dirent;

malformed:
    errno = EIO;
    return NULL;
}
