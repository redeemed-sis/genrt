#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <time.h>
#include "file_io.h"

static int error(const char *name, const char *message) {
    dprintf(STDERR_FILENO, "ls: %s: %s\n", name, message);
    return 1;
}

static int print_long(const char *name, const struct stat *st) {
    mode_t mode = st->st_mode;
    char bits[] = "----------";
    if (S_ISDIR(mode)) bits[0] = 'd';
    if (S_ISCHR(mode)) bits[0] = 'c';
    for (int i = 0; i < 9; i++) {
        if (mode & (0400 >> i)) bits[i + 1] = "rwx"[i % 3];
    }
    if (mode & S_ISUID) bits[3] = mode & S_IXUSR ? 's' : 'S';
    if (mode & S_ISGID) bits[6] = mode & S_IXGRP ? 's' : 'S';
    if (mode & S_ISVTX) bits[9] = mode & S_IXOTH ? 't' : 'T';

    char date[20] = "-";
    if (st->st_mtime != 0) {
        struct tm utc;
        if (!gmtime_r(&st->st_mtime, &utc)
            || strftime(date, sizeof date, "%Y-%m-%d %H:%M:%S", &utc) == 0)
            return error(name, "invalid modification time");
    }
    return printf("%s %llu %u %u %lld %s %s\n", bits, (unsigned long long)st->st_nlink,
                  (unsigned)st->st_uid, (unsigned)st->st_gid, (long long)st->st_size,
                  date, name) < 0 ? error(name, "cannot write") : 0;
}

static int list_dir(int fd, const char *path, char *buffer, int detailed) {
    int failed = 0;
    for (;;) {
        long n = getdents64(fd, buffer, FILE_IO_SIZE);
        if (n < 0 || n > FILE_IO_SIZE) return error(path, "cannot read");
        if (n == 0) return failed;

        size_t offset = 0;
        while (offset < (size_t)n) {
            const struct genrt_dirent64 *entry = next_dirent(buffer, (size_t)n, &offset);
            if (!entry) return error(path, "bad dirent");
            const char *name = entry->d_name;
            if (!detailed) {
                if (printf("%s\n", name) < 0) return error(path, "cannot write");
                continue;
            }
            struct stat st;
            if (fstatat(fd, name, &st, AT_SYMLINK_NOFOLLOW) < 0)
                failed = error(name, "cannot stat");
            else
                failed |= print_long(name, &st);
        }
    }
}

static int list_path(const char *path, char *buffer, int detailed) {
    struct stat st;
    if (detailed) {
        if (lstat(path, &st) < 0) return error(path, "cannot stat");
        if (!S_ISDIR(st.st_mode)) return print_long(path, &st);
    }
    int fd = open(path, O_RDONLY | O_DIRECTORY);
    if (fd < 0) {
        /* Preserve plain directory listings without an extra metadata walk. */
        if (!detailed && errno == ENOTDIR && lstat(path, &st) == 0 && S_ISREG(st.st_mode))
            return printf("%s\n", path) < 0 ? error(path, "cannot write") : 0;
        return error(path, "cannot open");
    }
    int failed = list_dir(fd, path, buffer, detailed);
    if (close(fd) < 0) return error(path, "cannot close");
    return failed;
}

int main(int argc, char **argv) {
    int detailed = 0;
    opterr = 0;
    int opt;
    while ((opt = getopt(argc, argv, "l")) != -1) {
        if (opt != 'l') return error("invalid option", "usage: ls [-l] [path ...]");
        detailed = 1;
    }
    char *buffer = malloc(FILE_IO_SIZE);
    if (!buffer) return error("listing", "out of memory");
    int failed = optind == argc ? list_path(".", buffer, detailed) : 0;
    for (int i = optind; i < argc; i++)
        failed |= list_path(argv[i], buffer, detailed);
    free(buffer);
    if (fflush(stdout) != 0) failed = error("stdout", "cannot write");
    return failed;
}
