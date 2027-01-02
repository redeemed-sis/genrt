#pragma once

#include <stdlib.h>
#include <sys/stat.h>

/* Exercise the staged production init and shell, not a test mount helper. */
static void run_init(const char *subject) {
    pid_t initializer = fork();
    check(initializer >= 0, subject);
    if (initializer == 0) {
        int input = open("/.__genrt_test__/init-input", O_RDONLY);
        if (input < 0 || dup2(input, 0) != 0) _exit(125);
        if (input != 0) close(input);
        char *argv[] = {"init", NULL};
        execve("/.__genrt_test__/bin/init", argv, NULL);
        _exit(126);
    }
    int init_status = -1;
    check(waitpid(initializer, &init_status, 0) == initializer
          && WIFEXITED(init_status) && WEXITSTATUS(init_status) == 0, subject);
}

static void text_file(const char *path, const char *expected, const char *subject) {
    char bytes[256];
    int fd = open(path, O_RDONLY);
    size_t length = strlen(expected);
    check(fd >= 3 && length <= sizeof(bytes)
          && read(fd, bytes, sizeof(bytes)) == (ssize_t)length
          && memcmp(bytes, expected, length) == 0 && fsync(fd) == 0
          && close(fd) == 0, subject);
}

static void temporary_pairs(const char *subject, const char *directory) {
    /* Keep all entries until both creators finish. The inherited descriptor
     * collects one pair of paths per child in a single shared-offset write. */
    char pattern[64] = {0};
    snprintf(pattern, sizeof(pattern), "%s/temporary-XXXXXX", directory);
    struct paths { char file[sizeof(pattern)], dir[sizeof(pattern)]; };
    char report[64];
    snprintf(report, sizeof(report), "%s/temporary-000000", directory);
    int out = open(report, O_CREAT | O_EXCL | O_RDWR, 0600);
    check(out >= 3 && write(out, "keep", 4) == 4, subject);
    pid_t children[2];
    for (int i = 0; i < 2; ++i) {
        check(sched_setforkaffinity(i + 1) == 0, subject);
        children[i] = fork();
        check(children[i] >= 0, subject);
        if (children[i] == 0) {
            struct paths paths;
            memcpy(paths.file, pattern, sizeof(pattern));
            memcpy(paths.dir, pattern, sizeof(pattern));
            int fd = mkstemp(paths.file);
            char byte;
            if (fd < 0 || write(fd, "T", 1) != 1 || lseek(fd, 0, SEEK_SET) != 0
                || read(fd, &byte, 1) != 1 || byte != 'T' || close(fd) != 0) _exit(1);
            if (mkdtemp(paths.dir) != paths.dir) _exit(2);
            _exit(write(out, &paths, sizeof(paths)) == sizeof(paths) ? 0 : 3);
        }
    }
    for (int i = 0; i < 2; ++i) {
        int status;
        check(waitpid(children[i], &status, 0) == children[i]
              && WIFEXITED(status) && WEXITSTATUS(status) == 0, subject);
    }
    char marker[4];
    check(lseek(out, 0, SEEK_SET) == 0 && read(out, marker, 4) == 4
          && !memcmp(marker, "keep", 4), subject);
    for (int i = 0; i < 2; ++i) {
        struct paths paths;
        struct stat st;
        check(read(out, &paths, sizeof(paths)) == sizeof(paths), subject);
        text_file(paths.file, "T", subject);
        check(stat(paths.dir, &st) == 0 && S_ISDIR(st.st_mode)
              && unlink(paths.file) == 0 && rmdir(paths.dir) == 0, subject);
    }
    check(close(out) == 0 && unlink(report) == 0, subject);
}
