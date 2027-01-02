#include "artifact_marker.h"
#include "syscall.h"
#include <stdio.h>
#include <limits.h>
#include <stdlib.h>
#include <stddef.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/mount.h>
#include <genrt/errno.h>
#include <sys/sysmacros.h>
#include <dirent.h>
#include <poll.h>
#include <unistd.h>
#include <time.h>

#define A "/.__genrt_test__/mount-a"
#define B "/.__genrt_test__/mount-b"
#define SELF "/.__genrt_test__/bin/vfs-case"
#define FAILS(call, code) ((call) == -1 && errno == (code))
#define BAD ((void *)0x0000006000000000UL)

static int failure(int line) {
    char text[64];
    int n = snprintf(text, sizeof(text), "vfs assertion line %d\n", line);
    if (n > 0) write(STDERR_FILENO, text, (size_t)n);
    return 1;
}
#define CHECK(x) do { if (!(x)) return failure(__LINE__); } while (0)

struct stats {
    unsigned long opens, closes, live, pending, completed;
    unsigned long dc, dop, dt, dw, rc, ro, rt, rw;
};

static int read_stats(int fd, struct stats *s) {
    char text[192];
    long n = read(fd, text, sizeof(text) - 1);
    CHECK(n > 0);
    text[n] = 0;
    const char *keys[] = {"opens=", " closes=", " live=", " pending=", " completed=",
        " dc=", " do=", " dt=", " dw=", " rc=", " ro=", " rt=", " rw="};
    unsigned long *values[] = {&s->opens, &s->closes, &s->live, &s->pending, &s->completed,
        &s->dc, &s->dop, &s->dt, &s->dw, &s->rc, &s->ro, &s->rt, &s->rw};
    const char *p = text;
    for (unsigned i = 0; i < sizeof(keys) / sizeof(keys[0]); i++) {
        size_t len = strlen(keys[i]);
        CHECK(strncmp(p, keys[i], len) == 0);
        p += len;
        CHECK(*p >= '0' && *p <= '9');
        *values[i] = 0;
        while (*p >= '0' && *p <= '9') *values[i] = *values[i] * 10 + (unsigned)(*p++ - '0');
    }
    CHECK(strcmp(p, "\n") == 0);
    return 0;
}

static int stats(struct stats *s) {
    int fd = open(A "/stats", O_RDONLY);
    CHECK(fd >= 3 && read_stats(fd, s) == 0 && close(fd) == 0);
    return 0;
}

static int wait_ok(pid_t child) {
    int status = 0;
    CHECK(child > 0 && waitpid(child, &status, 0) == child);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    return 0;
}

static int contents(const char *path, const char *expected) {
    char data[3];
    int fd = open(path, O_RDONLY);
    CHECK(fd >= 3);
    size_t length = strlen(expected), done = 0;
    while (done < length) {
        long n = read(fd, data, sizeof(data));
        CHECK(n > 0 && (size_t)n <= length - done);
        CHECK(memcmp(data, expected + done, (size_t)n) == 0);
        done += (size_t)n;
    }
    CHECK(read(fd, data, 1) == 0);
    CHECK(close(fd) == 0);
    return 0;
}

static int put(const char *path, const char *data) {
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    CHECK(fd >= 3 && write(fd, data, strlen(data)) == (long)strlen(data));
    CHECK(close(fd) == 0);
    return 0;
}

static int entry(int fd, const char *name, long cookie, int type) {
    unsigned char bytes[256] __attribute__((aligned(8)));
    memset(bytes, 0xa5, sizeof(bytes));
    size_t exact = (offsetof(struct genrt_dirent64, d_name) + strlen(name) + 8) & ~(size_t)7;
    CHECK(exact <= sizeof(bytes) - 8);
    long n = getdents64(fd, bytes, exact);
    CHECK(n >= 24 && n <= (long)sizeof(bytes) - 8 && n % 8 == 0);
    struct genrt_dirent64 *e = (struct genrt_dirent64 *)bytes;
    CHECK(e->d_reclen == n && e->d_off == cookie && e->d_type == type);
    CHECK(e->d_ino != 0 && strcmp(e->d_name, name) == 0);
    for (size_t i = (size_t)n; i < sizeof(bytes); i++) CHECK(bytes[i] == 0xa5);
    return 0;
}

static int paths(void) {
    char cwd[128], tiny[2] = {'x', 'y'};
    static char resolved[PATH_MAX];
    CHECK(FAILS(rmdir(A), EBUSY) && FAILS(rmdir("/"), EBUSY));
    CHECK(FAILS(mkdir(A "/.", 0), EINVAL) && FAILS(unlink(".."), EINVAL));
    CHECK(FAILS(unlink("/init"), EROFS));
    CHECK(chdir(A "/sub") == 0);
    CHECK(realpath("./seed", resolved) == resolved && !strcmp(resolved, A "/sub/seed"));
    char *owned = realpath("..//../mount-b/./sub/..", NULL);
    CHECK(owned && !strcmp(owned, B));
    free(owned);
    CHECK(realpath("/../../", resolved) == resolved && !strcmp(resolved, "/"));
    CHECK(!realpath("missing/..", NULL) && errno == ENOENT);
    CHECK(!realpath("seed/..", resolved) && errno == ENOTDIR);
    CHECK(!realpath("seed/", resolved) && errno == ENOTDIR);
    CHECK(!realpath("", resolved) && errno == ENOENT);
    CHECK(genrt_syscall3(SYS_REALPATH, (long)"/", (long)tiny, 1) == -ERANGE);
    CHECK(tiny[0] == 'x' && tiny[1] == 'y');
    CHECK(genrt_syscall3(SYS_REALPATH, (long)"/", (long)BAD, 2) == -EFAULT);
    CHECK(genrt_syscall3(SYS_REALPATH, (long)BAD, (long)resolved, PATH_MAX) == -EFAULT);
    CHECK(getcwd(cwd, sizeof(cwd)) == cwd && strcmp(cwd, A "/sub") == 0);
    CHECK(contents("seed", "seed:a\n") == 0);
    CHECK(FAILS(open(A "/covered", O_RDONLY), ENOENT));
    CHECK(chdir("..//../mount-b/./sub/..") == 0);
    CHECK(getcwd(cwd, sizeof(cwd)) && strcmp(cwd, B) == 0);
    CHECK(contents("dynamic", "dynamic:b\n") == 0);
    CHECK(chdir("../mount-a") == 0);
    CHECK(genrt_syscall2(SYS_GETCWD, (long)cwd, sizeof(cwd)) == (long)sizeof(A));
    CHECK(!strcmp(cwd, A));
    CHECK(FAILS(open("missing/../dynamic", O_RDONLY), ENOENT));
    CHECK(FAILS(open("dynamic/..", O_RDONLY), ENOTDIR));
    CHECK(FAILS(open("dynamic/", O_RDONLY), ENOTDIR));
    CHECK(FAILS(open("dynamic/.", O_RDONLY), ENOTDIR));
    CHECK(FAILS(chdir("dynamic"), ENOTDIR) && FAILS(chdir("missing"), ENOENT));
    CHECK(getcwd(cwd, sizeof(cwd)) && strcmp(cwd, A) == 0);
    CHECK(genrt_syscall2(SYS_GETCWD, (long)tiny, sizeof(tiny)) == -ERANGE);
    CHECK(tiny[0] == 'x' && tiny[1] == 'y');
    CHECK(genrt_syscall3(SYS_REALPATH, (long)"/", (long)tiny, sizeof(tiny)) == 2);
    CHECK(tiny[0] == '/' && tiny[1] == '\0');
    CHECK(genrt_syscall2(SYS_GETCWD, (long)BAD, sizeof(cwd)) == -EFAULT);
    CHECK(FAILS(open("", O_RDONLY), ENOENT) && FAILS(open(BAD, O_RDONLY), EFAULT));
    CHECK(FAILS(open("must-not-create", O_CREAT | O_DIRECTORY, 0644), EINVAL));
    CHECK(FAILS(open("must-not-create", O_RDONLY), ENOENT));
    static char longname[4097];
    memset(longname, 'q', 4096); longname[4096] = 0;
    CHECK(FAILS(open(longname, O_CREAT | O_WRONLY, 0644), ENAMETOOLONG));
    CHECK(FAILS(open(longname, O_RDONLY), ENAMETOOLONG));
    CHECK(chdir("/../../") == 0 && getcwd(cwd, sizeof(cwd)) && strcmp(cwd, "/") == 0);
    int fd = open(A "/sub", O_DIRECTORY);
    CHECK(fd >= 3 && FAILS(getdents64(fd, cwd, 1), EINVAL));
    CHECK(FAILS(read(fd, cwd, sizeof(cwd)), EISDIR));
    CHECK(FAILS(getdents64(fd, BAD, 128), EFAULT));
    CHECK(entry(fd, "seed", 1, GENRT_DT_REG) == 0);
    CHECK(getdents64(fd, cwd, sizeof(cwd)) == 0 && close(fd) == 0);
    fd = open(A "/dynamic", O_RDONLY);
    CHECK(fd >= 3 && FAILS(getdents64(fd, cwd, sizeof(cwd)), ENOTDIR) && close(fd) == 0);
    fd = open(A, O_DIRECTORY);
    CHECK(fd >= 3);
    const char *names[] = {"dynamic", "errors", "open-error", "pending", "pending-control",
                          "stats", "stream", "stream-control", "sub"};
    for (unsigned i = 0; i < sizeof(names) / sizeof(*names); i++)
        CHECK(entry(fd, names[i], i + 1, !strcmp(names[i], "sub") ? GENRT_DT_DIR : GENRT_DT_REG) == 0);
    CHECK(getdents64(fd, cwd, sizeof(cwd)) == 0 && close(fd) == 0);
    return 0;
}

