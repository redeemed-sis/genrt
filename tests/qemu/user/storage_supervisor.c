#include "protocol.h"
#include "directory_case.h"
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <genrt/errno.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/utsname.h>
#include <time.h>

#define PRODUCER "storage-supervisor"
#define SUITE "storage-contract"
#define PERSIST_BYTES (2u * 65536u + 37u)


static void check(int ok, const char *subject) {
    if (!ok) gtrt_fail(PRODUCER, subject, "ASSERT");
}

/* Distinguish sectors, including ones a full 128 KiB apart. */
static unsigned char pattern(size_t at) {
    return (unsigned char)(at * 37u + 11u + (at >> 9) + (at % 2) * (at >> 17));
}

static int write_pattern(int fd, size_t length) {
    static unsigned char bytes[PERSIST_BYTES];
    if (length > sizeof(bytes)) return 0;
    for (size_t i = 0; i < length; i++) bytes[i] = pattern(i);
    return write(fd, bytes, length) == (ssize_t)length;
}

static int read_pattern(int fd, size_t length) {
    static unsigned char bytes[PERSIST_BYTES];
    if (length > sizeof(bytes) || read(fd, bytes, length) != (ssize_t)length) return 0;
    for (size_t i = 0; i < length; i++) if (bytes[i] != pattern(i)) return 0;
    return read(fd, bytes, 1) == 0;
}

#include "temporary_files.h"

static void contents(const char *subject, const char *path, const char *expected);

static void boot_mount_policy(int writing) {
    const char *subject = "boot-mount-policy";
    gtrt_case_start(PRODUCER, subject);
    char cwd[64], directory[256] __attribute__((aligned(8)));
    int covered = open("/mnt/disk", O_RDONLY | O_DIRECTORY);
    check(covered >= 3 && chdir("/mnt/disk") == 0, subject);
    check((open("/mnt/disk/SUB/seed.txt", O_RDONLY) == -1 && errno == ENOENT), subject);
    struct stat lower, current;
    check(fstat(covered, &lower) == 0 && S_ISDIR(lower.st_mode), subject);
    run_init(subject);
    /* The covered directory and cwd remain valid rather than being rewritten. */
    check(!realpath(".", NULL) && errno == ENOENT, subject);
    check(fpathconf(covered, _PC_NAME_MAX) == NAME_MAX
          && pathconf("/mnt/disk", _PC_PATH_MAX) == PATH_MAX, subject);
    check(fstat(covered, &current) == 0 && current.st_dev == lower.st_dev
          && current.st_ino == lower.st_ino && stat(".", &current) == 0
          && current.st_dev == lower.st_dev && current.st_ino == lower.st_ino
          && fstatat(covered, "SUB", &current, 0) == -1 && errno == ENOENT
          && openat(covered, "SUB", O_DIRECTORY) == -1 && errno == ENOENT
          && mkdirat(covered, "hidden", 0755) == -1 && errno == EROFS
          && stat("/mnt/disk", &current) == 0 && current.st_dev != lower.st_dev, subject);
    check(getdents64(covered, directory, sizeof(directory)) == 0
          && close(covered) == 0, subject);
    check((open("SUB/seed.txt", O_RDONLY) == -1 && errno == ENOENT)
          && getcwd(cwd, sizeof(cwd)) != NULL && strcmp(cwd, "/mnt/disk") == 0
          && chdir("/") == 0, subject);
    contents(subject, "/mnt/disk/BOOTENV.TXT", "/bin\n/\nroot\nroot\n");
    check(!unlink("/mnt/disk/BOOTENV.TXT"), subject);
    const char *extra = "/mnt/disk/EXTRA/seed.txt";
    if (writing) {
        check((open("/mnt/disk/fstab", O_RDONLY) == -1 && errno == ENOENT), subject);
        check((open(extra, O_RDONLY) == -1 && errno == ENOENT), subject);
    } else {
        char bytes[32], cwd[64];
        int fd = open("/etc/fstab", O_RDONLY);
        check(fd >= 3 && read(fd, bytes, sizeof(bytes)) > 0 && close(fd) == 0, subject);
        fd = open(extra, O_RDONLY);
        check(fd >= 3 && read(fd, bytes, sizeof(bytes)) == 16
              && memcmp(bytes, "second FAT seed\n", 16) == 0, subject);
        check(fsync(fd) == 0 && close(fd) == 0, subject);
        check((open(extra, O_WRONLY) == -1 && errno == EROFS)
              && (open("/mnt/disk/EXTRA/new.txt", O_CREAT | O_WRONLY, 0644) == -1 && errno == EROFS), subject);
        fd = open("/mnt/disk/extra/seed.txt", O_RDONLY);
        check(fd >= 3 && read(fd, bytes, sizeof(bytes)) == 16
              && memcmp(bytes, "second FAT seed\n", 16) == 0 && close(fd) == 0, subject);
        check((open("/mnt/disk/extra/new.txt", O_CREAT | O_WRONLY, 0644) == -1 && errno == EROFS), subject);
        check(chdir("/mnt/disk/EXTRA") == 0 && chdir("..") == 0
              && getcwd(cwd, sizeof(cwd)) != NULL && strcmp(cwd, "/mnt/disk") == 0
              && chdir("/") == 0, subject);
        // Separate volumes share one physical controller across real syscalls.
        check(sched_setforkaffinity(2) == 0, subject);
        pid_t child = fork();
        check(child >= 0, subject);
        if (child == 0) {
            int input = open(extra, O_RDONLY);
            if (input < 3) _exit(1);
            for (unsigned i = 0; i < 64; i++) {
                if (read(input, bytes, sizeof(bytes)) != 16
                    || memcmp(bytes, "second FAT seed\n", 16) != 0
                    || close(input) != 0) _exit(2);
                input = open(extra, O_RDONLY);
                if (input < 3) _exit(3);
            }
            _exit(close(input) == 0 ? 0 : 4);
        }
        int output = open("/mnt/disk/MOUNTS.BIN", O_CREAT | O_TRUNC | O_WRONLY, 0644);
        check(output >= 3, subject);
        for (unsigned i = 0; i < 64; i++) {
            check(write(output, "mount", 5) == 5 && fsync(output) == 0, subject);
        }
        int status = -1;
        check(close(output) == 0 && waitpid(child, &status, 0) == child
              && WIFEXITED(status) && WEXITSTATUS(status) == 0, subject);
    }
    gtrt_pass(PRODUCER, subject);
}

static void runtime_mounts(int writing) {
    const char *subject = "runtime-mounts";
    gtrt_case_start(PRODUCER, subject);
    const char *source = "/dev/disk0p2", *target = "/mnt/disk/EXTRA";
    check(mount(NULL, target, "vfat", 0, NULL) == -GENRT_EFAULT
          && mount(source, (const char *)1, "vfat", 0, NULL) == -GENRT_EFAULT
          && mount(source, target, NULL, 0, NULL) == -GENRT_EFAULT, subject);
    check(mount(source, target, "ext4", 0, NULL) == -GENRT_ENOTSUP
          && mount(source, target, "vfat", 2, NULL) == -GENRT_EINVAL
          && mount(source, target, "vfat", 0, (void *)1) == -GENRT_EINVAL
          && mount(source, "relative", "vfat", 0, NULL) == -GENRT_EINVAL, subject);
    check(mount("/dev/disk31p1", target, "vfat", 0, NULL) == -GENRT_ENOENT
          && mount("/dev/disk0p1", target, "vfat", 0, NULL) == -GENRT_EBUSY, subject);
    if (writing) {
        /* A failed attachment must release its claim before the next attempt. */
        check(mount(source, "/mnt/disk/missing", "vfat", 0, NULL) == -GENRT_ENOENT, subject);
        check(mount(source, "/mnt/disk/SUB/seed.txt", "vfat", 0, NULL) == -GENRT_ENOTDIR, subject);
        pid_t children[2];
        for (unsigned i = 0; i < 2; i++) {
            check(sched_setforkaffinity((int)i + 1) == 0, subject);
            children[i] = fork();
            check(children[i] >= 0, subject);
            if (children[i] == 0) {
                int result = mount(source, target, "fat32", MS_RDONLY, NULL);
                _exit(result == 0 ? 20 : result == -GENRT_EBUSY ? 21 : 22);
            }
        }
        unsigned successes = 0;
        for (unsigned i = 0; i < 2; i++) {
            int status = -1;
            check(waitpid(children[i], &status, 0) == children[i] && WIFEXITED(status), subject);
            check(WEXITSTATUS(status) == 20 || WEXITSTATUS(status) == 21, subject);
            successes += WEXITSTATUS(status) == 20;
        }
        check(successes == 1, subject);
    }
    struct stat first, second, file, again;
    check(stat("/mnt/disk", &first) == 0 && stat(target, &second) == 0
          && first.st_dev != second.st_dev && first.st_blocks > 0 && first.st_size == 0
          && S_ISDIR(second.st_mode) && access(target, R_OK | X_OK) == 0
          && stat("/mnt/disk/extra/SEED.TXT", &file) == 0 && file.st_dev == second.st_dev
          && file.st_size == 16 && !(file.st_mode & 0222)
          && access("/mnt/disk/EXTRA/seed.txt", W_OK) == -1 && errno == EROFS, subject);
    char *resolved = realpath("/mnt/disk/extra/SEED.TXT", NULL);
    check(resolved && !strcmp(resolved, "/mnt/disk/EXTRA/seed.txt")
          && !stat(resolved, &again) && again.st_dev == file.st_dev
          && again.st_ino == file.st_ino, subject);
    free(resolved);
    resolved = realpath("/mnt/disk/extra/../", NULL);
    check(resolved && !strcmp(resolved, "/mnt/disk"), subject);
    free(resolved);
    check(mount(source, target, "vfat", MS_RDONLY, NULL) == -GENRT_EBUSY
          && (open("/mnt/disk/EXTRA/new.txt", O_CREAT | O_WRONLY, 0644) == -1 && errno == EROFS), subject);
    gtrt_pass(PRODUCER, subject);
}

