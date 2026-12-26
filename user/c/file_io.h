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