static int procfs(void) {
    char text[1024], second[1024];
    int fd = open("/proc/cpuinfo", O_RDONLY);
    CHECK(fd >= 3);
    int alias = dup(fd);
    CHECK(alias >= 3 && read(fd, text, 3) == 3);
    CHECK(FAILS(read(alias, BAD, sizeof(text)), EFAULT));
    ssize_t used = read(alias, text + 3, sizeof(text) - 4);
    CHECK(used > 0 && read(fd, second, 1) == 0);
    text[used + 3] = 0;
    CHECK(strstr(text, "processor: 0\n") == text && strstr(text, "processor: 1\n")
        && strstr(text, "processor: 2\n") && strstr(text, "processor: 3\n")
        && strstr(text, "hardware_id: ") && strstr(text, "counter_hz: "));
    CHECK(lseek(fd, 0, SEEK_SET) == 0 && read(alias, second, sizeof(second)) == used + 3);
    CHECK(!memcmp(text, second, used + 3) && close(alias) == 0 && close(fd) == 0);

    fd = open("/proc/test-only/command", O_WRONLY);
    CHECK(fd >= 3 && FAILS(write(fd, "go", 2), EINVAL));
    CHECK(FAILS(write(fd, "go\ngo\n", 6), E2BIG) && FAILS(write(fd, BAD, 3), EFAULT));
    CHECK(FAILS(ftruncate(fd, 0), EROFS));
    pid_t child = fork();
    if (!child) {
        CHECK(FAILS(write(fd, "go\n", 3), EPERM));
        exit(0);
    }
    CHECK(wait_ok(child) == 0 && write(fd, "go\n", 3) == 3 && close(fd) == 0);
    fd = open("/proc/test-only/result", O_RDONLY);
    CHECK(fd >= 3 && read(fd, text, 1) == 1 && read(fd, text + 1, 2) == 2);
    CHECK(!memcmp(text, "\0\xff\1", 3) && read(fd, text, 1) == 0 && close(fd) == 0);

    /* Compare the same live set after warming the weak-cache capacity. */
    for (unsigned round = 0; round < 3; ++round) {
        for (unsigned i = 0; i < 32; ++i) {
            fd = open("/proc/cpuinfo", O_RDONLY);
            CHECK(fd >= 3 && read(fd, second, sizeof second) > 0 && close(fd) == 0);
        }
        fd = open("/proc/meminfo", O_RDONLY);
        CHECK(fd >= 3);
        ssize_t n = read(fd, second, sizeof(second) - 1);
        CHECK(n > 0 && close(fd) == 0);
        second[n] = 0;
        const char *usage = strstr(second, "KernelHeapUsed: ");
        CHECK(usage != NULL);
        if (round == 1) strcpy(text, usage);
        if (round == 2) CHECK(!strcmp(text, usage));
    }
    return 0;
}

static int blocked_terminal_reader(void) {
    int control = open(A "/pending-control", O_WRONLY);
    int input = open("/dev/console", O_RDONLY);
    CHECK(control >= 3 && input >= 3 && sched_setforkaffinity(1) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        char byte;
        _exit(FAILS(read(input, &byte, 1), EBUSY) ? 0 : 1);
    }

    /* Observe a committed sleep, not just registration or a quiet UART. */
    for (unsigned i = 0; write(control, "tty", 3) != 3; ++i)
        CHECK(errno == EAGAIN && i < 1000 && usleep(1000) == 0);
    int alias = dup(input);
    char name[sizeof("/dev/console")];
    CHECK(alias >= 3 && isatty(input) == 1 && ttyname_r(alias, name, sizeof(name)) == 0);
    char *path = ttyname(input);
    CHECK(path && !strcmp(path, "/dev/console") && !memcmp(path, name, sizeof(name)));
    CHECK(write(control, "tty", 3) == 3);
    /* A raw reservation wakes the reader without injecting a test byte. */
    int raw = open("/dev/uart0", O_RDWR);
    CHECK(raw >= 3 && close(raw) == 0 && wait_ok(child) == 0);
    CHECK(isatty(input) == 1 && !close(alias) && !close(input) && !close(control));
    return 0;
}

static int device_listing(void) {
    static const struct {
        const char *name, *mode;
        unsigned maj, min;
    } devices[] = {
        {"console", "crw-rw-rw-", 5, 1}, {"uart0", "crw-rw-rw-", 4, 0},
        {"test-char", "crw-rw-rw-", 240, 7}, {"test-block", "br--r--r--", 241, 9},
    };
    const unsigned count = sizeof(devices) / sizeof(devices[0]);
    unsigned seen = 0;
    FILE *list = fopen(A "/devices", "r");
    CHECK(list);
    int saw_shm = 0;
    for (unsigned row = 0; row < count + 1; row++) {
        char line[160], mode[11];
        unsigned links, uid, gid, maj, min;
        CHECK(fgets(line, sizeof(line), list) && strchr(line, '\n'));
        if (line[0] == 'd') {
            CHECK(!saw_shm && !strcmp(strrchr(line, ' '), " shm\n"));
            saw_shm = 1;
            continue;
        }
        CHECK(sscanf(line, "%10s %u %u %u %u, %u", mode, &links, &uid, &gid, &maj, &min) == 6);
        CHECK(links == 1 && uid == 0 && gid == 0);
        /* Skip the clock-dependent timestamp; fixture names contain no spaces. */
        *strchr(line, '\n') = 0;
        char *name = strrchr(line, ' ');
        CHECK(name);
        unsigned i = 0;
        while (i < count && strcmp(name + 1, devices[i].name)) i++;
        CHECK(i < count && !(seen & (1u << i)));
        CHECK(!strcmp(mode, devices[i].mode) && maj == devices[i].maj && min == devices[i].min);
        seen |= 1u << i;
    }
    CHECK(saw_shm && fgetc(list) == EOF && !ferror(list) && fclose(list) == 0);
    return 0;
}

