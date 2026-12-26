#pragma once

#include <errno.h>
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
    switch (errno) {
    case ENOENT: why = "not found"; break;
    case EEXIST: why = "already exists"; break;
    case ENOTDIR: why = "not a directory"; break;
    case EISDIR: why = "is a directory"; break;
    case ENOTEMPTY: why = "directory not empty"; break;
    case EBUSY: why = "in use"; break;
    case EROFS: why = "read-only filesystem"; break;
    case EINVAL: why = "invalid path"; break;
    case ENOSPC: why = "no space left"; break;
    case EIO: why = "I/O error"; break;
    default: why = "operation failed"; break;
    }
    dprintf(STDERR_FILENO, "%s: %s: %s (%d)\n", name, argv[1], why, -errno);
    return 1;
}
