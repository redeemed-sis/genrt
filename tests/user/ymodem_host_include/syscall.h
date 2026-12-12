/* Linux test adapter for the production YMODEM utilities. The connected
 * terminal is stdin; file descriptors retain ordinary host filesystem I/O. */
#pragma once
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#define GENRT_EIO EIO
#define GENRT_ENOTSUP ENOTSUP
#define GENRT_EINVAL EINVAL
#define GENRT_EOVERFLOW EOVERFLOW
#define GENRT_ETIMEDOUT ETIMEDOUT
static int line;
static inline int fault(const char *name) {
    const char *selected = getenv("YM_TEST_FAULT");
    return selected && !strcmp(selected, name);
}
static int read_timeout_ms;
static inline int genrt_uart_open(int read_ms, int write_ms, int open_ms) {
    if (read_ms <= 0 || write_ms <= 0 || open_ms <= 0) return -EINVAL;
    read_timeout_ms = read_ms;
    line = dup(0);
    return line;
}
static inline int h_open(const char *p, int flags) {
    int r = open(p, flags, 0600); return r < 0 ? -errno : r;
}
static inline ssize_t h_read(int fd, void *p, size_t n) {
    if (fd == line) {
        struct pollfd f = {fd, POLLIN, 0};
        /* Real rb may wait two seconds before responding. Only scripted
         * fault tests compress the production three-second RX deadline. */
        int timeout = !getenv("YM_TEST_FAULT") ? read_timeout_ms
                    : fault("timeout") ? 10 : fault("retry") ? 300 : 750;
        if (poll(&f, 1, timeout) == 0)
            return -ETIMEDOUT;
    }
    ssize_t r = read(fd, p, n > 47 ? 47 : n);
    return r < 0 ? -errno : r;
}
static inline ssize_t h_write(int fd, const void *p, size_t n) {
    if (fd != line && fault("nospace")) return -ENOSPC;
    ssize_t r = write(fd, p, n > 37 ? 37 : n); return r < 0 ? -errno : r;
}
static inline int h_sync(int fd) { return fault("sync") ? -EIO : fsync(fd); }
#define fsync h_sync
#define read h_read
#define write h_write
#define open h_open
