#pragma once

#include <sys/time.h>

/* Bound the lower-precision readers by two nanosecond samples. */
static int wall_readers(time_t epoch) {
    struct timespec before, after;
    struct timeval tv;
    time_t stored;
    if (clock_gettime(CLOCK_REALTIME, &before) || gettimeofday(&tv, (void *)1))
        return 0;
    time_t seconds = time(&stored);
    if (clock_gettime(CLOCK_REALTIME, &after)) return 0;
    return before.tv_sec >= epoch && after.tv_sec < epoch + 10
        && tv.tv_sec >= before.tv_sec && tv.tv_sec <= seconds
        && tv.tv_usec >= 0 && tv.tv_usec < 1000000
        && (tv.tv_sec != before.tv_sec || tv.tv_usec >= before.tv_nsec / 1000)
        && (tv.tv_sec != after.tv_sec || tv.tv_usec <= after.tv_nsec / 1000)
        && stored == seconds && seconds <= after.tv_sec;
}

static int calendar_boundary(void) {
    time_t last = 946684799;
    struct tm *tm = localtime(&last);
    char text[48];
    if (!tm || !strftime(text, sizeof(text), "%Y-%m-%d %H:%M:%S", tm)
        || strcmp(text, "1999-12-31 23:59:59") || mktime(tm) != last)
        return 0;
    if (setenv("TZ", "UTC0", 1)) return 0;
    tzset();
    time_t next = last + 1;
    tm = localtime(&next);
    if (!tm || !strftime(text, sizeof(text), "%Y-%m-%d %H:%M:%S %Z", tm)
        || strcmp(text, "2000-01-01 00:00:00 UTC") || mktime(tm) != next)
        return 0;
    if (unsetenv("TZ")) return 0;
    tzset();
    return 1;
}

/* Elapsed monotonic time since before either set bounds the age of
 * every valid snapshot, including its fractional part. */
static int matches_anchor(struct timespec wall, struct timespec anchor,
                          struct timespec start, struct timespec end) {
    if (timespec_before(&wall, &anchor)) return 0;
    anchor.tv_sec += end.tv_sec - start.tv_sec;
    anchor = timespec_add_ns(anchor, end.tv_nsec - start.tv_nsec + 1);
    if (anchor.tv_nsec < 0) {
        anchor.tv_sec--;
        anchor.tv_nsec += 1000000000;
    }
    return !timespec_before(&anchor, &wall);
}

static int await_wall(struct timespec start, struct timespec old, struct timespec next) {
    struct timespec wall, end;
    do {
        if (clock_gettime(CLOCK_REALTIME, &wall) || clock_gettime(CLOCK_MONOTONIC, &end)
            || wall.tv_nsec < 0 || wall.tv_nsec >= 1000000000) return 0;
        if (matches_anchor(wall, next, start, end)) return 1;
    } while (end.tv_sec - start.tv_sec < 5 && matches_anchor(wall, old, start, end));
    return 0;
}

static void realtime_clock(void) {
    enum { exchanges = 128 };
    const char *name = "realtime-clock";
    const struct timespec past = {.tv_sec = 946684800, .tv_nsec = 125000000};
    const struct timespec future = {.tv_sec = 4300000000L, .tv_nsec = 625000000};
    struct timespec wall, mono, res, raw;
    gtrt_case_start(producer, name);
    if (clock_gettime(CLOCK_REALTIME, &wall) || clock_gettime(CLOCK_MONOTONIC, &mono)
        || wall.tv_sec < 0 || timespec_before(&mono, &wall)
        || clock_getres(CLOCK_REALTIME, &res) || clock_getres(CLOCK_REALTIME, NULL)
        || genrt_syscall2(SYS_CLOCK_GETRES, CLOCK_REALTIME, (long)&raw)
        || raw.tv_sec != res.tv_sec || raw.tv_nsec != res.tv_nsec)
        gtrt_fail(producer, name, "BOOT");
    if (!calendar_boundary()) gtrt_fail(producer, name, "CALENDAR");

    if (clock_gettime(CLOCK_MONOTONIC, &mono)
        || clock_settime(CLOCK_REALTIME, &future) || !wall_readers(future.tv_sec)
        || sched_setforkaffinity(1)) gtrt_fail(producer, name, "FORWARD");
    pid_t child = fork();
    if (!child) {
        if (!gtrt_affinity_is_only(0, 1) || !wall_readers(future.tv_sec)) _exit(1);
        /* Each update must be observed and acknowledged by the other CPU. */
        for (int i = 0; i < exchanges; ++i)
            if (clock_settime(CLOCK_REALTIME, &past) || !await_wall(mono, past, future))
                _exit(2);
        _exit(clock_settime(CLOCK_REALTIME, &past) || !wall_readers(past.tv_sec));
    }
    if (child < 0) gtrt_fail(producer, name, "FORK");
    for (int i = 0; i < exchanges; ++i)
        if (!await_wall(mono, future, past) || clock_settime(CLOCK_REALTIME, &future))
            gtrt_fail(producer, name, "SNAPSHOT");
    if (!wait_for_exit(child, 0) || !wall_readers(past.tv_sec))
        gtrt_fail(producer, name, "BACKWARD");

    const struct timespec invalid[] = {{-1, 0}, {0, -1}, {0, 1000000000}};
    for (size_t i = 0; i < sizeof(invalid) / sizeof(*invalid); ++i)
        if (clock_settime(CLOCK_REALTIME, &invalid[i]) != -1 || errno != EINVAL)
            gtrt_fail(producer, name, "RANGE");
    if (clock_settime(CLOCK_MONOTONIC, &future) != -1 || errno != EINVAL
        || clock_settime(77, &future) != -1 || errno != EINVAL
        || clock_settime(CLOCK_REALTIME, (const struct timespec *)1) != -1 || errno != EFAULT
        || clock_gettime(CLOCK_REALTIME, NULL) != -1 || errno != EFAULT
        || genrt_syscall2(SYS_CLOCK_SETTIME, CLOCK_MONOTONIC, (long)&future) != -GTRT_EINVAL
        || clock_nanosleep(CLOCK_REALTIME, TIMER_ABSTIME, &past, NULL) != EINVAL
        || !wall_readers(past.tv_sec))
        gtrt_fail(producer, name, "REJECT");
    gtrt_pass(producer, name);
}
