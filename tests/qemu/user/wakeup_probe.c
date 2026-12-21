#include <stdlib.h>
#include <time.h>
#include <unistd.h>

/* The kernel coordinator is blocked on process_join. This is the only runnable
 * non-idle thread during each sleep: every wake must retain its immutable root.
 * The coordinator checks actual MMU write counts and final resource cleanup. */
int main(void) {
    volatile unsigned long guard = 0x12345678;
    const struct timespec duration = {.tv_sec = 0, .tv_nsec = 1000000};
    for (unsigned i = 0; i < 32; i++) {
        struct timespec before, after;
        if (genrt_syscall2(SYS_CLOCK_GETTIME, CLOCK_MONOTONIC, (long)&before) != 0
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
