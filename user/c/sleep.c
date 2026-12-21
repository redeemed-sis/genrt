#include <stdint.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>

static int digit(char c) {
    return c >= '0' && c <= '9';
}

static int parse_duration(const char *text, struct timespec *duration) {
    const char *p = text;
    double seconds = 0.0;
    while (digit(*p)) {
        seconds = seconds * 10.0 + (*p++ - '0');
        if (seconds > UINT32_MAX) return 0;
    }

    /* Keep both fields exact: adding a small fraction to a large double
     * before splitting it into seconds and nanoseconds can lose digits. */
    double nanos = 0.0;
    if (*p == '.') {
        ++p;
        if (!digit(*p)) return 0;
        for (double place = 1e8; place >= 1.0 && digit(*p); place /= 10.0) {
            nanos += (*p++ - '0') * place;
        }
    } else if (p == text) {
        return 0;
    }
    if (*p != '\0' || (seconds == UINT32_MAX && nanos != 0.0)) return 0;

    duration->tv_sec = (time_t)seconds;
    duration->tv_nsec = (long)nanos;
    return 1;
}

int main(int argc, char **argv) {
    struct timespec duration;
    if (argc != 2 || !parse_duration(argv[1], &duration)) {
        dprintf(STDERR_FILENO, "usage: sleep <seconds[.fraction]>\n");
        return 2;
    }
    return nanosleep(&duration, NULL) == 0 ? 0 : 1;
}