static int devfs(void) {
    CHECK(blocked_terminal_reader() == 0);
    const char *ch = "/dev/test-char", *blk = "/dev/test-block";
    struct stat root, c, b, st;
    CHECK(stat("/dev", &root) == 0 && S_ISDIR(root.st_mode) && root.st_rdev == 0);
    CHECK(stat(ch, &c) == 0 && S_ISCHR(c.st_mode) && (c.st_mode & 0777) == 0666);
    CHECK(stat(blk, &b) == 0 && S_ISBLK(b.st_mode) && (b.st_mode & 0777) == 0444);
    CHECK(c.st_dev == root.st_dev && b.st_dev == root.st_dev && c.st_ino != b.st_ino);
    CHECK(c.st_rdev == makedev(240, 7) && major(b.st_rdev) == 241 && minor(b.st_rdev) == 9);
    CHECK(access(ch, R_OK | W_OK) == 0 && FAILS(access(blk, W_OK), EACCES));
    int dir = open("/dev", O_DIRECTORY);
    char bytes[64];
    CHECK(dir >= 3 && entry(dir, "shm", 1, GENRT_DT_DIR) == 0);
    CHECK(entry(dir, "console", 2, GENRT_DT_CHR) == 0);
    CHECK(entry(dir, "uart0", 3, GENRT_DT_CHR) == 0);
    CHECK(entry(dir, "test-char", 4, GENRT_DT_CHR) == 0);
    CHECK(entry(dir, "test-block", 5, GENRT_DT_BLK) == 0);
    CHECK(getdents64(dir, bytes, sizeof bytes) == 0 && close(dir) == 0);
    DIR *stream = opendir("/dev");
    CHECK(stream);
    struct dirent *e = readdir(stream);
    CHECK(e && !strcmp(e->d_name, "shm") && e->d_type == DT_DIR);
    e = readdir(stream);
    CHECK(e && !strcmp(e->d_name, "console") && e->d_type == DT_CHR);
    e = readdir(stream);
    CHECK(e && !strcmp(e->d_name, "uart0") && e->d_type == DT_CHR);
    e = readdir(stream);
    CHECK(e && e->d_ino == c.st_ino && e->d_type == DT_CHR);
    e = readdir(stream);
    CHECK(e && e->d_ino == b.st_ino && e->d_type == DT_BLK);
    CHECK(!readdir(stream) && closedir(stream) == 0);

    CHECK(FAILS(open("/dev/new", O_CREAT | O_WRONLY, 0600), EROFS));
    CHECK(FAILS(mkdir("/dev/sub", 0700), EROFS) && FAILS(unlink(ch), EROFS));
    CHECK(FAILS(rename(ch, "/dev/other"), EROFS) && FAILS(truncate(ch, 0), EINVAL));
    CHECK(FAILS(open(ch, O_WRONLY | O_TRUNC), EINVAL) && FAILS(open(blk, O_RDWR), EACCES));
    CHECK(FAILS(execve(ch, NULL, NULL), EACCES));

    int fd = open(blk, O_RDONLY), independent = open(blk, O_RDONLY);
    struct pollfd disk = {fd, POLLIN | POLLOUT, 0};
    CHECK(poll(&disk, 1, 0) == 1 && disk.revents == (POLLIN | POLLOUT));
    CHECK(fd >= 3 && independent >= 3 && fstat(fd, &st) == 0 && !memcmp(&b, &st, sizeof b));
    CHECK(read(fd, bytes, 1) == 1 && bytes[0] == 'g');
    CHECK(read(independent, bytes, 1) == 1 && bytes[0] == 'g');
    int alias = dup(fd);
    CHECK(alias >= 3 && read(alias, bytes, 1) == 1 && bytes[0] == 'e');
    CHECK(dup2(alias, independent) == independent && close(alias) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        CHECK(read(independent, bytes, 1) == 1 && bytes[0] == 'n');
        return 0;
    }
    CHECK(wait_ok(child) == 0 && lseek(fd, 0, SEEK_CUR) == 3 && fsync(fd) == 0);
    CHECK(lseek(fd, -1, SEEK_END) == 4 && read(independent, bytes, 1) == 1 && bytes[0] == 't');
    CHECK(close(fd) == 0 && close(independent) == 0);

    fd = open(ch, O_RDWR);
    CHECK(fd >= 3 && FAILS(lseek(fd, 0, SEEK_SET), ESPIPE) && FAILS(fsync(fd), ENOTSUP));
    CHECK(FAILS(ftruncate(fd, 1), EINVAL) && FAILS(read(fd, BAD, 1), EFAULT));
    CHECK(sched_setforkaffinity(1) == 0);
    child = fork();
    CHECK(child >= 0);
    if (!child) {
        CHECK(read(fd, bytes, 1) == 1 && bytes[0] == 'X');
        return 0;
    }
    /* No timing assumption: the writer succeeds only with a blocked reader. */
    int sent = 0;
    for (unsigned i = 0; i < 1000 && !sent; ++i) {
        int writer = open(ch, O_WRONLY);
        CHECK(writer >= 3);
        ssize_t n = write(writer, "X", 1);
        CHECK(n == 1 || (n == -1 && errno == EAGAIN));
        CHECK(close(writer) == 0);
        if (n == 1) sent = 1;
        else CHECK(usleep(1000) == 0);
    }
    CHECK(sent && wait_ok(child) == 0 && close(fd) == 0);

    child = fork();
    CHECK(child >= 0);
    if (!child) {
        int output = open(A "/devices", O_CREAT | O_TRUNC | O_WRONLY, 0644);
        CHECK(output >= 3 && dup2(output, STDOUT_FILENO) == STDOUT_FILENO && !close(output));
        char *args[] = {"ls", "-n", "/dev", NULL};
        execve("/bin/ls", args, NULL);
        return 1;
    }
    CHECK(wait_ok(child) == 0);
    return device_listing();
}

static int generated(void) {
    CHECK(contents(A "/dynamic", "dynamic:a\n") == 0);
    CHECK(contents(B "/dynamic", "dynamic:b\n") == 0);
    CHECK(put(A "/instance", "left") == 0 && put(B "/instance", "right") == 0);
    CHECK(contents(A "/instance", "left") == 0 && contents(B "/instance", "right") == 0);
    return 0;
}

