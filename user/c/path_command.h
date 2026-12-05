#pragma once

#include <stdio.h>
#include <unistd.h>

static int path_command(const char *name, int argc, char **argv,
                        int (*operation)(const char *)) {
    if (argc != 2) {
        dprintf(STDERR_FILENO, "usage: %s PATH\n", name);
        return 2;
    }
    int rc = operation(argv[1]);
    if (!rc) return 0;
    const char *why;
    switch (-rc) {
    case GENRT_ENOENT: why = "not found"; break;
    case GENRT_EEXIST: why = "already exists"; break;
    case GENRT_ENOTDIR: why = "not a directory"; break;
    case GENRT_EISDIR: why = "is a directory"; break;
    case GENRT_ENOTEMPTY: why = "directory not empty"; break;
    case GENRT_EBUSY: why = "in use"; break;
    case GENRT_EROFS: why = "read-only filesystem"; break;
    case GENRT_EINVAL: why = "invalid path"; break;
    case GENRT_ENOSPC: why = "no space left"; break;
    case GENRT_EIO: why = "I/O error"; break;
    default: why = "operation failed"; break;
    }
    dprintf(STDERR_FILENO, "%s: %s: %s (%d)\n", name, argv[1], why, rc);
    return 1;
}
