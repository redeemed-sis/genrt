#include <unistd.h>
#include <time.h>
#include "syscall.h"

int brk(void *addr) {
    long result = sys_brk((uintptr_t)addr);
    return result < 0 ? (int)result : 0;
}

void *sbrk(intptr_t increment) {
    long result = sys_brk(0);
    if (result < 0) return (void *)-1;
    uintptr_t old = (uintptr_t)result;
    if (increment == 0) return (void *)old;

    /* Unsigned subtraction also handles INTPTR_MIN. Never turn a shrink
     * to address zero into the raw syscall's successful query. */
    if (increment < 0) {
        if (0 - (uintptr_t)increment >= old) return (void *)-1;
    } else if ((uintptr_t)increment > UINTPTR_MAX - old) {
        return (void *)-1;
    }
    return sys_brk(old + (uintptr_t)increment) < 0 ? (void *)-1 : (void *)old;
}

unsigned int sleep(unsigned int seconds) {
    const struct timespec duration = {
        .tv_sec = (time_t)seconds,
        .tv_nsec = 0,
    };
    return nanosleep(&duration, NULL) == 0 ? 0 : seconds;
}

int usleep(useconds_t usec) {
    const struct timespec duration = {
        .tv_sec = (time_t)(usec / 1000000u),
        .tv_nsec = (long)(usec % 1000000u) * 1000L,
    };
    return nanosleep(&duration, NULL);
}