static int writable(void) {
    char data[32];
    int fd = open(A "/write", O_CREAT | O_RDWR, 0644);
    CHECK(fd >= 3 && write(fd, "ab", 2) == 2 && write(fd, "cd", 2) == 2);
    CHECK(read(fd, data, sizeof(data)) == 0 && close(fd) == 0);
    CHECK(contents(A "/write", "abcd") == 0);
    fd = open(A "/write", O_WRONLY | O_APPEND);
    int other = open(A "/write", O_WRONLY | O_APPEND);
    CHECK(fd >= 3 && other >= 3);
    CHECK(write(fd, "ef", 2) == 2 && write(other, "gh", 2) == 2 && write(fd, "ij", 2) == 2);
    CHECK(FAILS(read(fd, data, 1), EBADF) && close(fd) == 0 && close(other) == 0);
    CHECK(contents(A "/write", "abcdefghij") == 0);
    fd = open(A "/write", O_RDWR | O_TRUNC);
    CHECK(fd >= 3 && read(fd, data, 1) == 0 && close(fd) == 0);
    CHECK(FAILS(open(A "/write", O_RDONLY | O_TRUNC), EINVAL));
    CHECK(FAILS(open(A "/write", 3), EINVAL) && FAILS(open(A "/write", 0x40000000), EINVAL));
    CHECK(FAILS(open(A "/sub", O_WRONLY), EISDIR));
    CHECK(FAILS(open(A "/dynamic", O_DIRECTORY), ENOTDIR));
    const int flags[] = {O_WRONLY, O_RDWR, O_WRONLY | O_APPEND, O_WRONLY | O_TRUNC};
    for (unsigned i = 0; i < sizeof(flags) / sizeof(flags[0]); i++)
        CHECK(FAILS(open("/.__genrt_test__/fixtures/known-content", flags[i]), EROFS));
    CHECK(FAILS(open("/.__genrt_test__/fixtures/new", O_CREAT | O_WRONLY, 0644), EROFS));
    fd = open(A "/errors", O_RDWR);
    CHECK(fd >= 3 && FAILS(read(fd, data, 1), EIO) && FAILS(write(fd, "x", 1), EIO) && close(fd) == 0);
    CHECK(FAILS(open(A "/open-error", O_RDONLY), EIO));
    return 0;
}

static int large_io(void) {
    static unsigned char source[65573], dest[65575];
    for (size_t i = 0; i < sizeof(source); i++) source[i] = (unsigned char)(i * 37u + 11u);
    int fd = open(A "/large", O_CREAT | O_RDWR | O_TRUNC, 0644);
    CHECK(fd >= 3 && FAILS(write(fd, BAD, 8), EFAULT));
    CHECK(FAILS(write(fd, BAD, sizeof(source)), EFAULT));
    CHECK((write(fd, source, (size_t)-1) == -1 && errno == EINVAL));
    size_t total = 0;
    while (total < sizeof(source)) {
        long n = write(fd, source + total, sizeof(source) - total);
        CHECK(n > 0 && (size_t)n == sizeof(source) - total);
        total += (size_t)n;
    }
    CHECK(close(fd) == 0);
    fd = open(A "/large", O_RDONLY);
    CHECK(fd >= 3 && FAILS(read(fd, BAD, 8), EFAULT));
    CHECK((read(fd, dest, (size_t)-1) == -1 && errno == EINVAL));
    static const char readonly[8] = {0};
    CHECK(FAILS(read(fd, (void *)readonly, 8), EFAULT));
    /* The controlled user stack ends eight bytes after this address. */
    volatile unsigned char *edge = (volatile unsigned char *)0x0000007ffffffff8UL;
    unsigned char saved[8];
    for (unsigned i = 0; i < 8; i++) { saved[i] = edge[i]; edge[i] = 0xa5; }
    int partial = FAILS(read(fd, (void *)edge, 16), EFAULT);
    int across_unmapped = FAILS(read(fd, (void *)0x0000007ffffff000UL, 8192), EFAULT);
    int unchanged = 1;
    for (unsigned i = 0; i < 8; i++) { if (edge[i] != 0xa5) unchanged = 0; edge[i] = saved[i]; }
    CHECK(partial && across_unmapped && unchanged);
    CHECK(FAILS(write(fd, "x", 1), EBADF));
    memset(dest, 0xa5, sizeof(dest)); total = 0;
    while (total < sizeof(source)) {
        long n = read(fd, dest + 1 + total, sizeof(source) - total);
        CHECK(n > 0 && (size_t)n == sizeof(source) - total);
        total += (size_t)n;
    }
    CHECK(dest[0] == 0xa5 && dest[sizeof(dest) - 1] == 0xa5);
    CHECK(memcmp(dest + 1, source, sizeof(source)) == 0 && read(fd, dest, 1) == 0);
    CHECK(close(fd) == 0);
    /* A rejected component must not leave an unenumerable created file. */
    char path[sizeof(A) + 258];
    memcpy(path, A "/", sizeof(A));
    memset(path + sizeof(A), 'q', 256);
    path[sizeof(A) + 256] = 0;
    CHECK(FAILS(open(path, O_CREAT | O_WRONLY, 0644), ENAMETOOLONG));
    path[sizeof(A) + 255] = 0;
    CHECK(put(path, "boundary") == 0 && contents(path, "boundary") == 0);
    fd = open(A, O_DIRECTORY); CHECK(fd >= 3);
    unsigned found = 0;
    unsigned char directory[1024] __attribute__((aligned(8)));
    for (;;) {
        long n = getdents64(fd, directory, sizeof(directory)); CHECK(n >= 0);
        if (n == 0) break;
        for (size_t offset = 0; offset < (size_t)n;) {
            CHECK((size_t)n - offset >= 24);
            struct genrt_dirent64 *e = (void *)(directory + offset);
            CHECK(e->d_ino && e->d_reclen >= 24 && e->d_reclen % 8 == 0
                  && e->d_reclen <= (size_t)n - offset);
            size_t len = strnlen(e->d_name, e->d_reclen - 19u);
            CHECK(len && len < e->d_reclen - 19u && len <= GENRT_NAME_MAX);
            if (!strcmp(e->d_name, path + sizeof(A))) found++;
            offset += e->d_reclen;
        }
    }
    CHECK(found == 1 && close(fd) == 0);
    return 0;
}

static int copy_program(const char *source, const char *target) {
    unsigned char bytes[4096];
    int input = open(source, O_RDONLY);
    int output = open(target, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    CHECK(input >= 3 && output >= 3);
    ssize_t count;
    while ((count = read(input, bytes, sizeof(bytes))) > 0) {
        for (ssize_t offset = 0; offset < count;) {
            ssize_t done = write(output, bytes + offset, (size_t)(count - offset));
            CHECK(done > 0 && done <= count - offset);
            offset += done;
        }
    }
    CHECK(count == 0 && fsync(output) == 0 && close(output) == 0 && close(input) == 0);
    return 0;
}

static int creation_mask(void) {
    struct stat st;
    CHECK(umask(07027) == 0022);
    int dir = open(A, O_DIRECTORY);
    CHECK(dir >= 3 && mkdirat(dir, "masked", 0777) == 0);
    CHECK(fstatat(dir, "masked", &st, 0) == 0 && (st.st_mode & 0777) == 0750);
    int fd = openat(dir, "masked/file", O_CREAT | O_EXCL | O_WRONLY, 0666);
    CHECK(fd >= 3 && fstat(fd, &st) == 0 && (st.st_mode & 0777) == 0640);
    CHECK(fchmodat(dir, "masked/file", 0677, AT_SYMLINK_NOFOLLOW) == 0);
    const struct timespec times[2] = {{123, 456}, {789, 987654321}};
    CHECK(futimens(fd, times) == 0 && fstat(fd, &st) == 0);
    CHECK((st.st_mode & 0777) == 0677 && st.st_atime == 123 && st.st_atim.tv_nsec == 456
          && st.st_mtime == 789 && st.st_mtim.tv_nsec == 987654321);
    CHECK(futimens(fd, NULL) == 0 && fstat(fd, &st) == 0
          && st.st_atime == st.st_mtime && st.st_atim.tv_nsec == st.st_mtim.tv_nsec);
    CHECK(close(fd) == 0 && close(dir) == 0);

    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        CHECK(umask(0077) == 0027);
        CHECK(FAILS(execve(A "/no-such-program", NULL, NULL), ENOENT));
        CHECK(umask(0007) == 0077);
        char *args[] = {"vfs-case", "umask-exec", NULL};
        execve(SELF, args, NULL);
        return failure(__LINE__);
    }
    CHECK(wait_ok(child) == 0);

    /* sbase mkdir reads and clears the mask before computing its own mode. */
    mode_t old = umask(0);
    CHECK(old == 0027);
    CHECK(mkdir(A "/explicit", 0777 & ~old) == 0);
    CHECK(stat(A "/explicit", &st) == 0 && (st.st_mode & 0777) == 0750);
    CHECK(FAILS(mkdir("/readonly", 0777), EROFS));
    CHECK(umask(0022) == 0);
    return 0;
}

