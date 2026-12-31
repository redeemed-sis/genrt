#include <signal.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>
#include <genrt/affinity.h>
#include <syscall.h>

/* The kernel coordinator is blocked on process_join. This is the only runnable
 * non-idle thread during each sleep: every wake must retain its immutable root.
 * The coordinator checks actual MMU write counts and final resource cleanup. */
int main(void) {
    volatile unsigned long guard = 0x12345678;
    /* The SMP coordinator exercises the same binary on a four-CPU guest.
     * CPU1 cannot exit until its parent has suspended inside waitpid. */
    if (sched_setforkaffinity(1) == 0) {
        pid_t child = fork();
        if (child == 0) return 37;
        int status = 0;
        if (child < 0 || waitpid(child, &status, 0) != child
            || !WIFEXITED(status) || WEXITSTATUS(status) != 37 || guard != 0x12345678)
            return 1;
        if (sched_setforkaffinity(1)) return 1;
        child = fork();
        if (child == 0) abort();
        return child < 0 || waitpid(child, &status, 0) != child
            || !WIFSIGNALED(status) || WTERMSIG(status) != SIGABRT || guard != 0x12345678;
    }
    const struct timespec duration = {.tv_sec = 0, .tv_nsec = 1000000};
    for (unsigned i = 0; i < 32; i++) {
        struct timespec before, after;
        if (genrt_syscall2(SYS_CLOCK_GETTIME, GENRT_CLOCK_MONOTONIC, (long)&before) != 0
            || nanosleep(&duration, 0) != 0
            || clock_gettime(CLOCK_MONOTONIC, &after) != 0
            || after.tv_sec < before.tv_sec
            || (after.tv_sec == before.tv_sec
                && after.tv_nsec - before.tv_nsec < duration.tv_nsec)
            || guard != 0x12345678) return 1;
    }
    // Grow past the former 4 MiB cap, shrink and leave pages owned at exit.
    // The coordinator checks the exact frame count after each reap.
    const intptr_t size = 5 * 1024 * 1024;
    unsigned char *base = sbrk(size);
    if (base == (void *)-1) return 1;
    volatile unsigned char *last = base + size - 1;
    if (*last != 0) return 1;
    *last = 42;
    if (*last != 42 || brk(base)) return 1;
    return !malloc(65536); // Leave a second TLSF pool live for the reaper.
}
