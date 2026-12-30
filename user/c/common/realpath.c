#include <limits.h>
#include <stdlib.h>
#include <genrt/raw.h>
#include "abi.h"

_Static_assert(PATH_MAX == GENRT_PATH_MAX + 1, "realpath buffer includes NUL");

char *realpath(const char *restrict path, char *restrict resolved_path) {
    /* Resolve once: probing for a length first could observe a different binding. */
    char *result = resolved_path ? resolved_path : malloc(PATH_MAX);
    if (!result) return NULL;
    long bytes = genrt_syscall3(SYS_REALPATH, (long)path, (long)result, PATH_MAX);
    if (bytes < 0) {
        if (!resolved_path) free(result);
        errno = genrt_errno((int)-bytes);
        return NULL;
    }
    return result;
}