static int inheritance(void) {
    char bytes[4], cwd[128];
    /* This writable backend has no special executable-image interface.
     * Its delayed open also suspends exec on the calling thread's stack. */
    CHECK(copy_program(SELF, A "/deferred-exec") == 0);
    CHECK(put(A "/shared", "abcdef") == 0);
    int fd = open(A "/shared", O_RDONLY), independent = open(A "/shared", O_RDONLY);
    CHECK(fd >= 3 && independent >= 3 && read(fd, bytes, 2) == 2 && memcmp(bytes, "ab", 2) == 0);
    struct stat before, after;
    CHECK(stat(A "/shared", &before) == 0 && before.st_size == 6);
    pid_t child = fork(); CHECK(child >= 0);
    if (child == 0) {
        CHECK(fstat(fd, &after) == 0 && before.st_ino == after.st_ino && before.st_dev == after.st_dev);
        CHECK(read(fd, bytes, 2) == 2 && memcmp(bytes, "cd", 2) == 0);
        CHECK(close(fd) == 0 && chdir(B "/sub") == 0); return 0;
    }
    CHECK(wait_ok(child) == 0 && read(fd, bytes, 2) == 2 && memcmp(bytes, "ef", 2) == 0);
    CHECK(getcwd(cwd, sizeof(cwd)) && strcmp(cwd, "/") == 0);
    CHECK(read(independent, bytes, 2) == 2 && memcmp(bytes, "ab", 2) == 0);
    CHECK(close(fd) == 0 && close(independent) == 0);
    fd = open("/.__genrt_test__/fixtures/directory", O_DIRECTORY);
    CHECK(fd >= 3 && entry(fd, "a", 1, GENRT_DT_REG) == 0);
    child = fork(); CHECK(child >= 0);
    if (child == 0) {
        int alias = dup(fd);
        CHECK(alias >= 0 && fstat(alias, &before) == 0 && S_ISDIR(before.st_mode));
        CHECK(fstatat(fd, ".", &after, 0) == 0 && before.st_dev == after.st_dev
              && before.st_ino == after.st_ino && fstatat(alias, "a", &after, 0) == 0);
        CHECK(entry(alias, "b", 2, GENRT_DT_REG) == 0);
        return 0;
    }
    CHECK(wait_ok(child) == 0 && getdents64(fd, bytes, sizeof(bytes)) == 0 && close(fd) == 0);
    CHECK(chdir(A "/sub") == 0);
    fd = open("seed", O_RDONLY); CHECK(fd == 3 && read(fd, bytes, 2) == 2);
    int dir = open(".", O_DIRECTORY); CHECK(dir == 4);
    int writable = open(A "/exec-write", O_CREAT | O_RDWR | O_TRUNC, 0644);
    CHECK(writable == 5 && write(writable, "ab", 2) == 2);
    CHECK(FAILS(execve("missing", NULL, NULL), ENOENT));
    CHECK(entry(dir, "seed", 1, GENRT_DT_REG) == 0);
    char *args[] = {"vfs-case", "exec-probe", NULL};
    execve(A "/deferred-exec", args, NULL);
    return failure(__LINE__);
}

static int exec_probe(void) {
    char cwd[128], bytes[32];
    CHECK(getcwd(cwd, sizeof(cwd)) && strcmp(cwd, A "/sub") == 0);
    CHECK(read(3, bytes, sizeof(bytes)) == 5 && memcmp(bytes, "ed:a\n", 5) == 0);
    CHECK(getdents64(4, bytes, sizeof(bytes)) == 0);
    CHECK(write(5, "cd", 2) == 2 && close(5) == 0);
    CHECK(contents(A "/exec-write", "abcd") == 0);
    CHECK(close(3) == 0 && close(4) == 0 && contents("seed", "seed:a\n") == 0);
    return 0;
}

static int capacity(void) {
    int fds[29]; char byte;
    CHECK(put(A "/write", "preserved") == 0);
    for (int i = 0; i < 29; i++) { fds[i] = open(A "/dynamic", O_RDONLY); CHECK(fds[i] == i + 3); }
    struct stat info;
    CHECK(stat(A "/write", &info) == 0 && fstat(fds[0], &info) == 0 && access("/bin", X_OK) == 0);
    pid_t child = fork(); CHECK(child >= 0);
    if (child == 0) {
        char *args[] = {"sleep", "0", NULL};
        execve("/bin/sleep", args, NULL);
        return failure(__LINE__);
    }
    CHECK(wait_ok(child) == 0);
    CHECK(FAILS(open(A "/capacity-no-create", O_CREAT | O_WRONLY, 0644), EMFILE));
    CHECK(FAILS(open(A "/write", O_WRONLY | O_TRUNC), EMFILE));
    CHECK(close(fds[7]) == 0 && open(A "/dynamic", O_RDONLY) == fds[7]);
    for (int i = 0; i < 29; i++) CHECK(close(fds[i]) == 0);
    CHECK(FAILS(open(A "/capacity-no-create", O_RDONLY), ENOENT));
    CHECK(contents(A "/write", "preserved") == 0);
    const int invalid[] = {-1, 3, 32, 0x7fffffff};
    for (unsigned i = 0; i < sizeof(invalid) / sizeof(invalid[0]); i++) {
        CHECK(FAILS(read(invalid[i], &byte, 0), EBADF) && FAILS(write(invalid[i], &byte, 0), EBADF));
        CHECK(FAILS(read(invalid[i], &byte, 1), EBADF) && FAILS(write(invalid[i], &byte, 1), EBADF));
        CHECK(FAILS(close(invalid[i]), EBADF));
    }
    int fd = open(A "/write", O_RDWR);
    CHECK(fd == 3 && read(fd, BAD, 0) == 0 && write(fd, BAD, 0) == 0 && close(fd) == 0);
    for (int i = 0; i < 3; i++) {
        CHECK(close(i) == 0 && FAILS(read(i, &byte, 0), EBADF));
        fd = open(A "/write", O_RDONLY);
        CHECK(fd == 0 && close(fd) == 0);
    }
    return 0;
}

