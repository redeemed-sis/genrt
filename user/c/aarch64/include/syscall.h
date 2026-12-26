#pragma once

#include <errno.h>
#include <fcntl.h>
#include <genrt/limits.h>
#include <genrt/raw.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

#define GENRT_DT_UNKNOWN 0
#define GENRT_DT_CHR 2
#define GENRT_DT_DIR 4
#define GENRT_DT_BLK 6
#define GENRT_DT_REG 8

struct genrt_dirent64 {
    unsigned long long d_ino;
    long long d_off;
    unsigned short d_reclen;
    unsigned char d_type;
    char d_name[];
};

long getdents64(int fd, void *dirp, size_t count);

/* Positive milliseconds per raw read, TX queue admission, and open.
 * A timed-out write queued nothing and may be retried on this FD.
 * A busy UART returns -EBUSY immediately; open_ms bounds prior TX drain. */
static inline int genrt_uart_open(int read_ms, int write_ms, int open_ms) {
    return (int)genrt_syscall3(SYS_UART_OPEN, read_ms, write_ms, open_ms);
}

static inline int sched_setforkaffinity(int cpu) {
    return (int)genrt_syscall1(SYS_SCHED_SETFORKAFFINITY, cpu);
}
