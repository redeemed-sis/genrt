#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>

static unsigned calls, collisions;
static bool directory;
static int failure;
static char previous[64];

static int create(const char *path) {
    assert(strlen(path) < sizeof(previous));
    assert(!strchr(path, 'X'));
    assert(!calls || strcmp(previous, path));
    strcpy(previous, path);
    ++calls;
    if (calls > collisions && !failure) return 0; /* fd 0 is valid too. */
    errno = calls <= collisions ? EEXIST : failure;
    return -1;
}

int __wrap_open(const char *path, int flags, ...) {
    assert(!directory);
    assert(flags == (O_CREAT | O_EXCL | O_RDWR));
    va_list args;
    va_start(args, flags);
    assert(va_arg(args, mode_t) == 0600);
    va_end(args);
    return create(path);
}

int __wrap_mkdir(const char *path, mode_t mode) {
    assert(directory);
    assert(mode == 0700);
    return create(path);
}

int main(void) {
    char short_name[] = "file-XXXXX", suffix[] = "XXXXXX.txt";
    assert(mkstemp(short_name) == -1 && errno == EINVAL);
    assert(!mkdtemp(suffix) && errno == EINVAL && calls == 0);

    char file[] = "XXXXXX";
    collisions = 2;
    assert(mkstemp(file) == 0 && calls == 3 && !strcmp(file, previous));
    assert(strlen(file) == sizeof(file) - 1);

    char dir[] = "parent/name-XXXXXXXX";
    directory = true;
    calls = 0;
    assert(mkdtemp(dir) == dir && calls == 3 && !strcmp(dir, previous));
    assert(!strncmp(dir, "parent/name-", 12) && strlen(dir) == sizeof(dir) - 1);

    char bad[] = "file-XXXXXX";
    directory = false;
    calls = 0;
    failure = EIO;
    assert(mkstemp(bad) == -1 && errno == EIO && calls == 3);

    char full[] = "dir-XXXXXX";
    directory = true;
    calls = 0;
    collisions = TMP_MAX;
    assert(!mkdtemp(full) && errno == EEXIST && calls == TMP_MAX);
    return 0;
}