static int cleanup(void) {
    struct stats before, after;
    CHECK(stats(&before) == 0);
    CHECK(before.opens == before.closes + before.live);
    for (int i = 0; i < 4; i++) {
        CHECK(FAILS(open(A "/open-error", O_RDONLY), EIO));
        pid_t child = fork(); CHECK(child >= 0);
        if (child == 0) {
            CHECK(open(A "/dynamic", O_RDONLY) >= 3 && chdir(A "/sub") == 0);
            if (i == 1) { volatile unsigned char byte = *(volatile unsigned char *)BAD; (void)byte; return 42; }
            if (i == 3) { genrt_syscall0(0x7fffffff); return 42; }
            return 0;
        }
        int status = 0;
        CHECK(waitpid(child, &status, 0) == child);
        CHECK((i & 1) ? status == 0x7f : (WIFEXITED(status) && WEXITSTATUS(status) == 0));
    }
    CHECK(stats(&after) == 0 && after.live == before.live);
    CHECK(after.opens == after.closes + after.live);
    CHECK(after.opens - before.opens == 9 && after.closes - before.closes == 9);
    int fd = open(A "/dynamic", O_RDONLY); CHECK(fd >= 3);
    CHECK(stats(&before) == 0);
    pid_t child = fork(); CHECK(child >= 0);
    if (child == 0) { CHECK(close(fd) == 0); return 0; }
    CHECK(wait_ok(child) == 0 && stats(&after) == 0 && after.live == before.live);
    CHECK(close(fd) == 0 && stats(&after) == 0 && after.live + 1 == before.live);
    CHECK(stats(&before) == 0);
    fd = open(A "/dynamic", O_RDONLY); CHECK(fd >= 3);
    pid_t children[8]; unsigned count = 0; int exhausted = 0;
    for (unsigned i = 0; i < 8; i++) {
        child = fork();
        if (child < 0) { exhausted = 1; break; }
        if (child == 0) return 0;
        children[count++] = child;
    }
    CHECK(exhausted && count > 0);
    for (unsigned i = 0; i < count; i++) CHECK(wait_ok(children[i]) == 0);
    char byte;
    CHECK(read(fd, &byte, 1) == 1 && byte == 'd' && close(fd) == 0);
    CHECK(stats(&after) == 0 && after.live == before.live);
    return 0;
}

static int worker_gate(unsigned worker) {
    CHECK(put(worker ? A "/ready-b" : A "/ready-a", "ready") == 0);
    int fd = open(A "/start", O_RDONLY); CHECK(fd >= 3);
    for (unsigned i = 0; i < 1000; i++) {
        char byte;
        long n = read(fd, &byte, 1);
        if (n == 1) { CHECK(byte == 'g' && close(fd) == 0); return 0; }
        CHECK(n == 0 && usleep(100) == 0);
    }
    return failure(__LINE__);
}

static int release_workers(void) {
    for (unsigned i = 0; i < 1000; i++) {
        char bytes[8];
        int a = open(A "/ready-a", O_RDONLY), b = open(A "/ready-b", O_RDONLY);
        CHECK(a >= 3 && b >= 3);
        long na = read(a, bytes, sizeof(bytes)), nb = read(b, bytes, sizeof(bytes));
        CHECK(close(a) == 0 && close(b) == 0);
        if (na == 5 && nb == 5) return put(A "/start", "go");
        CHECK(na >= 0 && nb >= 0 && usleep(100) == 0);
    }
    return failure(__LINE__);
}

static int reset_gate(void) {
    CHECK(put(A "/ready-a", "") == 0 && put(A "/ready-b", "") == 0);
    return put(A "/start", "");
}

