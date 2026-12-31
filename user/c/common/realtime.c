#include <genrt/raw.h>
#include <sys/time.h>
#include "abi.h"

int genrt_realtime_read(struct timespec *tp) {
    return genrt_result(genrt_syscall2(SYS_CLOCK_GETTIME, CLOCK_REALTIME, (long)tp));
}

int clock_settime(clockid_t id, const struct timespec *tp) {
    if (id != CLOCK_REALTIME) {
        errno = EINVAL;
        return -1;
    }
    return genrt_result(genrt_syscall2(SYS_CLOCK_SETTIME, id, (long)tp));
}

int gettimeofday(struct timeval *restrict tv, void *restrict tz) {
    (void)tz; /* Obsolete. Picolibc applies TZ during calendar conversion. */
    if (!tv) {
        errno = EFAULT;
        return -1;
    }
    struct timespec now;
    if (genrt_realtime_read(&now) < 0) return -1;
    tv->tv_sec = now.tv_sec;
    tv->tv_usec = now.tv_nsec / 1000;
    return 0;
}
