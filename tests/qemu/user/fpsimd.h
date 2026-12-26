#pragma once

#include <arm_neon.h>
#include <genrt/counter.h>
#include <string.h>

struct fp_bank {
    uint64_t lanes[64];
    uint64_t fpcr, fpsr;
};

_Static_assert(sizeof(struct fp_bank) == 528, "assembly probe layout");
struct fp_bank entry_bank;
static const struct fp_bank zero_bank;
static struct fp_bank expected, observed;

__asm__(".include \"tests/qemu/user/fpsimd.s\"");
extern long fp_probe(long, long, long, long, long, const struct fp_bank *, struct fp_bank *);

static void fp_pattern(unsigned seed) {
    for (unsigned i = 0; i < 64; ++i) {
        expected.lanes[i] = ((uint64_t)(seed + i) << 32) | (seed * 64 + i);
    }
    expected.fpcr = (1 + seed % 3) << 22; /* Non-default rounding mode. */
    expected.fpsr = (1 << 27) | (seed & 31); /* QC and cumulative flags. */
}

static int fp_preserved(void) {
    return memcmp(&expected, &observed, sizeof(expected)) == 0;
}

static int fp_calculations(void) {
    volatile float f = 1.5f;
    volatile double d = 0.125;
    volatile uint32x4_t a = {1, 2, 3, 4};
    volatile uint32x4_t b = {9, 8, 7, 6};
    volatile uint32x4_t sum = vaddq_u32(a, b);
    return f * f == 2.25f && d + d == 0.25
        && sum[0] == 10 && sum[1] == 10 && sum[2] == 10 && sum[3] == 10;
}

static void fp_lifecycle(char *image) {
    const char *name = "fpsimd-lifecycle";
    gtrt_case_start(producer, name);
    if (memcmp(&entry_bank, &zero_bank, sizeof(entry_bank)) || !fp_calculations()) {
        gtrt_fail(producer, name, "FIRST_ENTRY");
    }
    for (unsigned cpu = 0; cpu < 4; ++cpu) {
        if (sched_setforkaffinity(cpu) != 0) gtrt_fail(producer, name, "SET");
        fp_pattern(1 + cpu);
        // Both CPU0 threads must enter their nonblocking probes before the
        // same deadline, and neither may leave until it passes. Without
        // preemption the second one necessarily arrives too late.
        uint64_t deadline = genrt_counter_read() + genrt_counter_frequency() / 2;
        long child = fp_probe(0, 0, 0, 0, SYS_FORK, &expected, &observed);
        if (child < 0 || !fp_preserved()) {
            if (child == 0) exit(90);
            gtrt_fail(producer, name, "FORK");
        }
        fp_pattern((child ? 8 : 16) + cpu);
        if (cpu == 0) {
            long entered = fp_probe(deadline, 0, 0, 0, -1, &expected, &observed);
            if (!entered || !fp_preserved()) {
                if (!child) exit(91);
                gtrt_fail(producer, name, "PREEMPT");
            }
        }
        if (child == 0) {
            struct timespec time;
            const struct timespec delay = {.tv_nsec = 2000000};
            char *argv[] = {image, "--fp-exec", NULL};
            if (!gtrt_affinity_is_only(0, cpu) || !fp_calculations()) exit(92);
            if (fp_probe(GENRT_CLOCK_MONOTONIC, (long)&time, 0, 0, SYS_CLOCK_GETTIME,
                         &expected, &observed) != 0 || !fp_preserved()) exit(93);
            if (fp_probe(GENRT_CLOCK_MONOTONIC, 0, (long)&delay, 0, SYS_CLOCK_NANOSLEEP,
                         &expected, &observed) != 0 || !fp_preserved()) exit(94);
            if (fp_probe((long)"/missing", (long)argv, 0, 0, SYS_EXECVE,
                         &expected, &observed) >= 0 || !fp_preserved()) exit(95);
            fp_probe((long)image, (long)argv, 0, 0, SYS_EXECVE, &expected, &observed);
            exit(96);
        }
        int status = -1;
        if (fp_probe(child, (long)&status, 0, 0, SYS_WAITPID, &expected, &observed)
                != child || !fp_preserved()) gtrt_fail(producer, name, "WAITPID");
        if (!WIFEXITED(status) || WEXITSTATUS(status)) gtrt_fail(producer, name, "CHILD");
    }
    gtrt_pass(producer, name);
}
