#pragma once

#include <stddef.h>
#include <string.h>
#include <unistd.h>
#include "syscall.h"

#define FILE_IO_SIZE 4096u

static inline int copy_to_stdout(int fd, char *buffer) {
    for (;;) {
        ssize_t count = read(fd, buffer, FILE_IO_SIZE);
        if (count <= 0) return count < 0 ? -1 : 0;
        for (size_t sent = 0; sent < (size_t)count;) {
            ssize_t n = write(STDOUT_FILENO, buffer + sent, (size_t)count - sent);
            if (n <= 0) return -1;
            sent += (size_t)n;
        }
    }
}

/* Consume one aligned, NUL-terminated record in a getdents64 batch. */
static inline const struct genrt_dirent64 *next_dirent(const char *buffer,
                                                       size_t count, size_t *offset) {
    const size_t header = offsetof(struct genrt_dirent64, d_name);
    if (count - *offset <= header) return NULL;
    const struct genrt_dirent64 *entry = (const struct genrt_dirent64 *)(buffer + *offset);
    size_t size = entry->d_reclen;
    if (size <= header || size % 8 != 0 || size > count - *offset
        || strnlen(entry->d_name, size - header) == size - header) return NULL;
    *offset += size;
    return entry;
}
