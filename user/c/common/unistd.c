#include <stddef.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>
#include <genrt/raw.h>
#include "abi.h"

pid_t fork(void) {
    return genrt_result(genrt_syscall0(SYS_FORK));
}

int execve(const char *path, char *const argv[], char *const envp[]) {
    return genrt_result(genrt_syscall3(SYS_EXECVE, (long)path, (long)argv, (long)envp));
}

pid_t waitpid(pid_t pid, int *status, int options) {
    return genrt_result(genrt_syscall3(SYS_WAITPID, pid, (long)status, options));
}

_Noreturn void _exit(int status) {
    genrt_syscall1(SYS_EXIT, status);
    __builtin_unreachable();
}

_Static_assert(sizeof(struct timespec) == 16 && sizeof(time_t) == 8 &&
               offsetof(struct timespec, tv_nsec) == 8, "kernel timespec ABI");

int clock_nanosleep(clockid_t id, int flags, const struct timespec *req,
                    struct timespec *rem) {
    int clock = genrt_clock_id(id);
    int mode = genrt_sleep_flags(flags);
    if (clock < 0 || mode < 0) return EINVAL;
    long result = genrt_syscall4(SYS_CLOCK_NANOSLEEP, clock, mode, (long)req, (long)rem);
    return result < 0 ? genrt_errno(-result) : 0;
}

int nanosleep(const struct timespec *req, struct timespec *rem) {
    int error = clock_nanosleep(CLOCK_MONOTONIC, 0, req, rem);
    if (!error) return 0;
    errno = error;
    return -1;
}

int brk(void *addr) {
    long result = sys_brk((uintptr_t)addr);
    return genrt_result(result) < 0 ? -1 : 0;
}

void *sbrk(ptrdiff_t increment) {
    long result = sys_brk(0);
    if (genrt_result(result) < 0) return (void *)-1;
    uintptr_t old = (uintptr_t)result;
    if (increment == 0) return (void *)old;

    /* Unsigned subtraction also handles INTPTR_MIN. Never turn a shrink
     * to address zero into the raw syscall's successful query. */
    if (increment < 0) {
        if (0 - (uintptr_t)increment >= old) {
            errno = ENOMEM;
            return (void *)-1;
        }
    } else if ((uintptr_t)increment > UINTPTR_MAX - old) {
        errno = ENOMEM;
        return (void *)-1;
    }
    return brk((void *)(old + (uintptr_t)increment)) < 0 ? (void *)-1 : (void *)old;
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
