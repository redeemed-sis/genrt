#include <errno.h>
#include <stdint.h>
#include <time.h>
#include <sys/time.h>
#include <genrt/errno.h>
#include <genrt/raw.h>

static uint64_t frequency;
static uint64_t counter;

uint64_t genrt_counter_frequency(void) { return frequency; }
uint64_t genrt_counter_read(void) { return counter; }

int *test_errno(void) {
    static int value;
    return &value;
}

static struct timespec wall;
static long read_error;

long genrt_syscall2(long nr, long id, long ptr) {
    if (id != CLOCK_REALTIME || !ptr) __builtin_trap();
    if (nr == SYS_CLOCK_SETTIME) {
        wall = *(const struct timespec *)ptr;
    } else if (nr == SYS_CLOCK_GETTIME) {
        if (read_error) return read_error;
        *(struct timespec *)ptr = wall;
    } else {
        __builtin_trap();
    }
    return 0;
}

int main(void) {
    const uint64_t frequencies[] = {1, 3, 19200000, 62500000, UINT32_MAX};
    const uint64_t counters[] = {0, 1, 2, 999999999, UINT32_MAX, UINT64_MAX};
    for (unsigned f = 0; f < sizeof(frequencies) / sizeof(frequencies[0]); f++) {
        frequency = frequencies[f];
        for (unsigned c = 0; c < sizeof(counters) / sizeof(counters[0]); c++) {
            counter = counters[c];
            struct timespec value = {.tv_sec = -1, .tv_nsec = -1};
            int result = clock_gettime(CLOCK_MONOTONIC, &value);
            if (counter / frequency > INT64_MAX) {
                if (result != -1 || errno != EOVERFLOW || value.tv_sec != -1) return 1;
            } else if (result != 0
                       || (uint64_t)value.tv_sec != counter / frequency
                       || (uint64_t)value.tv_nsec
                              != (uint64_t)((__uint128_t)(counter % frequency)
                                            * 1000000000 / frequency)
                       || value.tv_nsec < 0 || value.tv_nsec >= 1000000000) {
                return 2;
            }
        }
        struct timespec resolution;
        if (clock_getres(CLOCK_MONOTONIC, &resolution) != 0
            || (uint64_t)resolution.tv_sec * 1000000000 + resolution.tv_nsec
                   != (1000000000 + frequency - 1) / frequency
            || clock_getres(CLOCK_MONOTONIC, 0) != 0) return 3;
    }
    int (*observe)(clockid_t, struct timespec *) = clock_gettime;
    struct timespec value = {.tv_sec = 42, .tv_nsec = 42};
    if (clock_gettime(77, &value) != -1 || errno != EINVAL
        || clock_getres(77, &value) != -1 || errno != EINVAL
        || observe(CLOCK_MONOTONIC, 0) != -1 || errno != EFAULT) return 4;
    frequency = 0;
    if (clock_gettime(CLOCK_MONOTONIC, &value) != -1 || errno != EINVAL
        || clock_getres(CLOCK_MONOTONIC, 0) != -1 || errno != EINVAL
        || value.tv_sec != 42 || value.tv_nsec != 42) return 5;
    frequency = UINT64_MAX;
    if (clock_gettime(CLOCK_MONOTONIC, &value) != -1 || errno != EINVAL) return 6;
    struct timespec set = {.tv_sec = INT64_C(4300000000), .tv_nsec = 999999999};
    struct timeval tv;
    if (clock_settime(CLOCK_REALTIME, &set)
        || clock_gettime(CLOCK_REALTIME, &value)
        || value.tv_sec != set.tv_sec || value.tv_nsec != set.tv_nsec
        || gettimeofday(&tv, (void *)1) || tv.tv_sec != set.tv_sec || tv.tv_usec != 999999)
        return 7;
    if (clock_settime(CLOCK_MONOTONIC, &set) != -1 || errno != EINVAL
        || clock_settime(CLOCK_REALTIME_COARSE, &set) != -1 || errno != EINVAL
        || gettimeofday(NULL, NULL) != -1 || errno != EFAULT) return 8;
    read_error = -GENRT_EOVERFLOW;
    if (gettimeofday(&tv, NULL) != -1 || errno != EOVERFLOW) return 9;
    return 0;
}
