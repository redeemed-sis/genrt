#include <stdint.h>
#include <syscall.h>
/* Run from a writable FAT directory. Never replace an existing file. */
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

enum { TOTAL = 256 * 1024, BULK = 64 * 1024 };
static unsigned char expected[TOTAL], actual[TOTAL];

static uint64_t now(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t) != 0) _exit(1);
    return (uint64_t)t.tv_sec * 1000000000 + (uint64_t)t.tv_nsec;
}

static int transfer(int fd, size_t size, int reading) {
    for (size_t at = 0; at < TOTAL; at += size) {
        ssize_t n = reading ? read(fd, actual + at, size) : write(fd, expected + at, size);
        if (n != (ssize_t)size) return -1;
    }
    return 0;
}

static int verify(int fd) {
    return lseek(fd, 0, SEEK_SET) == 0 && transfer(fd, BULK, 1) == 0
        && memcmp(expected, actual, TOTAL) == 0;
}

static int measure(int fd, size_t size, uint64_t elapsed[3]) {
    /* An EOF read grows the OFD staging area outside the timed interval. */
    if (read(fd, actual, size) != 0) return -1;
    for (int phase = 0; phase < 3; phase++) {
        if (phase < 2) {
            for (size_t i = 0; i < TOTAL; i++)
                expected[i] = (unsigned char)(i * 37 + (i >> 9) + (i % 2) * (i >> 17) + phase);
        } else {
            memset(actual, 0, TOTAL);
        }
        if (lseek(fd, 0, SEEK_SET) != 0) return -1;
        uint64_t start = now();
        if (transfer(fd, size, phase == 2) != 0) return -1;
        elapsed[phase] = now() - start;
        if (!elapsed[phase]) return -1;
        if (phase < 2 && (fsync(fd) != 0 || !verify(fd))) return -1;
        if (phase == 2 && memcmp(expected, actual, TOTAL) != 0) return -1;
    }
    return 0;
}

static void report(size_t size, const uint64_t elapsed[3]) {
    const char *names[] = {"grow", "overwrite", "read"};
    for (int i = 0; i < 3; i++) {
        printf("%s bytes=%zu calls=%zu ns_per_op=%llu KiB_per_s=%llu\n",
               names[i], size, TOTAL / size, (unsigned long long)(elapsed[i] / (TOTAL / size)),
               (unsigned long long)((TOTAL / 1024) * 1000000000ULL / elapsed[i]));
    }
}

/* The report has its own file position shared across fork. Release the child
 * after the first verified pass. Its SUMMARY extends the file beyond the
 * workload range only after measurement, without UART traffic or a timer race. */
static int interference(int fd, int report) {
    const uint64_t timeout_ns = 10000000000ULL;
    if (sched_setforkaffinity(3) != 0) return -1;
    pid_t pid = fork();
    if (pid < 0) return -1;
    uint64_t start = now();
    if (!pid) {
        while (lseek(report, 0, SEEK_CUR) != TOTAL) {
            if (now() - start >= timeout_ns || usleep(1000) != 0) _exit(125);
        }
        if (dup2(report, STDOUT_FILENO) != STDOUT_FILENO) _exit(126);
        char *args[] = {"rtbench", "-p", "7000", "-n", "10000", "-o", "300", NULL};
        execve("/bin/rtbench", args, NULL);
        _exit(127);
    }
    unsigned passes = 0;
    int completed = 0;
    int status;
    while (now() - start < timeout_ns) {
        if (lseek(fd, 0, SEEK_SET) != 0 || transfer(fd, BULK, 0) != 0 || !verify(fd)) break;
        if (++passes == 1) {
            if (lseek(report, TOTAL, SEEK_SET) != TOTAL) break;
        } else if (lseek(report, 0, SEEK_CUR) > TOTAL) {
            completed = 1;
            break;
        }
    }
    uint64_t duration = now() - start;
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status)) return -1;
    if (!completed || fsync(fd) != 0) return -1;
    /* verify() left fd immediately before the report. */
    ssize_t length = read(fd, actual, sizeof(actual));
    if (length <= 0 || write(STDOUT_FILENO, actual, length) != length) return -1;
    printf("load passes=%u duration_ns=%llu\n", passes, (unsigned long long)duration);
    return 0;
}

int main(int argc, char **argv) {
    const size_t sizes[] = {512, 4096, 16384, BULK, TOTAL};
    enum { SIZES = sizeof(sizes) / sizeof(sizes[0]) };
    uint64_t elapsed[SIZES][3];
    if (argc != 2 || !*argv[1] || strchr(argv[1], '/')) return 2;
    int dir = open(".", O_RDONLY | O_DIRECTORY);
    if (dir < 0) return 1;
    int result = 0;
    for (size_t i = 0; i < SIZES; i++) {
        int fd = open(argv[1], O_RDWR | O_CREAT | O_EXCL, 0600);
        if (fd < 0) {
            printf("exclusive open failed: %d\n", fd);
            result = 1;
            break;
        }
        if (measure(fd, sizes[i], elapsed[i]) != 0) result = 1;
        if (!result && sizes[i] == TOTAL) {
            int report = open(argv[1], O_WRONLY);
            if (report < 0 || interference(fd, report) != 0) result = 1;
            if (report >= 0 && close(report) != 0) result = 1;
        }
        if (close(fd) != 0 || unlink(argv[1]) != 0 || fsync(dir) != 0) result = 1;
        if (result) break;
    }
    if (close(dir) != 0) result = 1;
    if (!result) {
        for (size_t i = 0; i < SIZES; i++) report(sizes[i], elapsed[i]);
    }
    printf("FAT bench: %s\n", result ? "FAIL" : "PASS");
    return result;
}
