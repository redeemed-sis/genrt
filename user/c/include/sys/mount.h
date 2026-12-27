#pragma once

#include <syscall.h>

#define MS_RDONLY 1UL

/* Supports partition paths, absolute existing directories, vfat/fat32,
 * 0/MS_RDONLY and NULL data. Returns zero or direct negative errno. */
static inline int mount(const char *source, const char *target,
                        const char *filesystemtype, unsigned long mountflags,
                        const void *data) {
    return (int)genrt_syscall5(SYS_MOUNT, (long)source, (long)target,
                             (long)filesystemtype, (long)mountflags, (long)data);
}

/* Unmount by target. Returns zero or direct negative errno, like mount(). */
int umount(const char *target);

/* For device lookup through /proc/mounts: refuse a replacement source. */
int genrt_umount_source(const char *target, const char *source);
