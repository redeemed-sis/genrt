#pragma once

#include <stdio.h>

#include "common/abi.h"
#include "mount_table.h"

static inline int mount_load(const char *command, const char *path, int fstab,
                             struct mount_table *table) {
    unsigned line = 0;
    int fd = open(path, O_RDONLY);
    int error = fd < 0 ? -errno : mount_table_read(table, fd, fstab, &line);
    if (error && line)
        dprintf(2, "%s: %s:%u: %s\n", command, path, line, strerror(-error));
    else if (error)
        dprintf(2, "%s: %s: %s\n", command, path, strerror(-error));
    return error;
}

static inline const char *mount_error(int raw) {
    return strerror(genrt_errno(-raw));
}
