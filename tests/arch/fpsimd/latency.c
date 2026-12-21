/* Compile this fixture and its support library with general registers only.
 * The same ELF must run on both kernels, including the one without FPEN. */
#include "affinity.h"
#include "protocol.h"
#include <genrt/counter.h>
#include <string.h>
#include <time.h>

enum { SAMPLES = 10000 };
static uint64_t ticks[SAMPLES];

static void report(const char *name) {
    /* Sort after collection; nearest-rank percentiles, no sample exclusion. */
    uint64_t total = 0;
    for (unsigned i = 0; i < SAMPLES; ++i) {
        uint64_t t = ticks[i];
        total += t;
        unsigned j = i;
        while (j && ticks[j - 1] > t) {
            ticks[j] = ticks[j - 1];
            --j;
        }
        ticks[j] = t;
    }
    printf("TICKS %s n=%u sum=%lu p50=%lu p95=%lu p99=%lu max=%lu\n",
           name, SAMPLES, (unsigned long)total, (unsigned long)ticks[4999],
           (unsigned long)ticks[9499], (unsigned long)ticks[9899],
           (unsigned long)ticks[SAMPLES - 1]);
}

static int svc(void) {
    for (unsigned i = 0; i < SAMPLES; ++i) {
        uint64_t a = genrt_counter_read();
        ticks[i] = genrt_counter_read() - a;
    }
    report("counter-pair");
    struct timespec result;
    for (unsigned i = 0; i < SAMPLES; ++i) {
        uint64_t a = genrt_counter_read();
        long rc = genrt_syscall2(SYS_CLOCK_GETTIME, CLOCK_MONOTONIC, (long)&result);
        ticks[i] = genrt_counter_read() - a;
        if (rc != 0) return 1;
    }
    report("clock-gettime");
    return 0;
}

static int measure(const char *mode) {
    if (!gtrt_affinity_is_only(0, 3)) return 1;
    if (!strcmp(mode, "svc")) return svc();
    if (!strcmp(mode, "irq")) {
        /* Mailbox notifications are bits, not a counted queue. Leave 2 us
         * in EL0 for delivery before posting again, outside the IRQ probes.
         * The kernel still checks that every requested IRQ was observed. */
        uint64_t gap = (genrt_counter_frequency() + 499999) / 500000;
        for (unsigned i = 0; i < SAMPLES; ++i) {
            if (genrt_syscall2(SYS_CLOCK_GETRES, CLOCK_MONOTONIC, 0) != 0) return 1;
            uint64_t start = genrt_counter_read();
            while (genrt_counter_read() - start < gap) {}
        }
        return 0;
    }
    if (!strcmp(mode, "idle")) {
        const struct timespec delay = {.tv_nsec = 50000};
        for (unsigned i = 0; i < SAMPLES; ++i) {
            if (nanosleep(&delay, NULL)) return 1;
        }
        return 0;
    }
    if (!strcmp(mode, "rr")) {
        uint64_t end = genrt_counter_read() + 3 * genrt_counter_frequency();
        pid_t child = fork();
        if (child < 0) return 1;
        while (genrt_counter_read() < end) {}
        if (!child) exit(0);
        int status = -1;
        return waitpid(child, &status, 0) != child || status != 0;
    }
    return 1;
}

int main(int argc, char **argv) {
    const char *producer = "pi-latency";
    if (argc != 2) return 1;
    gtrt_ready(producer, producer);
    gtrt_case_start(producer, argv[1]);
    printf("COUNTER hz=%lu\n", (unsigned long)genrt_counter_frequency());
    if (measure(argv[1])) gtrt_fail(producer, argv[1], "WORKLOAD");
    gtrt_pass(producer, argv[1]);
    gtrt_done(producer, producer);
}