static void raw_devices(void) {
    const char *subject = "raw-devices";
    gtrt_case_start(PRODUCER, subject);
    struct stat disk, part;
    unsigned char a[512], b[512];
    int whole = open("/dev/disk0", O_RDONLY);
    int fd = open("/dev/disk0p1", O_RDONLY);
    check(whole >= 3 && fd >= 3 && stat("/dev/disk0", &disk) == 0 && fstat(fd, &part) == 0
          && S_ISBLK(disk.st_mode) && S_ISBLK(part.st_mode)
          && disk.st_rdev && part.st_rdev && disk.st_rdev != part.st_rdev
          && disk.st_size == 129 * 1024 * 1024 && part.st_size == 64 * 1024 * 1024
          && !(part.st_mode & 0222), subject);
    check(open("/dev/disk0", O_WRONLY) == -1 && errno == EACCES
          && open("/dev/disk0p2", O_RDWR) == -1 && errno == EACCES, subject);
    // Compare the mounted volume's boot sector through both views.
    check(lseek(whole, 1024 * 1024, SEEK_SET) == 1024 * 1024
          && read(whole, a, sizeof(a)) == 512 && read(fd, b, sizeof(b)) == 512
          && !memcmp(a, b, sizeof(a)) && b[510] == 0x55 && b[511] == 0xaa
          && close(whole) == 0 && close(fd) == 0, subject);
    check(chdir("/dev") == 0 && mount("./disk0p1", "/mnt", "vfat", 0, NULL) == -GENRT_EBUSY
          && chdir("/") == 0
          && mount("/etc/fstab", "/mnt", "vfat", 0, NULL) == -GENRT_EINVAL
          && mount("/dev/disk1p3", "/mnt", "vfat", 0, NULL) == -GENRT_ENOTSUP, subject);

    // Non-FAT slot 3 on the second drive; check the host's byte pattern
    // across an unaligned head, multiple transport batches and a tail.
    check(stat("/dev/disk1p1", &part) == -1 && errno == ENOENT
          && stat("/dev/disk1", &part) == 0 && part.st_rdev != disk.st_rdev
          && part.st_size == 261 * 512, subject);
    fd = open("/dev/disk1p3", O_RDONLY);
    static unsigned char bytes[65536 + 512 + 41];
    check(fd >= 3 && fstat(fd, &part) == 0 && part.st_size == 258 * 512
          && lseek(fd, 511, SEEK_SET) == 511
          && read(fd, (void *)1, 1) == -1 && errno == EFAULT
          && read(fd, bytes, sizeof(bytes)) == (ssize_t)sizeof(bytes), subject);
    for (size_t i = 0; i < sizeof(bytes); ++i) check(bytes[i] == pattern(511 + i), subject);

    int alias = dup(fd);
    check(alias >= 3 && lseek(alias, -3, SEEK_END) == part.st_size - 3, subject);
    pid_t child = fork();
    check(child >= 0, subject);
    if (!child) _exit(read(fd, a, 1) == 1 && a[0] == pattern(part.st_size - 3) ? 0 : 1);
    int status;
    check(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0
          && read(alias, a, sizeof(a)) == 2 && a[0] == pattern(part.st_size - 2)
          && a[1] == pattern(part.st_size - 1) && read(fd, a, 1) == 0
          && close(alias) == 0 && close(fd) == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

static void mount_paths(void) {
    const char *subject = "mount-paths";
    gtrt_case_start(PRODUCER, subject);
    int fd = open("/mnt/disk/sub/seed.txt", O_RDONLY);
    char bytes[256] __attribute__((aligned(8))), cwd[64];
    check(fd >= 3 && read(fd, bytes, sizeof(bytes)) == 14 && memcmp(bytes, "host FAT seed\n", 14) == 0, subject);
    check(close(fd) == 0 && chdir("/mnt/disk/sub") == 0, subject);
    fd = open("/mnt/disk/DEEP/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/leaf.txt", O_RDONLY);
    check(fd >= 3 && read(fd, bytes, sizeof(bytes)) == 14 && close(fd) == 0, subject);
    check(chdir("../..") == 0 && getcwd(cwd, sizeof(cwd)) != NULL && strcmp(cwd, "/mnt") == 0, subject);
    check(chdir("/") == 0 && (open("/mnt/disk/missing/../SUB", O_RDONLY) == -1 && errno == ENOENT), subject);
    fd = open("/mnt/disk", O_RDONLY | O_DIRECTORY);
    check(fd >= 3, subject);
    int found = 0;
    for (unsigned i = 0; i < 32; i++) {
        long count = getdents64(fd, bytes, sizeof(bytes));
        check(count >= 0, subject);
        if (count == 0) break;
        for (size_t at = 0; at < (size_t)count;) {
            check((size_t)count - at >= 24, subject);
            struct genrt_dirent64 *entry = (void *)(bytes + at);
            check(entry->d_reclen >= 24 && entry->d_reclen % 8 == 0
                  && entry->d_reclen <= (size_t)count - at
                  && memchr(entry->d_name, 0, entry->d_reclen - 19u), subject);
            if (strcmp(entry->d_name, "SUB") == 0) found = 1;
            at += entry->d_reclen;
        }
    }
    check(found && close(fd) == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

static void exclusive_creation(int writing);
static void stdio_lifecycle(const char *subject);

static void writable_io(int writing) {
    const char *subject = "writable-io";
    gtrt_case_start(PRODUCER, subject);
    const char *path = "/mnt/disk/Long filename.bin";
    int fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0644);
    struct stat full, changed;
    check(fd >= 3 && write_pattern(fd, 6001) && fstat(fd, &full) == 0
          && pathconf("/mnt/disk/SUB/..", _PC_NAME_MAX) == NAME_MAX
          && fpathconf(fd, _PC_PATH_MAX) == PATH_MAX && lseek(fd, 0, SEEK_CUR) == 6001
          && full.st_size == 6001 && full.st_blksize >= 512
          && full.st_blocks * 512 == ((6001 + full.st_blksize - 1) / full.st_blksize) * full.st_blksize
          && access(path, R_OK | W_OK) == 0 && access(path, X_OK) == -1 && errno == EACCES
          && fsync(fd) == 0 && close(fd) == 0, subject);
    static char resolved[PATH_MAX];
    check(realpath("/mnt/disk/LONGFI~1.BIN", resolved) == resolved
          && !strcmp(resolved, path) && !stat(resolved, &changed)
          && changed.st_dev == full.st_dev && changed.st_ino == full.st_ino
          && realpath("/mnt/disk/long FILENAME.BIN", resolved) == resolved
          && !strcmp(resolved, path), subject);
    fd = open(path, O_RDONLY);
    check(fd >= 3 && read_pattern(fd, 6001) && close(fd) == 0, subject);
    int append = open(path, O_WRONLY | O_APPEND);
    int other = open(path, O_WRONLY | O_TRUNC);
    check(append >= 3 && other >= 3 && fstat(append, &changed) == 0
          && changed.st_ino == full.st_ino && changed.st_size == 0 && changed.st_blocks == 0
          && write(other, "A", 1) == 1 && stat("/mnt/disk/long FILENAME.BIN", &changed) == 0
          && changed.st_ino == full.st_ino && changed.st_size == 1
          && changed.st_blocks * 512 == full.st_blksize && close(other) == 0, subject);
    check(write(append, "B", 1) == 1 && fsync(append) == 0 && close(append) == 0, subject);
    fd = open(path, O_RDONLY);
    char bytes[3];
    check(fd >= 3 && read(fd, bytes, sizeof(bytes)) == 2 && memcmp(bytes, "AB", 2) == 0, subject);
    check(close(fd) == 0 && (fsync(fd) == -1 && errno == EBADF) && (fsync(0) == -1 && errno == EINVAL) && (fsync(999) == -1 && errno == EBADF), subject);
    exclusive_creation(writing);
    stdio_lifecycle(subject);
    gtrt_pass(PRODUCER, subject);
}

#include "sbase.h"

static void uname_cli(int writing) {
    const char *subject = "uname-cli";
    gtrt_case_start(PRODUCER, subject);
    struct utsname info;
    check(uname(&info) == 0 && !strcmp(info.nodename, writing ? "fixture-pi" : "genrt"), subject);
    char *flags[] = {NULL, "-s", "-n", "-r", "-v", "-m"};
    const char *values[] = {"genrt", "genrt", info.nodename, info.release, info.version, "aarch64"};
    char output[sizeof(info) + 1];
    for (unsigned i = 0; i < sizeof(flags) / sizeof(flags[0]); i++) {
        snprintf(output, sizeof(output), "%s\n", values[i]);
        tool(subject, i ? flags[i] : "DEFAULT", ARGS("uname", flags[i]), 0, NULL, output);
    }
    snprintf(output, sizeof(output), "genrt %s %s %s aarch64\n",
             info.nodename, info.release, info.version);
    tool(subject, "-a", ARGS("uname", "-a"), 0, NULL, output);
    snprintf(output, sizeof(output), "%s\n", info.nodename);
    tool(subject, "HOSTNAME", ARGS("hostname"), 0, NULL, output);
    tool(subject, "SET_HOSTNAME", ARGS("hostname", "guest"), 0, NULL, "");
    tool(subject, "NODENAME", ARGS("uname", "-n"), 0, NULL, "guest\n");
    tool(subject, "RESTORE", ARGS("hostname", info.nodename), 0, NULL, "");
    tool(subject, "-x", ARGS("uname", "-x"), 1, NULL, "");
    check(*captured_err, subject);
    gtrt_pass(PRODUCER, subject);
}

/* Check fields on the requested row, not padding or unrelated entries. */
static void listing(char *path, const char *name, const char *mode, long size,
                    const char *date) {
    const char *subject = "long-listings";
    char *row = tool(subject, path, ARGS("ls", "-l", path), 0, NULL, NULL);
    while (*row) {
        char *end = strchr(row, '\n');
        check(end != NULL, subject);
        *end = 0;
        char permissions[12], owner[16], group[16], month[8], when[8], file[64];
        unsigned links, day;
        long bytes;
        if (sscanf(row, "%11s %u %15s %15s %ld %7s %u %7s %63s", permissions, &links,
                   owner, group, &bytes, month, &day, when, file) == 9 && !strcmp(file, name)) {
            char stamp[24];
            snprintf(stamp, sizeof(stamp), "%s %u %s", month, day, when);
            check(!strcmp(permissions, mode) && links == 1 && !strcmp(owner, "root")
                  && !strcmp(group, "root") && (size < 0 ? bytes > 0 : size == bytes)
                  && (!date || !strcmp(stamp, date)), subject);
            return;
        }
        row = end + 1;
    }
    gtrt_fail(PRODUCER, subject, "MISSING_ROW");
}

static void long_listings(void) {
    const char *subject = "long-listings";
    gtrt_case_start(PRODUCER, subject);
    char *dir = "/mnt/disk/SHOW", *file = "/mnt/disk/SHOW/ONE.TXT";
    const struct timespec now = {1709208000, 0}; /* 2024-02-29 12:00 UTC */
    check(clock_settime(CLOCK_REALTIME, &now) == 0 && mkdir(dir, 0755) == 0, subject);
    int fd = open(file, O_EXCL | O_CREAT | O_WRONLY, 0644);
    check(fd >= 3 && write(fd, "one", 3) == 3 && close(fd) == 0, subject);
    tool(subject, "DIR", ARGS("ls", dir), 0, NULL, "ONE.TXT\n");
    listing(dir, "ONE.TXT", "-rw-r--r--", 3, "Feb 29 12:00");
    listing("/mnt/disk/SUB/seed.txt", "/mnt/disk/SUB/seed.txt", "-rw-r--r--", 14, "Nov 14 22:13");
    listing("/", "bin", "drwxr-xr-x", 0, NULL);
    listing("/bin", "ls", "-rwxr-xr-x", -1, NULL);
    /* sbase stats all operands before printing any of them. */
    tool(subject, "MIXED", ARGS("ls", "-l", "/missing", file), 1, NULL, "");
    check(strstr(captured_err, "/missing") != NULL, subject);
    tool(subject, "INVALID", ARGS("ls", "-z"), 1, NULL, "");
    check(*captured_err && unlink(file) == 0 && rmdir(dir) == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

static void shared_offsets(void) {
    const char *subject = "fork-offsets";
    gtrt_case_start(PRODUCER, subject);
    const char *path = "/mnt/disk/SHARED.BIN";
    int fd = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    check(fd >= 3 && write(fd, "0123456789", 10) == 10 && close(fd) == 0, subject);
    fd = open(path, O_RDONLY);
    int independent = open(path, O_RDONLY), alias = dup(fd);
    check(fd >= 3 && independent >= 3 && alias >= 3, subject);
    check(lseek(fd, 0, SEEK_END) == 10 && lseek(alias, -8, SEEK_CUR) == 2, subject);
    check((lseek(fd, LONG_MIN, SEEK_CUR) == -1 && errno == EINVAL)
          && (lseek(fd, LONG_MAX, SEEK_CUR) == -1 && errno == EOVERFLOW)
          && (lseek(fd, LONG_MAX, SEEK_END) == -1 && errno == EOVERFLOW)
          && (lseek(fd, 0, 256) == -1 && errno == EINVAL)
          && (lseek(fd, 0, -1) == -1 && errno == EINVAL)
          && lseek(fd, 0, SEEK_CUR) == 2, subject);
    check((lseek(-1, 0, SEEK_SET) == -1 && errno == EBADF) && (lseek(0, 0, SEEK_SET) == -1 && errno == ESPIPE)
          && (lseek(1, 0, SEEK_END) == -1 && errno == ESPIPE), subject);
    int dir = open("/mnt/disk", O_RDONLY | O_DIRECTORY);
    check(dir >= 3 && lseek(dir, 0, SEEK_SET) == 0
          && lseek(dir, 1, SEEK_SET) == -1 && errno == EISDIR
          && lseek(dir, 0, SEEK_CUR) == -1 && errno == EISDIR && close(dir) == 0, subject);
    check(sched_setforkaffinity(1) == 0, subject);
    pid_t child = fork();
    check(child >= 0, subject);
    char bytes[4];
    if (child == 0) _exit(lseek(fd, 2, SEEK_CUR) == 4 ? 0 : 1);
    int status = -1;
    check(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0, subject);
    check(read(alias, bytes, 4) == 4 && memcmp(bytes, "4567", 4) == 0, subject);
    check(read(independent, bytes, 4) == 4 && memcmp(bytes, "0123", 4) == 0, subject);
    check(lseek(fd, LONG_MAX, SEEK_SET) == LONG_MAX && read(alias, bytes, 1) == 0
          && lseek(fd, 0, SEEK_CUR) == LONG_MAX && lseek(fd, -1, SEEK_END) == 9
          && read(alias, bytes, 1) == 1 && bytes[0] == '9', subject);
    check(close(alias) == 0 && close(independent) == 0 && close(fd) == 0, subject);

    fd = open("/.__genrt_test__/init-input", O_RDONLY);
    struct stat input;
    check(fd >= 3 && !fstat(fd, &input) && input.st_size > 0
          && lseek(fd, 0, SEEK_END) == input.st_size && lseek(fd, -1, SEEK_END) == input.st_size - 1
          && read(fd, bytes, 1) == 1 && bytes[0] == '\n'
          && lseek(fd, 0, SEEK_SET) == 0 && close(fd) == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

static void exclusive_creation(int writing) {
    const char *subject = "writable-io";
    const int flags = O_CREAT | O_EXCL | O_WRONLY | O_TRUNC;
    const char *path = "/mnt/disk/Exclusive race.bin";
    const char *alias = "/mnt/disk/exclusive RACE.BIN";
    check((open("/.__genrt_test__/no-exclusive", flags, 0644) == -1 && errno == EROFS)
          && (open("/.__genrt_test__/init-input", flags, 0644) == -1 && errno == EEXIST), subject);
    check((open(path, O_EXCL) == -1 && errno == EINVAL)
          && (open("/mnt/disk/SUB", flags, 0644) == -1 && errno == EEXIST)
          && (open("/mnt/disk/no-parent/missing", flags, 0644) == -1 && errno == ENOENT)
          && (open("/mnt/disk/missing/", flags, 0644) == -1 && errno == ENOENT), subject);
    if (writing) {
        pid_t children[2];
        for (int i = 0; i < 2; i++) {
            check(sched_setforkaffinity(i + 1) == 0, subject);
            children[i] = fork();
            check(children[i] >= 0, subject);
            if (children[i] == 0) {
                int fd = open(i == 0 ? path : alias, flags, 0644);
                if (fd == -1 && errno == EEXIST) _exit(1);
                _exit(fd >= 3 && write(fd, "winner", 6) == 6
                      && fsync(fd) == 0 && close(fd) == 0 ? 0 : 2);
            }
        }
        unsigned winners = 0;
        for (int i = 0; i < 2; i++) {
            int status = -1;
            check(waitpid(children[i], &status, 0) == children[i]
                  && WIFEXITED(status) && WEXITSTATUS(status) <= 1, subject);
            winners += WEXITSTATUS(status) == 0;
        }
        check(winners == 1, subject);
    } else {
        check((open("/mnt/disk/EXTRA/no-exclusive", flags, 0644) == -1 && errno == EROFS)
              && (open("/mnt/disk/EXTRA/seed.txt", flags, 0644) == -1 && errno == EEXIST), subject);
    }
    check((open(path, flags, 0644) == -1 && errno == EEXIST) && (open(alias, flags, 0644) == -1 && errno == EEXIST), subject);
    int fd = open(path, O_RDONLY);
    char bytes[8];
    check(fd >= 3 && lseek(fd, 0, SEEK_END) == 6 && lseek(fd, 0, SEEK_SET) == 0
          && read(fd, bytes, sizeof(bytes)) == 6 && memcmp(bytes, "winner", 6) == 0
          && close(fd) == 0, subject);
}



static void temporary_creation(void) {
    const char *subject = "temporary-creation";
    gtrt_case_start(PRODUCER, subject);
    char ro_file[] = "/mnt/disk/EXTRA/tmp-XXXXXX";
    char ro_dir[] = "/mnt/disk/EXTRA/tmp-XXXXXX";
    check(mkstemp(ro_file) == -1 && errno == EROFS, subject);
    check(mkdtemp(ro_dir) == NULL && errno == EROFS, subject);

    temporary_pairs(subject, "/mnt/disk");
    gtrt_pass(PRODUCER, subject);
}

static int constructed;
static FILE *pending;

__attribute__((constructor)) static void runtime_ready(void) {
    constructed = environ != NULL && sbrk(0) != (void *)-1;
}

static void on_exit_handler(void) {
    fputs("exit ", pending);
}

__attribute__((destructor)) static void finish_stream(void) {
    if (pending) fputs("fini\n", pending);
}

static void stdio_lifecycle(const char *subject) {
    const char *path = "/mnt/disk/runtime.txt";
    check(constructed && !pending, subject);
    check(!fdopen(-1, "r") && errno == EBADF, subject);
    for (int normal = 0; normal <= 1; ++normal) {
        pid_t child = fork();
        check(child >= 0, subject);
        if (!child) {
            pending = fopen(path, "wb");
            if (!pending || atexit(on_exit_handler) != 0
                || fwrite("first\n", 1, 6, pending) != 6 || fflush(NULL)
                || fprintf(pending, "%.1f ", 2.5) != 4) _exit(80);
            if (!normal) _exit(0);
            exit(0);
        }
        int status;
        check(waitpid(child, &status, 0) == child && status == 0 && !pending, subject);
        text_file(path, normal ? "first\n2.5 exit fini\n" : "first\n", subject);
    }
    check(!fopen(path, "wx") && errno == EEXIST, subject);
    int fd = open(path, O_RDONLY);
    check(fd >= 3 && lseek(fd, 6, SEEK_SET) == 6, subject);
    FILE *stream = fdopen(fd, "rb");
    char bytes[16];
    char *line = NULL;
    size_t capacity = 0;
    check(stream && ftell(stream) == 6 && getline(&line, &capacity, stream) == 14
          && !strcmp(line, "2.5 exit fini\n") && !fgets(bytes, sizeof(bytes), stream)
          && feof(stream) && !ferror(stream), subject);
    free(line);
    check(!fseek(stream, 0, SEEK_SET) && !feof(stream)
          && fread(bytes, 2, 3, stream) == 3 && !memcmp(bytes, "first\n", 6)
          && !fclose(stream), subject);
    fd = open(path, O_WRONLY);
    check(fd >= 3 && !fdopen(fd, "r") && errno == EBADF, subject);
    stream = fdopen(fd, "a");
    check(stream && !fseek(stream, 0, SEEK_SET) && fputs("+", stream) >= 0
          && !fclose(stream), subject);
    text_file(path, "first\n2.5 exit fini\n+", subject);
    stream = fopen(path, "a");
    check(stream && fputc('x', stream) == 'x' && !close(fileno(stream))
          && fflush(stream) == EOF && ferror(stream) && fclose(stream) == EOF, subject);
    check(!unlink(path), subject);
}

static void shell_redirection(int writing) {
    const char *subject = "shell-redirection";
    gtrt_case_start(PRODUCER, subject);
    if (writing) {
        pid_t child = fork();
        check(child >= 0, subject);
        if (child == 0) {
            int input = open("/.__genrt_test__/storage-redirection.txt", O_RDONLY);
            if (input < 0 || dup2(input, STDIN_FILENO) != STDIN_FILENO) _exit(1);
            if (input != STDIN_FILENO) close(input);
            char *argv[] = {"shell", NULL};
            execve("/bin/shell", argv, NULL);
            _exit(126);
        }
        int status = -1;
        check(waitpid(child, &status, 0) == child && WIFEXITED(status)
              && WEXITSTATUS(status) == 0, subject);
        /* A child replacing stdout cannot change its parent's endpoint. */
        check(write(STDOUT_FILENO, "parent console retained\n", 24) == 24, subject);
    }
    text_file("/mnt/disk/REDIRECT.TXT", "first\nsecond\n", subject);
    text_file("/mnt/disk/COPY.TXT", "first\nsecond\nrecovered\n", subject);
    text_file("/mnt/disk/COMPLETED.TXT", "completed\n", subject);
    text_file("/mnt/disk/TAB_COPY.TXT", "completed\n", subject);
    for (unsigned i = 0; i < 4; i++) {
        const char *invalid[] = {"/mnt/disk/UNUSED.TXT", "/mnt/disk/OTHER.TXT",
                                "/mnt/disk/BUILTIN.TXT", "/mnt/disk/EXIT.TXT"};
        check((open(invalid[i], O_RDONLY) == -1 && errno == ENOENT), subject);
    }
    /* Production rtbench uses printf rather than echo/cat's direct write. */
    char bytes[512];
    int fd = open("/mnt/disk/PRINTF.TXT", O_RDONLY);
    check(fd >= 3, subject);
    ssize_t count = read(fd, bytes, sizeof(bytes) - 1);
    check(count > 0 && count < (ssize_t)sizeof(bytes) - 1, subject);
    bytes[count] = '\0';
    const char *prefix = "SUMMARY steps=1 period_ns=1000000 operations=0 ";
    const char *suffix = " result=0\n";
    check(strncmp(bytes, prefix, strlen(prefix)) == 0
          && (size_t)count >= strlen(suffix)
          && strcmp(bytes + count - strlen(suffix), suffix) == 0
          && read(fd, bytes, 1) == 0 && fsync(fd) == 0 && close(fd) == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

static void concurrent_append(void) {
    /* Each append has a bulk body and a shifting partial-sector boundary. */
    static char record[4096 + 13];
    const char *subject = "concurrent-append";
    gtrt_case_start(PRODUCER, subject);
    const char *path = "/mnt/disk/APPEND.BIN";
    int fd = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    check(fd >= 3 && close(fd) == 0, subject);
    pid_t children[2];
    for (int cpu = 1; cpu <= 2; cpu++) {
        check(sched_setforkaffinity(cpu) == 0, subject);
        pid_t child = fork();
        check(child >= 0, subject);
        if (child == 0) {
            memset(record, '0' + cpu, sizeof(record));
            int output = open(path, O_WRONLY | O_APPEND);
            if (output < 3) _exit(1);
            for (int i = 0; i < 16; i++) if (write(output, record, sizeof(record)) != sizeof(record)) _exit(2);
            _exit(fsync(output) == 0 && close(output) == 0 ? 0 : 3);
        }
        children[cpu - 1] = child;
    }
    for (int i = 0; i < 2; i++) {
        int status = -1;
        check(waitpid(children[i], &status, 0) == children[i] && WIFEXITED(status) && WEXITSTATUS(status) == 0, subject);
    }
    fd = open(path, O_RDONLY);
    check(fd >= 3, subject);
    unsigned counts[2] = {0};
    for (int i = 0; i < 32; i++) {
        check(read(fd, record, sizeof(record)) == sizeof(record), subject);
        check(record[0] == '1' || record[0] == '2', subject);
        for (unsigned n = 1; n < sizeof(record); n++) check(record[n] == record[0], subject);
        counts[record[0] - '1']++;
    }
    check(counts[0] == 16 && counts[1] == 16 && read(fd, record, 1) == 0 && close(fd) == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

static void file_exec(int writing) {
    const char *subject = "file-exec";
    const char *path = "/mnt/disk/sleep-copy";
    const char *bad = "/mnt/disk/truncated-elf";
    gtrt_case_start(PRODUCER, subject);
    if (writing) {
        unsigned char bytes[4096];
        int input = open("/bin/sleep", O_RDONLY);
        int output = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0644);
        check(input >= 3 && output >= 3, subject);
        ssize_t count;
        int first = 1;
        while ((count = read(input, bytes, sizeof(bytes))) > 0) {
            if (first) {
                int truncated = open(bad, O_CREAT | O_TRUNC | O_WRONLY, 0644);
                check(count >= 64 && truncated >= 3
                      && write(truncated, bytes, 64) == 64
                      && fsync(truncated) == 0 && close(truncated) == 0, subject);
                first = 0;
            }
            for (ssize_t offset = 0; offset < count;) {
                ssize_t done = write(output, bytes + offset, (size_t)(count - offset));
                check(done > 0 && done <= count - offset, subject);
                offset += done;
            }
        }
        check(count == 0 && !first && fsync(output) == 0
              && close(output) == 0 && close(input) == 0, subject);
    }
    char *args[] = {"sleep-copy", "0", NULL};
    /* A failed ELF stage must return into the existing process unchanged. */
    check(execve(bad, args, NULL) == -1 && errno == ENOEXEC, subject);
    text_file("/mnt/disk/SUB/seed.txt", "host FAT seed\n", subject);
    check(sched_setforkaffinity(3) == 0, subject);
    pid_t child = fork();
    check(child >= 0, subject);
    if (child == 0) {
        execve(path, args, NULL);
        _exit(126);
    }
    int status = -1;
    check(waitpid(child, &status, 0) == child && WIFEXITED(status)
          && WEXITSTATUS(status) == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

static void run_path_tool(const char *program, char *path, const char *subject) {
    pid_t pid = fork();
    check(pid >= 0, subject);
    if (pid == 0) {
        char *args[] = {(char *)program, path, NULL};
        execve(program, args, NULL);
        _exit(126);
    }
    int status = -1;
    check(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0, subject);
}

static void relative_operations(void) {
    const char *subject = "directory-relative";
    gtrt_case_start(PRODUCER, subject);
    int base = open("/mnt", O_DIRECTORY);
    int parent = openat(base, "disk/./SUB/../", O_DIRECTORY | O_CLOEXEC);
    check(base >= 3 && parent >= 3 && close(base) == 0, subject);
    check(unlinkat(parent, "EXTRA", AT_REMOVEDIR) == -1 && errno == EBUSY
          && mkdirat(parent, "EXTRA/no", 0700) == -1 && errno == EROFS
          && openat(parent, "EXTRA/no", O_CREAT | O_WRONLY, 0600) == -1 && errno == EROFS
          && mkdirat(parent, "BATCH", 0755) == 0, subject);
    int fd = openat(parent, "BATCH", O_DIRECTORY);
    check(fd >= 3 && unlinkat(parent, "BATCH", AT_REMOVEDIR) == -1 && errno == EBUSY, subject);
    char longest[GENRT_NAME_MAX + 1];
    memset(longest, 'X', GENRT_NAME_MAX);
    longest[GENRT_NAME_MAX] = 0;
    const char *names[] = {"A", "B", longest};
    for (unsigned i = 0; i < 3; i++) {
        int out = openat(fd, names[i], O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
        check(out >= 3 && fcntl(out, F_GETFD) == FD_CLOEXEC
              && close(out) == 0, subject);
    }
    check(directory_batch(parent, "BATCH") == 0, subject);
    check(openat(fd, "A", O_CREAT | O_EXCL | O_RDWR, 0644) == -1 && errno == EEXIST
          && unlinkat(fd, "A/", 0) == -1 && errno == ENOTDIR
          && unlinkat(fd, "A", AT_REMOVEDIR) == -1 && errno == ENOTDIR
          && unlinkat(fd, "A", 0x4000) == -1 && errno == EINVAL, subject);
    DIR *dir = fdopendir(fd);
    check(dir && readdir(dir) && unlinkat(dirfd(dir), "B", 0) == 0
          && closedir(dir) == 0, subject); /* Buffered names do not pin children. */
    check(unlinkat(parent, "BATCH", AT_REMOVEDIR) == -1 && errno == ENOTEMPTY
          && unlinkat(parent, "BATCH/A", 0) == 0
          && unlinkat(parent, "BATCH", 0) == -1 && errno == EISDIR, subject);
    fd = openat(parent, "BATCH/", O_DIRECTORY);
    char cwd[32];
    check(fd >= 3 && unlinkat(fd, longest, 0) == 0 && close(fd) == 0
          && unlinkat(parent, "BATCH/", AT_REMOVEDIR) == 0 && close(parent) == 0
          && getcwd(cwd, sizeof(cwd)) && !strcmp(cwd, "/"), subject);
    gtrt_pass(PRODUCER, subject);
}

static void namespace_mutations(int writing) {
    const char *subject = "namespace-mutations";
    gtrt_case_start(PRODUCER, subject);
    check((rmdir("/mnt/disk") == -1 && errno == EBUSY) && (rmdir("/mnt/disk/extra") == -1 && errno == EBUSY), subject);
    check((mkdir("/mnt/disk/extra/new", 0755) == -1 && errno == EROFS), subject);
    check(chdir("/mnt/disk") == 0, subject);
    if (writing) {
        pid_t children[2];
        for (int i = 0; i < 2; ++i) {
            check(sched_setforkaffinity(i + 1) == 0, subject);
            children[i] = fork();
            check(children[i] >= 0, subject);
            if (children[i] == 0) {
                int rc = mkdir("mutations", 0700);
                _exit(rc == 0 ? 1 : rc == -1 && errno == EEXIST ? 0 : 99);
            }
        }
        int wins = 0;
        for (int i = 0; i < 2; ++i) {
            int status = -1;
            check(waitpid(children[i], &status, 0) == children[i] && WIFEXITED(status), subject);
            wins += WEXITSTATUS(status);
        }
        check(wins == 1 && chdir("mutations") == 0, subject);
        check((rmdir("../mutations") == -1 && errno == EBUSY), subject);
        run_path_tool("/bin/mkdir", "nested", subject);
        int fd = open("nested/long test name.txt", O_WRONLY | O_CREAT, 0644);
        check(fd >= 3 && write(fd, "abc", 3) == 3, subject);
        check(close(fd) == 0, subject);
        check((rmdir("nested") == -1 && errno == ENOTEMPTY) && (unlink("nested") == -1 && errno == EISDIR), subject);
        run_path_tool("/bin/rm", "nested/long test name.txt", subject);
        run_path_tool("/bin/rmdir", "nested", subject);
    } else {
        check(chdir("mutations") == 0, subject);
        check((open("nested", O_DIRECTORY) == -1 && errno == ENOENT), subject);
    }
    int dir = open(".", O_RDONLY | O_DIRECTORY);
    check(dir >= 3 && fsync(dir) == 0 && close(dir) == 0 && chdir("/") == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

/* No per-entry descriptor or inode is needed to list these 4352 files.
   Check the returned inode against a later, independently opened file. */
static void scale_traversal(int writing) {
    static ino_t ids[17][256];
    const char *subject = "fat-scale-enumerate";
    gtrt_case_start(PRODUCER, subject);
    for (unsigned shard = 0; shard < 17; ++shard) {
        char path[40];
        snprintf(path, sizeof(path), "/mnt/disk/SCALE/D%02u", shard);
        DIR *dir = opendir(path);
        check(dir != NULL, subject);
        for (unsigned i = 0; i < 256; ++i) {
            struct dirent *entry = readdir(dir);
            check(entry && entry->d_type == DT_REG && entry->d_ino != 0, subject);
            const char *name = entry->d_name;
            check(strlen(name) == 4 && name[0] == 'F', subject);
            unsigned number = 0;
            for (unsigned j = 1; j < 4; ++j) {
                check(name[j] >= '0' && name[j] <= '9', subject);
                number = number * 10 + (unsigned)(name[j] - '0');
            }
            check(number < 256 && !ids[shard][number], subject);
            ids[shard][number] = entry->d_ino;
        }
        errno = 0;
        check(!readdir(dir) && !errno && closedir(dir) == 0, subject);
    }
    gtrt_pass(PRODUCER, subject);
    subject = "fat-scale-open";
    gtrt_case_start(PRODUCER, subject);
    for (unsigned shard = 0; shard < 17; ++shard) {
        char path[40];
        snprintf(path, sizeof(path), "/mnt/disk/SCALE/D%02u", shard);
        int parent = open(path, O_RDONLY | O_DIRECTORY);
        check(parent >= 3, subject);
        /* Recheck the endpoints of every shard on the persistence boot. */
        for (unsigned i = 0; i < 256; i += writing ? 1 : 255) {
            char name[8];
            snprintf(name, sizeof(name), "f%03u", i);
            int fd = openat(parent, name, O_RDONLY);
            struct stat st;
            unsigned char byte;
            check(fd >= 3 && fstat(fd, &st) == 0 && st.st_ino == ids[shard][i]
                  && st.st_size == 1 && read(fd, &byte, 1) == 1 && byte == i
                  && close(fd) == 0, subject);
        }
        check(close(parent) == 0, subject);
    }
    gtrt_pass(PRODUCER, subject);
}

static void file_lifecycle(int writing) {
    const char *subject = "file-lifecycle";
    gtrt_case_start(PRODUCER, subject);
    int base = open("/mnt/disk", O_DIRECTORY);
    int ro = openat(base, "EXTRA", O_DIRECTORY);
    struct stat a, b;
    char data[8], cwd[64];
    check(base >= 3 && ro >= 3
          && truncate("/mnt/disk/EXTRA/seed.txt", 0) == -1 && errno == EROFS
          && unlinkat(ro, "seed.txt", 0) == -1 && errno == EROFS
          && renameat(ro, "seed.txt", ro, "other") == -1 && errno == EROFS
          && renameat(ro, "seed.txt", base, "other") == -1 && errno == EXDEV
          && renameat(base, "extra", base, "other") == -1 && errno == EBUSY
          && close(ro) == 0, subject);

    if (writing) {
        int fd = openat(base, "LIFE.BIN", O_CREAT | O_EXCL | O_RDWR, 0600);
        int alias = dup(fd);
        check(fd >= 3 && alias >= 3 && write(fd, "old", 3) == 3 && fstat(fd, &a) == 0
              && a.st_nlink == 1 && unlinkat(base, "life.bin", 0) == 0
              && fstatat(base, "LIFE.BIN", &b, 0) == -1 && errno == ENOENT
              && close(fd) == 0 && fstat(alias, &b) == 0 && b.st_nlink == 0
              && fpathconf(alias, _PC_NAME_MAX) == NAME_MAX
              && b.st_ino == a.st_ino && ftruncate(alias, -1) == -1 && errno == EINVAL
              && ftruncate(alias, 1LL << 32) == -1 && errno == EOVERFLOW
              && ftruncate(alias, 1) == 0 && lseek(alias, 0, SEEK_CUR) == 3
              && write(alias, "!", 1) == 1 && fsync(alias) == 0, subject);
        int replaced = openat(base, "LIFE.BIN", O_CREAT | O_EXCL | O_RDWR, 0600);
        check(replaced >= 3 && fstat(replaced, &b) == 0 && a.st_ino != b.st_ino
              && write(replaced, "two", 3) == 3, subject);

        check(mkdirat(base, "HERE", 0755) == 0 && mkdirat(base, "THERE", 0755) == 0
              && mkdirat(base, "THERE/EMPTY", 0755) == 0
              && chdir("/mnt/disk/HERE") == 0, subject);
        int dir = open(".", O_DIRECTORY);
        fd = open("Long source name.txt", O_CREAT | O_RDWR, 0600);
        check(dir >= 3 && fd >= 3 && write(fd, "new", 3) == 3 && fstat(fd, &a) == 0
              && renameat(base, "HERE", base, "HERE/loop") == -1 && errno == EINVAL
              && renameat(base, "HERE", base, "THERE/EMPTY") == 0
              && getcwd(cwd, sizeof(cwd)) && !strcmp(cwd, "/mnt/disk/THERE/EMPTY")
              && fstatat(dir, "..", &a, 0) == 0 && fstatat(base, "THERE", &b, 0) == 0
              && a.st_ino == b.st_ino && fstat(fd, &a) == 0
              && renameat(dir, "Long source name.txt", base, "LIFE.BIN") == 0
              && fstatat(base, "LIFE.BIN", &b, 0) == 0 && a.st_ino == b.st_ino
              && fstat(replaced, &b) == 0 && b.st_nlink == 0
              && lseek(replaced, 0, SEEK_SET) == 0 && read(replaced, data, 3) == 3
              && !memcmp(data, "two", 3) && close(replaced) == 0
              && chdir("/") == 0 && close(dir) == 0 && close(fd) == 0, subject);

        check(sched_setforkaffinity(2) == 0, subject);
        pid_t child = fork();
        check(child >= 0, subject);
        if (!child) {
            if (lseek(alias, 0, SEEK_SET) || read(alias, data, 4) != 4
                || memcmp(data, "o\0\0!", 4)) _exit(1);
            for (int i = 0; i < 32; ++i) {
                int input = openat(base, "LIFE.BIN", O_RDONLY);
                if (input < 0 || read(input, data, 3) != 3 || memcmp(data, "new", 3)
                    || close(input)) _exit(2);
            }
            _exit(0);
        }
        check(close(alias) == 0, subject);
        for (int i = 0; i < 16; ++i) {
            fd = openat(base, "TMP", O_CREAT | O_EXCL | O_RDWR, 0600);
            check(fd >= 3 && write(fd, "new", 3) == 3
                  && rename("/mnt/disk/TMP", "/mnt/disk/LIFE.BIN") == 0
                  && close(fd) == 0, subject);
            fd = openat(base, "TMP", O_CREAT | O_EXCL | O_RDWR, 0600);
            check(fd >= 3 && unlinkat(base, "TMP", 0) == 0
                  && ftruncate(fd, 8193) == 0 && close(fd) == 0, subject);
        }
        int status = -1;
        check(waitpid(child, &status, 0) == child && status == 0
              && truncate("/mnt/disk/LIFE.BIN", 8) == 0, subject);
        errno = 0;
        sync();
        check(errno == 0 && genrt_syscall0(SYS_SYNC) == 0, subject);
    }
    int input = openat(base, "LIFE.BIN", O_RDONLY);
    check(input >= 3 && read(input, data, 8) == 8 && !memcmp(data, "new\0\0\0\0\0", 8)
          && ftruncate(input, 0) == -1 && errno == EBADF && close(input) == 0
          && fstatat(base, "THERE/EMPTY", &a, 0) == 0 && S_ISDIR(a.st_mode)
          && fstatat(base, "HERE", &a, 0) == -1 && errno == ENOENT
          && close(base) == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

static void file_metadata(int writing) {
    const char *subject = "file-metadata";
    const char *path = "/mnt/disk/META.BIN";
    gtrt_case_start(PRODUCER, subject);
    int dir = open("/mnt/disk", O_DIRECTORY);
    struct stat st;
    check(dir >= 3 && symlinkat("unused", dir, "SPECIAL") == -1 && errno == ENOTSUP
          && mknodat(dir, "SPECIAL", S_IFCHR | 0600, makedev(5, 1)) == -1 && errno == ENOTSUP
          && fstatat(dir, "SPECIAL", &st, AT_SYMLINK_NOFOLLOW) == -1 && errno == ENOENT
          && symlinkat("unused", dir, "EXTRA/SPECIAL") == -1 && errno == EROFS
          && mknodat(dir, "SPECIAL", S_IFREG | 0644, 0) == 0 && unlinkat(dir, "SPECIAL", 0) == 0, subject);
    check(dir >= 3 && chmod("/etc/fstab", 0644) == -1 && errno == EROFS
          && chmod("/dev/console", 0600) == -1 && errno == EROFS
          && chown("/proc/version", 0, 0) == -1 && errno == EROFS
          && fchmodat(dir, "EXTRA/seed.txt", 0444, 0) == -1 && errno == EROFS
          && utimensat(dir, "EXTRA/seed.txt", NULL, 0) == -1 && errno == EROFS
          && fchmod(-1, 0644) == -1 && errno == EBADF
          && fchmodat(dir, "missing", 0644, 0) == -1 && errno == ENOENT
          && fchownat(dir, ".", 0, 0, -1) == -1 && errno == EINVAL, subject);
    const struct timespec now = {1750000000, 0};
    check(clock_settime(CLOCK_REALTIME, &now) == 0, subject);
    if (writing) {
        int fd = openat(dir, "META.TMP", O_CREAT | O_EXCL | O_RDWR, 0644);
        check(fd >= 3 && write(fd, "abc", 3) == 3 && fstat(fd, &st) == 0
              && st.st_mtime >= now.tv_sec && st.st_mtime < now.tv_sec + 60
              && renameat(dir, "META.TMP", dir, "META.BIN") == 0
              && fchmodat(dir, "META.BIN", 0444, AT_SYMLINK_NOFOLLOW) == 0
              && open(path, O_WRONLY) == -1 && errno == EACCES
              && fchmod(fd, 0644) == 0 && access(path, W_OK) == 0, subject);
        check(lchown(path, 0, (gid_t)-1) == 0 && fchown(fd, (uid_t)-1, 0) == 0
              && chown(path, 1, (gid_t)-1) == -1 && errno == EPERM
              && fchownat(dir, "META.BIN", (uid_t)-1, 1, 0) == -1 && errno == EPERM
              && chmod(path, 0600) == -1 && errno == ENOTSUP, subject);
        struct timespec times[2] = {{946684923, 123}, {1700000001, 999999999}};
        const struct timespec change[2] = {{-1, UTIME_OMIT}, {-1, UTIME_NOW}};
        check(utimensat(dir, "META.BIN", times, AT_SYMLINK_NOFOLLOW) == 0
              && futimens(fd, NULL) == 0 && fstat(fd, &st) == 0
              && st.st_atime == now.tv_sec / 86400 * 86400 && st.st_mtime >= now.tv_sec
              && futimens(fd, times) == 0
              && futimens(fd, change) == 0 && fstat(fd, &st) == 0
              && st.st_atime == 946684800 && st.st_mtime >= now.tv_sec
              && futimens(fd, times) == 0 && lseek(fd, 0, SEEK_SET) == 0
              && write(fd, "abc", 3) == 3 && fstat(fd, &st) == 0
              && st.st_mtime >= now.tv_sec && st.st_atime == 946684800
              && futimens(fd, times) == 0, subject);
        times[0] = now;
        times[1] = (struct timespec){0, 1000000000};
        check(futimens(fd, times) == -1 && errno == EINVAL, subject);
        times[1].tv_nsec = 0;
        check(futimens(fd, times) == -1 && errno == EOVERFLOW
              && futimens(fd, (const struct timespec *)1) == -1 && errno == EFAULT
              && fchmod(fd, 0444) == 0 && lseek(fd, 0, SEEK_CUR) == 3
              && fsync(fd) == 0 && close(fd) == 0, subject);
    }

    int fd = open(path, O_RDONLY);
    char data[3];
    check(fd >= 3 && fstat(fd, &st) == 0 && (st.st_mode & 0777) == 0444
          && st.st_uid == 0 && st.st_gid == 0 && st.st_atime == 946684800
          && st.st_mtime == 1700000000 && !st.st_atim.tv_nsec && !st.st_mtim.tv_nsec
          && st.st_size == 3 && read(fd, data, 3) == 3 && !memcmp(data, "abc", 3), subject);
    if (!writing) {
        check(chmod(path, 0644) == 0 && close(fd) == 0, subject);
        fd = open(path, O_RDWR);
        check(fd >= 3 && unlink(path) == 0, subject);
        int replacement = open(path, O_CREAT | O_EXCL | O_RDWR, 0644);
        check(replacement >= 3 && ftruncate(fd, 1) == 0 && fchmod(fd, 0444) == 0
              && fstat(fd, &st) == 0 && st.st_mtime >= now.tv_sec && st.st_size == 1
              && !st.st_nlink && (st.st_mode & 0777) == 0444
              && fstat(replacement, &st) == 0 && !st.st_size && (st.st_mode & 0777) == 0644
              && close(replacement) == 0 && unlink(path) == 0, subject);
    }
    check(close(fd) == 0 && close(dir) == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

static void tmpfs_lifecycle(void) {
    const char *subject = "tmpfs-lifecycle";
    gtrt_case_start(PRODUCER, subject);
    const char *path = "/tmp/live";
    struct stat root, old, current;
    /* No tmpfs contents may survive the FAT persistence reboot. */
    check(stat("/tmp", &root) == 0 && access("/tmp/volatile", F_OK) == -1
          && errno == ENOENT, subject);
    mode_t mask = umask(0027);
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0666);
    umask(mask);
    off_t gap = 1LL << 30;
    check(fd >= 3 && lseek(fd, gap, SEEK_SET) == gap && write(fd, "abc", 3) == 3
          && fstat(fd, &old) == 0 && (old.st_mode & 0777) == 0640
          && old.st_size == gap + 3 && old.st_blocks == 8 && close(fd) == 0, subject);
    fd = open(path, O_RDWR);
    int append = open(path, O_WRONLY | O_APPEND);
    check(fd >= 3 && append >= 3 && write(append, "d", 1) == 1 && close(append) == 0
          && ftruncate(fd, gap + 1) == 0 && ftruncate(fd, gap + 4) == 0
          && unlink(path) == 0 && fstat(fd, &old) == 0 && !old.st_nlink, subject);
    int replacement = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
    check(replacement >= 3 && fstat(replacement, &current) == 0 && old.st_ino != current.st_ino
          && write(replacement, "new", 3) == 3 && close(replacement) == 0, subject);
    char bytes[5];
    check(lseek(fd, gap - 1, SEEK_SET) == gap - 1 && read(fd, bytes, 5) == 5
          && !memcmp(bytes, "\0a\0\0\0", 5) && umount("/tmp") == -GENRT_EBUSY
          && close(fd) == 0, subject);
    check(chdir("/tmp") == 0 && umount("/tmp") == -GENRT_EBUSY && chdir("/") == 0, subject);
    run_program(subject, "/bin/mount", ARGS("mount", "-a", "-t", "tmpfs"), 0, "", "");
    run_program(subject, "/bin/umount", ARGS("umount", "tmpfs"), 1, "",
                "umount: tmpfs: specify the mountpoint\n");
    check(genrt_umount_source("/tmp", "tmpfs") == -GENRT_EBUSY, subject);
    text_file(path, "new", subject);

    check(mkdir("/tmp/inner", 0700) == 0, subject);
    run_program(subject, "/bin/mount",
                ARGS("mount", "-t", "tmpfs", "-o", "size=8192", "tmpfs", "/tmp/inner"), 0, "", "");
    check(stat("/tmp/inner", &current) == 0 && current.st_dev != root.st_dev
          && umount("/tmp") == -GENRT_EBUSY, subject);
    run_program(subject, "/bin/mount", ARGS("mount", "-t", "tmpfs"), 0,
                "tmpfs on /tmp type tmpfs (rw)\ntmpfs on /tmp/inner type tmpfs (rw,size=8192)\n", "");
    fd = open("/tmp/inner/live", O_CREAT | O_EXCL | O_RDWR, 0600);
    check(fd >= 3 && write(fd, "x", 1) == 1 && lseek(fd, 4096, SEEK_SET) == 4096
          && write(fd, "y", 1) == -1 && errno == ENOSPC && close(fd) == 0, subject);
    text_file("/tmp/inner/live", "x", subject);
    text_file(path, "new", subject);
    check(umount("/tmp/inner") == 0 && rename(path, "/tmp/inner/moved") == 0
          && rmdir("/tmp/inner") == -1 && errno == ENOTEMPTY, subject);
    DIR *dir = opendir("/tmp/inner");
    struct dirent *entry = dir ? readdir(dir) : NULL;
    check(entry && entry->d_type == DT_REG && !strcmp(entry->d_name, "moved")
          && !readdir(dir) && closedir(dir) == 0, subject);
    check(rename("/tmp/inner/moved", path) == 0 && rmdir("/tmp/inner") == 0, subject);
    run_program(subject, "/bin/umount", ARGS("umount", "/tmp"), 0, "", "");
    check(mount("tmpfs", "/tmp", "tmpfs", MS_RDONLY, NULL) == 0
          && access(path, F_OK) == -1 && errno == ENOENT
          && open(path, O_CREAT | O_WRONLY, 0600) == -1 && errno == EROFS
          && mkdir(path, 0700) == -1 && errno == EROFS && umount("/tmp") == 0, subject);
    run_program(subject, "/bin/mount", ARGS("mount", "-t", "tmpfs", "tmpfs", "/tmp"), 0, "", "");
    fd = open("/tmp/volatile", O_CREAT | O_EXCL | O_WRONLY, 0600);
    check(fd >= 3 && write(fd, "lost", 4) == 4 && close(fd) == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

static void dynamic_mounts(int writing) {
    const char *subject = "dynamic-mounts";
    char *parent = "/mnt/disk", *target = "/mnt/disk/EXTRA", *source = "/dev/disk0p2";
    const char *seed = "/mnt/disk/EXTRA/seed.txt";
    const char *rows = "initramfs / ramfs ro 0 0\ndevfs /dev devfs rw 0 0\nprocfs /proc proc rw 0 0\n"
                       "/dev/disk0p1 /mnt/disk vfat rw 0 0\n/dev/disk0p2 /mnt/disk/EXTRA vfat ro 0 0\n"
                       "tmpfs /tmp tmpfs rw 0 0\n";
    gtrt_case_start(PRODUCER, subject);
    check(umount(NULL) == -GENRT_EFAULT && umount("/") == -GENRT_EBUSY
          && umount("/dev") == -GENRT_EBUSY && umount("/proc") == -GENRT_EBUSY
          && umount("/mnt") == -GENRT_EINVAL && umount(parent) == -GENRT_EBUSY
          && genrt_umount_source(target, "/dev/disk0p1") == -GENRT_EBUSY, subject);
    int fd = open(seed, O_RDONLY);
    check(fd >= 3 && umount("/mnt/disk/extra") == -GENRT_EBUSY && close(fd) == 0, subject);
    fd = open(target, O_RDONLY | O_DIRECTORY);
    check(fd >= 3 && umount(target) == -GENRT_EBUSY && close(fd) == 0, subject);
    check(chdir(target) == 0 && umount(target) == -GENRT_EBUSY && chdir("/") == 0, subject);
    run_program(subject, "/bin/cat", (char *[]){"cat", "/proc/mounts", NULL}, 0, rows, "");
    run_program(subject, "/bin/mount", (char *[]){"mount", "-t", "vfat", NULL}, 0,
                "/dev/disk0p1 on /mnt/disk type vfat (rw)\n"
                "/dev/disk0p2 on /mnt/disk/EXTRA type vfat (ro)\n", "");
    int snapshot = open("/proc/mounts", O_RDONLY);
    check(snapshot >= 3, subject);
    run_program(subject, "/bin/umount", (char *[]){"umount", source, NULL}, 0, "", "");
    char text[512];
    check(read(snapshot, text, sizeof(text)) == (ssize_t)strlen(rows)
          && !memcmp(text, rows, strlen(rows)) && close(snapshot) == 0
          && access(seed, F_OK) == -1 && errno == ENOENT, subject);
    char diagnostic[160] = {0};
    if (!writing)
        snprintf(diagnostic, sizeof(diagnostic), "mount: /dev/disk31p1 on /mnt/disk/EXTRA: %s\n",
                 strerror(ENOENT));
    run_program(subject, "/bin/mount", (char *[]){"mount", "-a", NULL}, !writing, "", diagnostic);
    if (writing) {
        check(access(seed, F_OK) == -1 && errno == ENOENT, subject); /* noauto */
        run_program(subject, "/bin/mount", (char *[]){"mount", target, NULL}, 0, "", "");
    }
    text_file(seed, "second FAT seed\n", subject);
    run_program(subject, "/bin/mount", (char *[]){"mount", "-a", NULL}, !writing, "", diagnostic);
    run_program(subject, "/bin/umount", (char *[]){"umount", target, NULL}, 0, "", "");
    run_program(subject, "/bin/mount", (char *[]){"mount", "-t", "vfat", "-o", "rw", source, target, NULL},
                0, "", "");
    const char *saved = "/mnt/disk/EXTRA/UNMOUNT.TXT";
    fd = open(saved, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    check(fd >= 3 && write(fd, "saved", 5) == 5 && close(fd) == 0, subject);
    /* No fsync: unmount is the durability boundary. Reuse more than a full table. */
    for (int i = 0; i < 18; ++i) {
        check(umount(target) == 0 && mount(source, target, "vfat", MS_RDONLY, NULL) == 0, subject);
    }
    text_file(saved, "saved", subject);
    pid_t children[2];
    for (int i = 0; i < 2; ++i) {
        check(sched_setforkaffinity(i + 1) == 0, subject);
        children[i] = fork();
        check(children[i] >= 0, subject);
        if (!children[i]) {
            int rc = umount(target);
            _exit(rc == 0 ? 0 : (rc == -GENRT_EBUSY || rc == -GENRT_EINVAL) ? 1 : 2);
        }
    }
    int wins = 0;
    for (int i = 0; i < 2; ++i) {
        int status;
        check(waitpid(children[i], &status, 0) == children[i] && WIFEXITED(status)
              && WEXITSTATUS(status) <= 1, subject);
        wins += WEXITSTATUS(status) == 0;
    }
    check(wins == 1 && umount(parent) == 0 && access("/mnt/disk/SUB", F_OK) == -1
          && errno == ENOENT, subject);
    run_program(subject, "/bin/mount", (char *[]){"mount", "/dev/disk0p1", NULL}, 0, NULL, NULL);
    text_file("/mnt/disk/SUB/seed.txt", "host FAT seed\n", subject);
    check(umount(parent) == 0, subject);
    gtrt_pass(PRODUCER, subject);
}

int main(int argc, char **argv) {
    /* xargs children must not start a second protocol producer. */
    if (argc == 3 && !strcmp(argv[1], "--abort")) abort();
    if (argc == 3 && !strcmp(argv[1], "--exit-255")) return 255;
    gtrt_ready(PRODUCER, SUITE);
    char phase[8] = {0};
    int phase_fd = open("/.__genrt_test__/storage-phase", O_RDONLY);
    check(phase_fd >= 3 && read(phase_fd, phase, sizeof(phase) - 1) > 0 && close(phase_fd) == 0, "phase");
    int writing = strcmp(phase, "write") == 0;
    check(writing || strcmp(phase, "verify") == 0, "phase");
    boot_mount_policy(writing);
    runtime_mounts(writing);
    raw_devices();
    mount_paths();
    scale_traversal(writing);
    writable_io(writing);
    temporary_creation();
    int made_data = smoke_commands();
    sbase_files();
    sbase_processes();
    sbase_clocks(made_data);
    uname_cli(writing);
    long_listings();
    shared_offsets();
    concurrent_append();
    shell_redirection(writing);
    file_exec(writing);
    relative_operations();
    namespace_mutations(writing);
    file_lifecycle(writing);
    file_metadata(writing);
    const char *subject = "persistence";
    gtrt_case_start(PRODUCER, subject);
    int fd = open("/mnt/disk/PERSIST.BIN", writing ? O_CREAT | O_TRUNC | O_WRONLY : O_RDONLY, 0644);
    check(fd >= 3, subject);
    check(writing ? write_pattern(fd, PERSIST_BYTES) : read_pattern(fd, PERSIST_BYTES), subject);
    int alias = dup(fd);
    check(alias >= 3 && lseek(alias, 0, SEEK_CUR) == PERSIST_BYTES && close(alias) == 0, subject);
    check(fsync(fd) == 0 && close(fd) == 0, subject);
    gtrt_pass(PRODUCER, subject);
    tmpfs_lifecycle();
    dynamic_mounts(writing);
    gtrt_case_start(PRODUCER, "storage-poweroff");
    gtrt_terminal(PRODUCER, "storage-poweroff", "POWER_OFF");
    execve("/bin/poweroff", ARGS("poweroff"), NULL);
    gtrt_fail(PRODUCER, "storage-poweroff", "EXEC");
}
