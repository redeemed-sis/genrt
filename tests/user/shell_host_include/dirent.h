#pragma once

/* Mirror Picolibc's public layout for the host fixture; guest tests use
 * the actual pinned headers. Keep every stream call out of the host libc. */
#include <sys/types.h>

#define DT_BLK 1
#define DT_CHR 2
#define DT_REG 6
#define DT_LNK 5
#define DT_DIR 3
#define DT_UNKNOWN 0
struct dirent {
    ino_t d_ino;
    unsigned char d_type;
    char d_name[256];
};
typedef struct {
    int fd;
    size_t offset, count;
    struct dirent dirent;
    _Alignas(8) char buf[512];
} DIR;

#define opendir shell_test_opendir
#define fdopendir shell_test_fdopendir
#define readdir shell_test_readdir
#define closedir shell_test_closedir
#define dirfd shell_test_dirfd
#define rewinddir shell_test_rewinddir

DIR *opendir(const char *path);
DIR *fdopendir(int fd);
struct dirent *readdir(DIR *dir);
int closedir(DIR *dir);
int dirfd(DIR *dir);
void rewinddir(DIR *dir);
