#include <errno.h>
#include <fcntl.h>
#include <genrt/limits.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>

static int create_temporary(char *path, bool directory) {
    size_t end = strnlen(path, GENRT_PATH_MAX + 1);
    if (end > GENRT_PATH_MAX) {
        errno = ENAMETOOLONG;
        return -1;
    }
    size_t start = end;
    while (start && path[start - 1] == 'X') --start;
    if (end - start < 6) {
        errno = EINVAL;
        return -1;
    }

    /* The clock varies the starting name, but does not make it secret.
     * Only exclusive creation decides whether a candidate is available. */
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now) < 0) return -1;
    uint64_t first = (uint64_t)now.tv_sec * UINT64_C(1000000000) + now.tv_nsec;
    static const char digits[] = "0123456789abcdefghijklmnopqrstuvwxyz";
    const unsigned radix = sizeof(digits) - 1;
    for (unsigned attempt = 0; attempt < TMP_MAX; ++attempt) {
        uint64_t value = first + attempt;
        for (size_t i = end; i > start; ) {
            path[--i] = digits[value % radix];
            value /= radix;
        }
        int result = directory ? mkdir(path, 0700)
                               : open(path, O_RDWR | O_CREAT | O_EXCL, (mode_t)0600);
        if (result >= 0 || errno != EEXIST) return result;
    }
    errno = EEXIST;
    return -1;
}

int mkstemp(char *path) {
    return create_temporary(path, false);
}

char *mkdtemp(char *path) {
    return create_temporary(path, true) == 0 ? path : NULL;
}