static int concurrent(void) {
    unsigned char records[64];
    for (unsigned i = 0; i < sizeof(records); i++) records[i] = (unsigned char)i;
    int fd = open(A "/records", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    CHECK(fd >= 3 && write(fd, records, sizeof(records)) == sizeof(records) && close(fd) == 0);
    fd = open(A "/records", O_RDONLY); CHECK(fd >= 3);
    CHECK(reset_gate() == 0);
    pid_t children[2];
    for (unsigned worker = 0; worker < 2; worker++) {
        CHECK(sched_setforkaffinity((int)worker + 1) == 0);
        children[worker] = fork(); CHECK(children[worker] >= 0);
        if (children[worker] == 0) {
            CHECK(worker_gate(worker) == 0);
            unsigned char seen[64]; size_t count = 0;
            for (;;) { long n = read(fd, seen + count, 1); CHECK(n == 0 || n == 1); if (!n) break; count++; CHECK(count <= 64); }
            const char *out = worker ? A "/seen-b" : A "/seen-a";
            int result = open(out, O_CREAT | O_WRONLY | O_TRUNC, 0644); CHECK(result >= 3);
            CHECK(write(result, seen, count) == (long)count && close(result) == 0);
            return 0;
        }
    }
    CHECK(release_workers() == 0);
    CHECK(wait_ok(children[0]) == 0 && wait_ok(children[1]) == 0 && close(fd) == 0);
    unsigned seen[64] = {0}; unsigned total = 0;
    for (unsigned worker = 0; worker < 2; worker++) {
        fd = open(worker ? A "/seen-b" : A "/seen-a", O_RDONLY); CHECK(fd >= 3);
        long n = read(fd, records, sizeof(records)); CHECK(n >= 0 && n <= 64);
        for (long j = 0; j < n; j++) { CHECK(records[j] < 64); seen[records[j]]++; total++; }
        CHECK(close(fd) == 0);
    }
    CHECK(total == 64); for (unsigned i = 0; i < 64; i++) CHECK(seen[i] == 1);
    CHECK(put(A "/append", "") == 0);
    CHECK(reset_gate() == 0);
    for (unsigned worker = 0; worker < 2; worker++) {
        CHECK(sched_setforkaffinity((int)worker + 1) == 0);
        children[worker] = fork(); CHECK(children[worker] >= 0);
        if (children[worker] == 0) {
            CHECK(worker_gate(worker) == 0);
            int out = open(A "/append", O_WRONLY | O_APPEND); CHECK(out >= 3);
            for (unsigned i = 0; i < 32; i++) { unsigned char r[4] = {(unsigned char)worker, (unsigned char)i, 0x55, 0xaa}; CHECK(write(out, r, 4) == 4); }
            CHECK(close(out) == 0); return 0;
        }
    }
    CHECK(release_workers() == 0 && wait_ok(children[0]) == 0 && wait_ok(children[1]) == 0);
    unsigned char all[256]; unsigned counts[2][32] = {{0}};
    fd = open(A "/append", O_RDONLY); CHECK(fd >= 3 && read(fd, all, sizeof(all)) == sizeof(all));
    CHECK(read(fd, records, 1) == 0 && close(fd) == 0);
    for (unsigned i = 0; i < sizeof(all); i += 4) {
        CHECK(all[i] < 2 && all[i+1] < 32 && all[i+2] == 0x55 && all[i+3] == 0xaa);
        counts[all[i]][all[i+1]]++;
    }
    for (unsigned w = 0; w < 2; w++) for (unsigned i = 0; i < 32; i++) CHECK(counts[w][i] == 1);
    return 0;
}

static int mutation_progress(unsigned long expected) {
    char text[32];
    int fd = open(A "/mutation-progress", O_RDONLY); CHECK(fd >= 3);
    long n = read(fd, text, sizeof(text) - 1); CHECK(n > 0 && close(fd) == 0);
    text[n] = 0;
    unsigned long observed = 0;
    for (long i = 0; i < n; i++) { CHECK(text[i] >= '0' && text[i] <= '9'); observed = observed * 10 + (unsigned)(text[i] - '0'); }
    CHECK(observed >= expected);
    return 0;
}

static int deferred_mutations(void) {
    struct stats before, now, after;
    /* A suspended create owns the namespace. Observe it via existing OFDs,
       without performing another lookup in the same filesystem. */
    int monitor = open(A "/stats", O_RDONLY);
    int progress = open(A "/mutation-progress", O_CREAT | O_TRUNC | O_WRONLY, 0644);
    CHECK(monitor >= 3 && progress >= 3 && write(progress, "0", 1) == 1);
    CHECK(read_stats(monitor, &before) == 0);
    CHECK(sched_setforkaffinity(1) == 0);
    pid_t child = fork(); CHECK(child >= 0);
    if (child == 0) {
        /* A new empty file needs no second truncate after publication. */
        int fd = open(A "/deferred-record", O_CREAT | O_EXCL | O_RDWR | O_TRUNC, 0644);
        CHECK(fd >= 3 && mutation_progress(2) == 0);
        CHECK(write(fd, "old", 3) == 3 && mutation_progress(3) == 0 && close(fd) == 0);
        fd = open(A "/deferred-record", O_WRONLY | O_TRUNC);
        CHECK(fd >= 3 && mutation_progress(5) == 0);
        CHECK(write(fd, "A", 1) == 1 && mutation_progress(6) == 0 && close(fd) == 0);
        fd = open(A "/deferred-record", O_WRONLY | O_APPEND);
        CHECK(fd >= 3 && mutation_progress(7) == 0);
        CHECK(write(fd, "BC", 2) == 2 && mutation_progress(8) == 0);
        CHECK(write(fd, "DE", 2) == 2 && mutation_progress(9) == 0);
        /* The backend sleeps after each seek, before returning its result. */
        int alias = dup(fd);
        CHECK(alias >= 3 && lseek(fd, -2, SEEK_END) == 3);
        CHECK(lseek(alias, 1, SEEK_CUR) == 4 && close(alias) == 0);
        CHECK(close(fd) == 0);
        return 0;
    }
    unsigned long published = 0;
    unsigned observed_stages = 0;
    for (unsigned i = 0; i < 3000; i++) {
        CHECK(lseek(monitor, 0, SEEK_SET) == 0 && read_stats(monitor, &now) == 0);
        unsigned long submitted = now.dc + now.dop + now.dt + now.dw
            - before.dc - before.dop - before.dt - before.dw;
        unsigned long resumed = now.rc + now.ro + now.rt + now.rw
            - before.rc - before.ro - before.rt - before.rw;
        CHECK(submitted <= 9 && resumed <= submitted);
        if (submitted > published && submitted > resumed) {
            char text[32];
            int n = snprintf(text, sizeof(text), "%lu", submitted);
            CHECK(n > 0 && (size_t)n < sizeof(text) && lseek(progress, 0, SEEK_SET) == 0);
            CHECK(write(progress, text, (size_t)n) == n);
            published = submitted;
            observed_stages++;
        }
        if (resumed == 9) break;
        CHECK(usleep(100) == 0);
    }
    CHECK(published == 9 && observed_stages == 9 && wait_ok(child) == 0);
    CHECK(lseek(monitor, 0, SEEK_SET) == 0 && read_stats(monitor, &after) == 0);
    CHECK(after.live == before.live && close(progress) == 0 && close(monitor) == 0);
    CHECK(after.dc == before.dc + 1 && after.rc == before.rc + 1);
    CHECK(after.dop == before.dop + 3 && after.ro == before.ro + 3);
    CHECK(after.dt == before.dt + 1 && after.rt == before.rt + 1);
    CHECK(after.dw == before.dw + 4 && after.rw == before.rw + 4);
    CHECK(contents(A "/deferred-record", "ABCDE") == 0);
    int checkpoint = open(A "/pending-control", O_WRONLY);
    CHECK(checkpoint >= 3 && write(checkpoint, "stack", 5) == 5 && close(checkpoint) == 0);
    return 0;
}

static int pending(void) {
    struct stats before, observed, after;
    int control = open(A "/pending-control", O_WRONLY); CHECK(control >= 3);
    CHECK(write(control, "0", 1) == 1 && close(control) == 0);
    CHECK(put(A "/progress", "") == 0);
    CHECK(put(A "/pending-peer", "") == 0);
    int fd = open(A "/pending", O_RDONLY); CHECK(fd >= 3);
    CHECK(stats(&before) == 0 && sched_setforkaffinity(1) == 0);
    pid_t first = fork(); CHECK(first >= 0);
    if (first == 0) {
        char bytes[8];
        CHECK(read(fd, bytes, 5) == 5 && memcmp(bytes, "pendi", 5) == 0);
        CHECK(contents(A "/progress", "go") == 0); return 0;
    }
    int inflight = 0;
    for (unsigned i = 0; i < 1000; i++) {
        CHECK(stats(&observed) == 0);
        if (observed.pending == before.pending + 1 && observed.completed == before.completed) { inflight = 1; break; }
        CHECK(usleep(100) == 0);
    }
    CHECK(inflight);
    CHECK(sched_setforkaffinity(2) == 0);
    pid_t second = fork(); CHECK(second >= 0);
    if (second == 0) {
        CHECK(put(A "/pending-peer", "ready") == 0);
        char bytes[8]; CHECK(read(fd, bytes, 5) == 5 && memcmp(bytes, "ng:a\n", 5) == 0); return 0;
    }
    int peer_ready = 0;
    for (unsigned i = 0; i < 1000; i++) {
        int control = open(A "/pending-peer", O_RDONLY); CHECK(control >= 3);
        char bytes[8]; long n = read(control, bytes, sizeof(bytes)); CHECK(close(control) == 0);
        if (n == 5 && memcmp(bytes, "ready", 5) == 0) { peer_ready = 1; break; }
        CHECK(n == 0 && usleep(100) == 0);
    }
    /* Pending ownership must survive beyond the fixture's former 10 ms delay. */
    CHECK(peer_ready && usleep(20000) == 0 && stats(&observed) == 0);
    CHECK(observed.pending == before.pending + 1 && observed.completed == before.completed);
    CHECK(put(A "/progress", "go") == 0);
    control = open(A "/pending-control", O_WRONLY); CHECK(control >= 3);
    CHECK(write(control, "1", 1) == 1 && close(control) == 0);
    CHECK(wait_ok(first) == 0 && wait_ok(second) == 0);
    CHECK(stats(&after) == 0 && after.pending == before.pending + 1 && after.completed == before.completed + 2);
    CHECK(close(fd) == 0);
    return 0;
}

#define LINKS A "/links"
static int links_and_nodes(void) {
    struct stat st, other;
    char buf[32];
    CHECK(mkdir(LINKS, 0755) == 0);
    int dir = open(LINKS, O_DIRECTORY);
    CHECK(dir >= 3 && symlinkat("./missing", dir, "link") == 0);
    CHECK(lstat(LINKS "/link", &st) == 0 && S_ISLNK(st.st_mode) && st.st_size == 9);
    CHECK(FAILS(stat(LINKS "/link", &other), ENOENT));
    CHECK(FAILS(symlink("new", LINKS "/link"), EEXIST));
    CHECK(FAILS(openat(dir, "link", O_CREAT | O_EXCL | O_RDWR, 0600), EEXIST));
    CHECK(FAILS(openat(dir, "link", O_CREAT | O_NOFOLLOW, 0600), ELOOP));
    CHECK(FAILS(fstatat(dir, "missing", &other, 0), ENOENT));
    memset(buf, '!', sizeof(buf));
    CHECK(readlinkat(dir, "link", buf, 4) == 4 && !memcmp(buf, "./mi!", 5));
    CHECK(readlink(LINKS "/link", buf, sizeof(buf)) == 9 && !memcmp(buf, "./missing!", 10));
    CHECK(FAILS(readlinkat(dir, "link", buf, 0), EINVAL));
    CHECK(FAILS(readlinkat(dir, "link", BAD, 4), EFAULT));
    CHECK(lchown(LINKS "/link", 0, 0) == 0 && FAILS(chown(LINKS "/link", 0, 0), ENOENT));
    DIR *stream = opendir(LINKS);
    CHECK(stream);
    struct dirent *entry = readdir(stream);
    CHECK(entry && entry->d_type == DT_LNK && entry->d_ino == st.st_ino
          && !strcmp(entry->d_name, "link") && closedir(stream) == 0);
    CHECK(put(LINKS "/link", "data") == 0 && contents(LINKS "/missing", "data") == 0);
    CHECK(FAILS(readlinkat(dir, "missing", buf, sizeof(buf)), EINVAL));
    CHECK(FAILS(stat(LINKS "/link/", &st), ENOTDIR));
    CHECK(fchmodat(dir, "link", 0700, AT_SYMLINK_NOFOLLOW) == 0
          && chmod(LINKS "/link", 0640) == 0 && lstat(LINKS "/link", &st) == 0
          && (st.st_mode & 0777) == 0700 && stat(LINKS "/link", &other) == 0
          && S_ISREG(other.st_mode) && (other.st_mode & 0777) == 0640);

    CHECK(symlink(B "/sub", LINKS "/absolute") == 0
          && symlink("absolute", LINKS "/nested") == 0);
    CHECK(contents(LINKS "/nested/seed", "seed:b\n") == 0);
    char *resolved = realpath(LINKS "/nested/../../mount-a/links/link", NULL);
    CHECK(resolved && !strcmp(resolved, LINKS "/missing"));
    free(resolved);
    CHECK(lstat(LINKS "/nested/", &st) == 0 && S_ISDIR(st.st_mode));
    CHECK(FAILS(symlink("x", LINKS "/nested/"), EEXIST)
          && FAILS(symlink("x", LINKS "/missing/"), ENOTDIR));
    CHECK(mkdirat(dir, "child", 0700) == 0 && symlinkat("..", dir, "child/up") == 0);
    int childdir = openat(dir, "child", O_DIRECTORY);
    CHECK(childdir >= 3 && chmod(LINKS, 0600) == 0);
    CHECK(fstatat(childdir, "up", &st, 0) == 0 && fstat(dir, &other) == 0
          && st.st_ino == other.st_ino && FAILS(fstatat(childdir, "up/", &st, 0), EACCES));
    CHECK(chmod(LINKS, 0755) == 0 && close(childdir) == 0);
    CHECK(symlink("loop2", LINKS "/loop1") == 0 && symlink("loop1", LINKS "/loop2") == 0
          && FAILS(stat(LINKS "/loop1", &st), ELOOP) && lstat(LINKS "/loop1", &st) == 0);
    CHECK(renameat(dir, "link", dir, "nested") == 0 && unlinkat(dir, "nested", 0) == 0
          && contents(LINKS "/missing", "data") == 0 && contents(B "/sub/seed", "seed:b\n") == 0);
    CHECK(symlink(SELF, LINKS "/program") == 0);
    pid_t child = fork();
    if (!child) {
        char *args[] = {"vfs-case", "link-exec", NULL};
        execve(LINKS "/program", args, NULL);
        _exit(126);
    }
    CHECK(wait_ok(child) == 0);

    umask(0027);
    CHECK(mknodat(dir, "ordinary", S_IFREG | 0666, 0) == 0
          && fstatat(dir, "ordinary", &st, 0) == 0 && S_ISREG(st.st_mode)
          && (st.st_mode & 0777) == 0640 && FAILS(mknodat(dir, "ordinary", 0600, 0), EEXIST));
    CHECK(stat("/dev/console", &other) == 0
          && mknodat(dir, "console", S_IFCHR | 0666, other.st_rdev) == 0
          && fstatat(dir, "console", &st, 0) == 0 && S_ISCHR(st.st_mode)
          && st.st_rdev == other.st_rdev && (st.st_mode & 0777) == 0640
          && FAILS(openat(dir, "console", O_RDWR), ENOTSUP) && isatty(STDOUT_FILENO));
    dev_t disk = makedev(259, 12345);
    CHECK(mknod(LINKS "/disk", S_IFBLK | 0600, disk) == 0 && stat(LINKS "/disk", &st) == 0
          && S_ISBLK(st.st_mode) && st.st_rdev == disk && FAILS(open(LINKS "/disk", O_RDONLY), ENOTSUP));
    CHECK(FAILS(mknodat(dir, "bad", S_IFCHR, 0), EINVAL)
          && FAILS(mknodat(dir, "bad", S_IFDIR, 0), EINVAL)
          && FAILS(mknodat(dir, "bad", S_IFIFO, 0), ENOTSUP)
          && FAILS(mknodat(dir, "bad", S_IFSOCK, 0), ENOTSUP)
          && FAILS(fstatat(dir, "bad", &st, 0), ENOENT));
    CHECK(FAILS(symlink("x", "/no-link"), EROFS)
          && FAILS(mknod("/dev/inert", S_IFBLK, disk), EROFS)
          && FAILS(symlink("x", "/dev/inert"), EROFS) && FAILS(lstat("/dev/inert", &st), ENOENT));
    CHECK(close(dir) == 0);
    return 0;
}

#include "poll_case.h"
#include "sbase_copy.h"

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    if (!strcmp(argv[1], "mount-paths")) return paths();
    if (!strcmp(argv[1], "devfs")) return devfs();
    if (!strcmp(argv[1], "poll")) return poll_case();
    if (!strcmp(argv[1], "links-and-nodes")) return links_and_nodes();
    if (!strcmp(argv[1], "sbase-copy")) return sbase_copy();
    if (!strcmp(argv[1], "sbase-links")) return sbase_links();
    if (!strcmp(argv[1], "sbase-depth")) return sbase_depth();
    if (!strcmp(argv[1], "link-exec")) return 0;
    if (!strcmp(argv[1], "procfs")) return procfs();
    if (!strcmp(argv[1], "generated-instances")) return generated();
    if (!strcmp(argv[1], "writable-io")) return writable();
    if (!strcmp(argv[1], "bounded-io")) return large_io();
    if (!strcmp(argv[1], "umask")) return creation_mask();
    if (!strcmp(argv[1], "umask-exec")) return umask(0) == 0007 ? 0 : failure(__LINE__);
    if (!strcmp(argv[1], "fork-exec")) return inheritance();
    if (!strcmp(argv[1], "exec-probe")) return exec_probe();
    if (!strcmp(argv[1], "fd-capacity")) return capacity();
    if (!strcmp(argv[1], "cleanup")) return cleanup();
    if (!strcmp(argv[1], "concurrent-io")) return concurrent();
    if (!strcmp(argv[1], "pending-progress")) return pending();
    if (!strcmp(argv[1], "deferred-mutations")) return deferred_mutations();
    if (!strcmp(argv[1], "unmount-rollback")) {
        CHECK(umount(B) == -GENRT_EIO);
        CHECK(contents(B "/dynamic", "dynamic:b\n") == 0);
        CHECK(umount(B) == 0 && FAILS(open(B "/dynamic", O_RDONLY), ENOENT));
        return 0;
    }
    return 2;
}
