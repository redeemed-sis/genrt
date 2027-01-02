#include <errno.h>
#include <signal.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>
#include <genrt/affinity.h>
#include <genrt/futex.h>
#include <sys/mman.h>
#include <syscall.h>

/* The SMP kernel counts every SVC between these mapping calls. State 0
 * means free, 1 owned, 2 owned with potential sleepers. */
static int uncontended_lock(void) {
    _Atomic uint32_t *lock = mmap(NULL, sizeof(*lock), PROT_READ | PROT_WRITE,
                                   MAP_SHARED | MAP_ANON, -1, 0);
    if (lock == MAP_FAILED) return 1;
    for (unsigned i = 0; i < 1024; ++i) {
        uint32_t free = 0;
        if (!atomic_compare_exchange_strong_explicit(lock, &free, 1, memory_order_acquire,
                                                     memory_order_relaxed)) {
            while (atomic_exchange_explicit(lock, 2, memory_order_acquire)) {
                if (futex_wait(lock, 2, NULL) && errno != EAGAIN) return 1;
            }
        }
        if (atomic_exchange_explicit(lock, 0, memory_order_release) == 2 &&
            futex_wake(lock, 1) < 0) return 1;
    }
    return munmap(lock, sizeof(*lock));
}

/* Keep the second page as evidence that the peer's wake finished during
 * the first page's wait. The SMP kernel gates that wake on parent block. */
static int recycled_address(void) {
    size_t page = GENRT_PAGE_SIZE;
    int flags = MAP_SHARED | MAP_ANON, rw = PROT_READ | PROT_WRITE;
    _Atomic uint32_t *p = mmap(NULL, 2 * page, rw, flags, -1, 0);
    if (p == MAP_FAILED || sched_setforkaffinity(3)) return 1;
    _Atomic uint32_t *ack = p + page / sizeof(*p);
    pid_t child = fork();
    if (child == 0) {
        if (munmap(p, page) || mmap(p, page, rw, flags, -1, 0) != p ||
            futex_wake(p, UINT32_MAX) != 0) _exit(1);
        atomic_store_explicit(ack, 1, memory_order_release);
        _exit(0);
    }
    struct timespec end;
    int status;
    if (child < 0 || clock_gettime(CLOCK_MONOTONIC, &end)) return 1;
    end.tv_sec++;
    return futex_wait(p, 0, &end) != -1 || errno != ETIMEDOUT ||
           !atomic_load_explicit(ack, memory_order_acquire) ||
           waitpid(child, &status, 0) != child || status || munmap(p, 2 * page);
}

/* The kernel coordinator is blocked on process_join. This is the only runnable
 * non-idle thread during each sleep: every wake must retain its immutable root.
 * The coordinator checks actual MMU write counts and final resource cleanup. */
int main(void) {
    volatile unsigned long guard = 0x12345678;
    /* The SMP coordinator exercises the same binary on a four-CPU guest.
     * CPU1 cannot exit until an exact join. CPU2 cannot exit until wait()
     * blocks, so picking the first live child would deadlock this probe. */
    if (sched_setforkaffinity(1) == 0) {
        if (uncontended_lock()) return 1;
        pid_t first = fork();
        if (first == 0) return 37;
        if (first < 0 || sched_setforkaffinity(2)) return 1;
        pid_t second = fork();
        if (second == 0) return 42;
        int status = 0;
        if (second < 0 || wait(&status) != second
            || !WIFEXITED(status) || WEXITSTATUS(status) != 42
            || waitpid(first, &status, 0) != first
            || !WIFEXITED(status) || WEXITSTATUS(status) != 37 || guard != 0x12345678
            || wait(&status) != -1 || errno != ECHILD)
            return 1;
        if (sched_setforkaffinity(1)) return 1;
        pid_t child = fork();
        if (child == 0) abort();
        if (child < 0 || waitpid(child, &status, 0) != child
            || !WIFSIGNALED(status) || WTERMSIG(status) != SIGABRT || guard != 0x12345678)
            return 1;
        if (recycled_address()) return 1;
        /* CPU3 may only set the wall clock while CPU0 is asleep. Check
         * both the original monotonic deadline and the new calendar time
         * before entering any other blocking call. */
        struct timespec deadline, actual, wall;
        const struct timespec jump = {.tv_sec = 1700000000};
        if (sched_setforkaffinity(3) || clock_gettime(CLOCK_MONOTONIC, &deadline)) return 1;
        deadline.tv_nsec += 500000000;
        if (deadline.tv_nsec >= 1000000000) {
            deadline.tv_sec++;
            deadline.tv_nsec -= 1000000000;
        }
        child = fork();
        if (child == 0) {
            return clock_settime(CLOCK_REALTIME, &jump)
                || clock_gettime(CLOCK_MONOTONIC, &actual)
                || actual.tv_sec > deadline.tv_sec
                || (actual.tv_sec == deadline.tv_sec && actual.tv_nsec >= deadline.tv_nsec);
        }
        if (child < 0 || clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &deadline, NULL)
            || clock_gettime(CLOCK_MONOTONIC, &actual)
            || actual.tv_sec < deadline.tv_sec
            || (actual.tv_sec == deadline.tv_sec && actual.tv_nsec < deadline.tv_nsec)
            || clock_gettime(CLOCK_REALTIME, &wall) || wall.tv_sec < jump.tv_sec
            || waitpid(child, &status, 0) != child || status != 0)
            return 1;
        /* The kernel fixture delays this wait(NULL) until CPU3 has exited. */
        if (sched_setforkaffinity(3)) return 1;
        child = fork();
        if (child == 0) return 0;
        return child < 0 || wait(NULL) != child;
    }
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
