#pragma once

#include <errno.h>
#include <fcntl.h>
#include <time.h>
#include <genrt/errno.h>

/* The raw ABI uses Linux numbers. Picolibc uses its own errno table. */
static inline int genrt_errno(int code) {
    switch (code) {
        case GENRT_EAGAIN: return EAGAIN;
        case GENRT_ENAMETOOLONG: return ENAMETOOLONG;
        case GENRT_ENOSYS: return ENOSYS;
        case GENRT_ENOTEMPTY: return ENOTEMPTY;
        case GENRT_EOVERFLOW: return EOVERFLOW;
        case GENRT_ENOTSUP: return ENOTSUP;
        case GENRT_ETIMEDOUT: return ETIMEDOUT;
        default: return code;
    }
}

static inline long genrt_result(long value) {
    if (value >= 0) return value;
    errno = genrt_errno((int)-value);
    return -1;
}

static inline int genrt_open_flags(int flags) {
    const int supported = O_ACCMODE | O_CREAT | O_EXCL | O_TRUNC | O_APPEND
                          | O_NONBLOCK | O_DIRECTORY | O_CLOEXEC;
    if ((flags & ~supported) || (flags & O_ACCMODE) == O_ACCMODE)
        return -GENRT_EINVAL;
    int raw = (flags & O_ACCMODE) == O_RDONLY ? 0 : (flags & O_ACCMODE) == O_WRONLY ? 1 : 2;
    if (flags & O_CREAT) raw |= 0100;
    if (flags & O_EXCL) raw |= 0200;
    if (flags & O_TRUNC) raw |= 01000;
    if (flags & O_APPEND) raw |= 02000;
    if (flags & O_NONBLOCK) raw |= 04000;
    if (flags & O_DIRECTORY) raw |= 0200000;
    if (flags & O_CLOEXEC) raw |= 02000000;
    return raw;
}

static inline int genrt_status_flags(int raw) {
    int flags = (raw & 3) == 0 ? O_RDONLY : (raw & 3) == 1 ? O_WRONLY : O_RDWR;
    if (raw & 02000) flags |= O_APPEND;
    if (raw & 04000) flags |= O_NONBLOCK;
    return flags;
}

static inline int genrt_clock_id(clockid_t id) {
    return id == CLOCK_MONOTONIC ? 1 : -GENRT_EINVAL;
}

static inline int genrt_sleep_flags(int flags) {
    return flags == 0 ? 0 : flags == TIMER_ABSTIME ? 1 : -GENRT_EINVAL;
}
