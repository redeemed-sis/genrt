#include <errno.h>
#include <stdio.h>
#include <dirent.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <time.h>
#include <unistd.h>

static int error(const char *name, const char *message) {
    dprintf(STDERR_FILENO, "ls: %s: %s\n", name, message);
    return 1;
}

static int print_long(const char *name, const struct stat *st) {
    mode_t mode = st->st_mode;
    char bits[] = "----------";
    if (S_ISDIR(mode)) bits[0] = 'd';
    if (S_ISCHR(mode)) bits[0] = 'c';
    if (S_ISBLK(mode)) bits[0] = 'b';
    if (S_ISLNK(mode)) bits[0] = 'l';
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
    char size[32];
    if (S_ISCHR(mode) || S_ISBLK(mode))
        snprintf(size, sizeof size, "%u,%u", (unsigned)major(st->st_rdev),
                 (unsigned)minor(st->st_rdev));
    else
        snprintf(size, sizeof size, "%lld", (long long)st->st_size);
    return printf("%s %llu %u %u %s %s %s\n", bits, (unsigned long long)st->st_nlink,
                  (unsigned)st->st_uid, (unsigned)st->st_gid, size,
                  date, name) < 0 ? error(name, "cannot write") : 0;
}

static int list_dir(DIR *dir, const char *path, int detailed) {
    int failed = 0;
    for (;;) {
        errno = 0;
        struct dirent *entry = readdir(dir);
        if (!entry) return errno ? error(path, "cannot read") : failed;
        const char *name = entry->d_name;
        if (!detailed) {
            if (printf("%s\n", name) < 0) return error(path, "cannot write");
            continue;
        }
        struct stat st;
        if (fstatat(dirfd(dir), name, &st, AT_SYMLINK_NOFOLLOW) < 0)
            failed = error(name, "cannot stat");
        else
            failed |= print_long(name, &st);
    }
}

static int list_path(const char *path, int detailed) {
    struct stat st;
    if (detailed) {
        if (lstat(path, &st) < 0) return error(path, "cannot stat");
        if (!S_ISDIR(st.st_mode)) return print_long(path, &st);
    }
    DIR *dir = opendir(path);
    if (!dir) {
        /* Preserve plain directory listings without an extra metadata walk. */
        if (!detailed && errno == ENOTDIR && lstat(path, &st) == 0 && !S_ISDIR(st.st_mode))
            return printf("%s\n", path) < 0 ? error(path, "cannot write") : 0;
        return error(path, "cannot open");
    }
    int failed = list_dir(dir, path, detailed);
    if (closedir(dir) < 0) return error(path, "cannot close");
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
    int failed = optind == argc ? list_path(".", detailed) : 0;
    for (int i = optind; i < argc; i++)
        failed |= list_path(argv[i], detailed);
    if (fflush(stdout) != 0) failed = error("stdout", "cannot write");
    return failed;
}
