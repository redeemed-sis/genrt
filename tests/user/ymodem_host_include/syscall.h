/* Linux test adapter for the production YMODEM utilities. The connected
 * terminal is stdin; file descriptors retain ordinary host filesystem I/O. */
#pragma once
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>
static int line = -1;
static inline int fault(const char *name) {
    const char *selected = getenv("YM_TEST_FAULT");
    return selected && !strcmp(selected, name);
}
static inline int h_open(const char *path, int flags, ...) {
    if (!strcmp(path, "/dev/uart0") || !strcmp(path, "/dev/uart1")) {
        if (flags != (O_RDWR | O_NONBLOCK)) { errno = EINVAL; return -1; }
        line = dup(0);
        if (line >= 0 && fcntl(line, F_SETFL, O_NONBLOCK) < 0) abort();
        return line;
    }
    if (!(flags & O_CREAT)) return open(path, flags);
    va_list ap;
    va_start(ap, flags);
    int mode = va_arg(ap, int);
    va_end(ap);
    return open(path, flags, mode);
}
static inline int h_fstat(int fd, struct stat *st) {
    if (fd != line) return fstat(fd, st);
    *st = (struct stat){.st_mode = S_IFCHR, .st_rdev = makedev(4, 0)};
    return 0;
}
static inline int h_poll(struct pollfd *p, nfds_t n, int ms) {
    if (n != 1 || p->fd != line || ms <= 0 ||
        ms > (p->events == POLLIN ? 3000 : 1000)) abort();
    if (fault("late") && p->events == POLLOUT) {
        usleep(ms * 1000);
        p->revents = POLLOUT;
        return 1;
    }
    if (getenv("YM_TEST_FAULT") && p->events == POLLIN) {
        int limit = fault("timeout") ? 10 : fault("retry") ? 300 : 750;
        if (ms > limit) ms = limit;
    }
    return poll(p, n, ms);
}
static inline ssize_t h_read(int fd, void *p, size_t n) {
    ssize_t r = read(fd, p, n > 47 ? 47 : n);
    return r;
}
static inline ssize_t h_write(int fd, const void *p, size_t n) {
    if (fd != line && fault("nospace")) { errno = ENOSPC; return -1; }
    ssize_t r = write(fd, p, n > 37 ? 37 : n); return r;
}
static inline int h_sync(int fd) { return fault("sync") ? (errno = EIO, -1) : fsync(fd); }
#define open h_open
#define fstat h_fstat
#define poll h_poll
#define fsync h_sync
#define read h_read
#define write h_write
