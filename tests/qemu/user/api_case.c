#include "artifact_marker.h"
#include "affinity.h"
#include "syscall.h"
#include <sys/stat.h>
#include <sys/utsname.h>
#include <limits.h>
#include <genrt/errno.h>
#include <sys/sysmacros.h>
#include <dirent.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>
#include "support_case.h"
#include "account_case.h"
#include "directory_case.h"

#define DIRENT64_HEADER_SIZE 19
#define TASKSET_LARGE_ARG_BYTES 62000
#define LINUX_REBOOT_MAGIC1 0xfee1dead
#define LINUX_REBOOT_MAGIC2 672274793
#define LINUX_REBOOT_CMD_RESTART 0x01234567

#include <string.h>

static int metadata(void) {
    const char *path = "/.__genrt_test__/fixtures/known-content";
    struct stat file, other;
    if (stat(path, &file) || !S_ISREG(file.st_mode) || (file.st_mode & 0777) != 0644
        || file.st_size != 19 || file.st_nlink != 1 || file.st_blocks || file.st_rdev
        || file.st_atime || file.st_mtime || file.st_ctime || file.st_mtim.tv_nsec
        || file.st_uid || file.st_gid || !file.st_dev || !file.st_ino
        || lstat(path, &other) || memcmp(&file, &other, sizeof(file))) return 10;
    int dir = open("/.__genrt_test__/fixtures", O_DIRECTORY);
    if (dir < 0 || fstatat(dir, "./directory/../known-content", &other, AT_SYMLINK_NOFOLLOW)
        || other.st_ino != file.st_ino || other.st_dev != file.st_dev
        || faccessat(dir, "known-content", R_OK, AT_EACCESS)
        || fstatat(-1, path, &other, 0) || faccessat(-1, path, F_OK, 0)
        || close(dir) || stat("bin/ls", &other) || access("/bin/ls", X_OK | R_OK)) return 11;
    char component[300];
    memset(component, 'x', sizeof component - 1);
    component[sizeof component - 1] = 0;
    if (access(path, R_OK | X_OK) != -1 || errno != EACCES
        || access(path, W_OK) != -1 || errno != EROFS
        || access("no-such", F_OK) != -1 || errno != ENOENT
        || stat("", &other) != -1 || errno != ENOENT
        || stat("bin/ls/", &other) != -1 || errno != ENOTDIR
        || stat(component, &other) != -1 || errno != ENAMETOOLONG
        || fstat(-1, &other) != -1 || errno != EBADF
        || fstatat(-100, ".", &other, 0) != -1 || errno != EBADF
        || faccessat(dir, ".", R_OK, 0) != -1 || errno != EBADF
        || fstatat(1, ".", &other, 0) != -1 || errno != ENOTDIR) return 12;
    if (fstatat(AT_FDCWD, path, &other, AT_EACCESS) != -1 || errno != EINVAL
        || faccessat(dir, path, R_OK, AT_SYMLINK_NOFOLLOW) != -1 || errno != EINVAL
        || access(path, 8) != -1 || errno != EINVAL
        || fstat(1, (void *)0x6000000000UL) != -1 || errno != EFAULT
        || access((const char *)0x6000000000UL, F_OK) != -1 || errno != EFAULT) return 13;
    memset(&other, 0xa5, sizeof other);
    if (genrt_syscall4(SYS_FSTATAT, GENRT_AT_FDCWD, (long)"bin/ls", (long)&other,
                       GENRT_AT_SYMLINK_NOFOLLOW) || !S_ISREG(other.st_mode)
        || genrt_syscall4(SYS_FSTATAT, -1, (long)path, (long)&other, 1) != -GENRT_EINVAL
        || genrt_syscall4(SYS_FACCESSAT, -1, (long)path, R_OK, 2) != -GENRT_EINVAL
        || genrt_syscall2(SYS_FSTAT, 0, (long)path) != -GENRT_EFAULT
        || genrt_syscall2(SYS_FSTAT, 0, 0) != -GENRT_EFAULT) return 14;
    DIR *dev = opendir("/dev");
    if (!dev || fstat(dirfd(dev), &other) || !S_ISDIR(other.st_mode)
        || other.st_dev == file.st_dev || other.st_rdev != 0) return 15;
    struct dirent *shm = readdir(dev);
    if (!shm || shm->d_type != DT_DIR || strcmp(shm->d_name, "shm")) return 16;
    const char *names[] = {"console", "uart0"};
    for (unsigned i = 0; i < 2; ++i) {
        struct dirent *entry = readdir(dev);
        if (!entry || entry->d_type != DT_CHR || strcmp(entry->d_name, names[i])) return 16;
    }
    if (readdir(dev) || closedir(dev)) return 17;
    return 0;
}

static int configuration(void) {
    if (sysconf(_SC_NPROCESSORS_CONF) != 1 || sysconf(_SC_NPROCESSORS_ONLN) != 1
        || sysconf(_SC_PAGESIZE) != GENRT_PAGE_SIZE || sysconf(_SC_PAGE_SIZE) != GENRT_PAGE_SIZE
        || sysconf(_SC_HOST_NAME_MAX) != HOST_NAME_MAX) return 1;
    errno = EIO;
    if (sysconf(_SC_LOGIN_NAME_MAX) != -1 || errno != EIO
        || sysconf(-1) != -1 || errno != EINVAL) return 2;
    char bin[sizeof("/bin")];
    if (confstr(_CS_PATH, NULL, 0) != sizeof(bin)
        || confstr(_CS_PATH, bin, sizeof(bin)) != sizeof(bin) || strcmp(bin, "/bin")
        || confstr(_CS_PATH, bin, 2) != sizeof(bin) || strcmp(bin, "/")
        || confstr(-1, bin, sizeof(bin)) || errno != EINVAL) return 3;

    int fd = open("/bin", O_DIRECTORY);
    if (fd < 0 || pathconf("bin/../bin", _PC_NAME_MAX) != NAME_MAX
        || fpathconf(fd, _PC_PATH_MAX) != PATH_MAX || close(fd)) return 4;
    if (fpathconf(fd, _PC_NAME_MAX) != -1 || errno != EBADF
        || pathconf("/missing", _PC_NAME_MAX) != -1 || errno != ENOENT
        || pathconf("/bin/ls/..", _PC_PATH_MAX) != -1 || errno != ENOTDIR
        || pathconf("/", -1) != -1 || errno != EINVAL) return 5;
    static char path[PATH_MAX + 1];
    memset(path, '/', PATH_MAX);
    if (pathconf(path, _PC_PATH_MAX) != -1 || errno != ENAMETOOLONG) return 6;
    path[PATH_MAX - 1] = 0;
    return pathconf(path, _PC_PATH_MAX) == PATH_MAX ? 0 : 7;
}

static int system_identity(void) {
    const struct utsname expected = {"genrt", "genrt", EXPECT_RELEASE, EXPECT_VERSION, "aarch64"};
    struct utsname info;
    memset(&info, 0xff, sizeof(info));
    if (genrt_syscall1(SYS_UNAME, (long)&info) || memcmp(&info, &expected, sizeof(info))) return 1;
    if (genrt_syscall1(SYS_UNAME, 0) != -GENRT_EFAULT
        || genrt_syscall1(SYS_UNAME, (long)"readonly") != -GENRT_EFAULT
        || uname(NULL) != -1 || errno != EFAULT) return 2;

    char full[HOST_NAME_MAX], name[HOST_NAME_MAX + 1];
    memset(full, 'x', sizeof(full));
    if (sethostname(full, sizeof(full)) || uname(&info)
        || memcmp(info.nodename, full, sizeof(full)) || info.nodename[HOST_NAME_MAX]) return 3;
    if (genrt_syscall2(SYS_SETHOSTNAME, 0, 3) != -GENRT_EFAULT
        || sethostname("a\0b", 3) != -1 || errno != EINVAL
        || sethostname("", 0) != -1 || errno != EINVAL
        || sethostname(info.nodename, sizeof(info.nodename)) != -1 || errno != EINVAL) return 4;
    name[0] = '!';
    if (gethostname(name, HOST_NAME_MAX) != -1 || errno != ENAMETOOLONG || name[0] != '!'
        || gethostname(name, sizeof(name)) || strcmp(name, info.nodename)) return 5;
    if (sethostname("genrt", 5) || uname(&info) || memcmp(&info, &expected, sizeof(info))) return 6;
    return 0;
}

static int procfs_files(void) {
    static const char *names[] = {"uptime", "version", "meminfo", "cpuinfo", "mounts"};
    static const char *labels[] = {".", "genrt kernel ", "FramesFree: ", "processor: 0\n",
        "initramfs / ramfs ro 0 0\ndevfs /dev devfs rw 0 0\nprocfs /proc proc rw 0 0\n"};
    struct stat root, mount, file, opened;
    if (stat("/", &root) || stat("/proc", &mount) || !S_ISDIR(mount.st_mode)
        || mount.st_dev == root.st_dev || (mount.st_mode & 0777) != 0555) return 16;
    DIR *dir = opendir("/proc");
    if (!dir) return 17;
    for (unsigned i = 0; i < sizeof(names) / sizeof(*names); ++i) {
        struct dirent *entry = readdir(dir);
        if (!entry || entry->d_type != DT_REG || strcmp(entry->d_name, names[i])) return 18;
        int fd = openat(dirfd(dir), names[i], O_RDONLY);
        if (fd < 0 || fstat(fd, &opened) || fstatat(dirfd(dir), names[i], &file, 0)
            || opened.st_ino != entry->d_ino || opened.st_ino != file.st_ino
            || file.st_dev != mount.st_dev || !S_ISREG(file.st_mode)
            || (file.st_mode & 0777) != 0444 || file.st_size || file.st_blocks) return 19;
        char text[1024];
        size_t used = 0;
        ssize_t n;
        while (used + 7 < sizeof(text) && (n = read(fd, text + used, 7)) > 0) used += (size_t)n;
        if (!used || used + 7 >= sizeof(text) || n != 0 || read(fd, text, 1) != 0
            || text[used - 1] != '\n' || close(fd)) return 20;
        text[used] = 0;
        if (!strstr(text, labels[i])) return 21;
        if (i == 1 && strcmp(text, "genrt kernel " EXPECT_DISPLAY "\n")) return 21;
        if (i == 0 && (used < 12 || text[used-11] != '.'
            || strspn(text + used-10, "0123456789") != 9)) return 22;
        if (i == 2) {
            unsigned long frame_size, total, available, heap_used, heap_free;
            if (sscanf(text, "FrameSize: %lu B\nFramesTotal: %lu\nFramesFree: %lu\n"
                       "KernelHeapUsed: %lu B\nKernelHeapFree: %lu B\n",
                       &frame_size, &total, &available, &heap_used, &heap_free) != 5
                || !frame_size || !available || available > total || !heap_used || !heap_free
                || heap_used + heap_free != 16 * 1024 * 1024) return 23;
        }
    }
    if (readdir(dir) || closedir(dir)) return 24;
    if (open("/proc/version", O_WRONLY) != -1 || errno != EROFS
        || open("/proc/new", O_CREAT | O_WRONLY, 0644) != -1 || errno != EROFS
        || mkdir("/proc/new", 0755) != -1 || errno != EROFS
        || unlink("/proc/uptime") != -1 || errno != EROFS
        || truncate("/proc/cpuinfo", 0) != -1 || errno != EROFS
        || rename("/proc/version", "/proc/moved") != -1 || errno != EROFS) return 25;
    return 0;
}

static int file_io(void) {
    int result = metadata();
    if (result) return result;
    result = procfs_files();
    if (result) return result;
    static const char expected[] = "fixture-content-41\n";
    char data[sizeof(expected)];
    int fd = open("/.__genrt_test__/fixtures/known-content", O_RDONLY);
    if (fd < 0) {
        return 1;
    }
    if (fsync(fd) != 0 || !(fsync(0) == -1 && errno == EINVAL) || !(fsync(999) == -1 && errno == EBADF)) {
        return 5;
    }
    ssize_t count = read(fd, data, sizeof(data));
    if (count != (ssize_t)(sizeof(expected) - 1)
        || memcmp(data, expected, sizeof(expected) - 1) != 0) {
        return 2;
    }
    if (read(fd, data, sizeof(data)) != 0 || close(fd) != 0) {
        return 3;
    }
    return open("/.__genrt_test__/fixtures/missing", O_RDONLY) < 0 ? 0 : 4;
}

static int is_console(int fd) {
    char name[sizeof("/dev/console")];
    char *result = ttyname(fd);
    return result && !strcmp(result, "/dev/console") && isatty(fd) == 1
        && !ttyname_r(fd, name, sizeof(name)) && !memcmp(name, "/dev/console", sizeof(name));
}

static int not_terminal(int fd, int error) {
    char name[sizeof("/dev/console")];
    return !isatty(fd) && errno == error && !ttyname(fd) && errno == error
        && ttyname_r(fd, name, sizeof(name)) == error;
}

static int fd_exec_probe(void) {
    char bytes[5];
    /* FD 1 is deliberately a readonly VFS description, inherited through exec.
     * Its offset is shared with the waiting parent, not copied at fork. */
    if (!is_console(0) || !not_terminal(1, ENOTTY) || !is_console(2)
        || fcntl(3, F_GETFD) != -1 || errno != EBADF || fcntl(4, F_GETFD)
        || fcntl(5, F_GETFD) != -1 || errno != EBADF) return 2;
    return read(1, bytes, sizeof(bytes)) == sizeof(bytes)
           && memcmp(bytes, "content", sizeof(bytes)) == 0
           && (write(1, bytes, 0) == -1 && errno == EBADF) ? 0 : 1;
}

static int open_test_uart(void) {
    return open("/dev/uart0", O_RDWR | O_NONBLOCK);
}

static int busy_uart(void) {
    return open_test_uart() == -1 && errno == EBUSY;
}

static int raw_descriptors(void) {
    char byte;
    struct stat console, raw, stdio;
    if (stat("/dev/console", &console) || !S_ISCHR(console.st_mode)
        || console.st_rdev != makedev(5, 1)) return 8;
    for (int i = 0; i < 3; ++i) {
        if (!is_console(i) || fstat(i, &stdio) || stdio.st_dev != console.st_dev || stdio.st_ino != console.st_ino
            || fcntl(i, F_GETFL) != (i ? O_WRONLY : O_RDONLY)) return 8;
    }
    int terminal = open("/dev/./console", O_RDWR | O_NONBLOCK);
    int input = open("/dev/console", O_RDONLY);
    int output = open("/dev/console", O_WRONLY | O_CREAT | O_TRUNC, 0600);
    char short_name[sizeof("/dev/console") - 1] = "untouched";
    if (!is_console(terminal) || !is_console(input) || !is_console(output)
        || ttyname_r(terminal, short_name, sizeof(short_name)) != ERANGE
        || memcmp(short_name, "untouched", sizeof("untouched"))
        || ttyname_r(terminal, short_name, 0) != ERANGE
        || genrt_syscall3(SYS_TTYNAME, terminal, 0, 64) != -GENRT_EFAULT
        || read(terminal, &byte, 1) != -1
        || errno != EAGAIN || close(input) || close(output)) return 8;
    struct pollfd text = {terminal, POLLIN | POLLOUT, 0};
    if (poll(&text, 1, 1000) != 1 || text.revents != POLLOUT) return 8;
    int fd = open_test_uart();
    int alias = dup(fd);
    if (fd < 0 || alias < 0 || dup2(alias, 12) != 12 || !busy_uart()
        || poll(&text, 1, 0) || write(terminal, "!", 1) != -1 || errno != EAGAIN
        || write(1, "!", 1) != -1 || errno != EBUSY
        || read(0, &byte, 1) != -1 || errno != EBUSY) return 1;
    if (fstat(alias, &raw) || !S_ISCHR(raw.st_mode) || raw.st_rdev != makedev(4, 0)
        || raw.st_ino == console.st_ino || lseek(fd, 0, SEEK_SET) != -1 || errno != ESPIPE)
        return 10;
    struct pollfd p = {alias, POLLOUT, 0};
    if (poll(&p, 1, 1000) != 1 || p.revents != POLLOUT) return 9;
    if (!is_console(terminal) || !is_console(1) || !not_terminal(fd, ENOTTY)
        || !not_terminal(alias, ENOTTY) || !not_terminal(12, ENOTTY)
        || !busy_uart() || poll(&text, 1, 0)
        || poll(&p, 1, 0) != 1 || p.revents != POLLOUT) return 11;
    p.events = POLLIN;
    if (poll(&p, 1, 10) || read(fd, &byte, 1) != -1 || errno != EAGAIN
        || read(alias, &byte, 1) != -1 || errno != EAGAIN) return 9;
    pid_t pid = fork();
    if (pid < 0) return 2;
    if (pid == 0) _exit(is_console(terminal) && not_terminal(alias, EBADF)
                        && (close(alias) == -1 && errno == EBADF) && (close(fd) == -1 && errno == EBADF)
                        && busy_uart() ? 0 : 1);
    int status;
    if (waitpid(pid, &status, 0) != pid || status || close(fd)
        || close(alias) || !busy_uart() || close(12)
        || !is_console(terminal) || poll(&text, 1, 0) != 1 || text.revents != POLLOUT || close(terminal)) return 3;
    fd = open("/dev/uart0", O_RDWR);
    if (fd < 0 || close(fd)) return 3;
    // Each child leaves the exclusive line open. The next open proves cleanup.
    const int expected[] = {0, 0x7f, GENRT_WAIT_ABORTED};
    for (size_t i = 0; i < sizeof(expected) / sizeof(expected[0]); ++i) {
        pid = fork();
        if (pid < 0) return 4;
        if (pid == 0) {
            if (open_test_uart() < 0) _exit(2);
            if (expected[i] == 0x7f) __builtin_trap();
            if (expected[i] == GENRT_WAIT_ABORTED) abort();
            _exit(0);
        }
        // Check the raw tag here; the SMP suite checks libc's signal encoding.
        if (genrt_syscall3(SYS_WAITPID, pid, (long)&status, 0) != pid
            || status != expected[i]) return 5;
    }
    fd = open_test_uart();
    if (fd < 0 || fcntl(fd, F_SETFD, FD_CLOEXEC) || fcntl(fd, F_SETFD, 0)) return 6;
    char *args[] = {"api-case", "raw-exec-probe", NULL};
    execve("/.__genrt_test__/bin/api-case", args, NULL);
    return 7;
}

static int descriptors(void) {
    const char *path = "/.__genrt_test__/fixtures/known-content";
    char bytes[8];
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    int alias = dup(fd);
    int console = dup(1);
    char message[600];
    memset(message, 'x', sizeof(message));
    message[sizeof(message) - 1] = '\n';
    if (fd != 3 || alias != 4 || console != 5
        || write(console, message, sizeof(message)) != sizeof(message)
        || dup2(fd, fd) != fd || !(dup2(-1, -1) == -1 && errno == EBADF)
        || !(dup2(999, alias) == -1 && errno == EBADF) || !(dup2(fd, 32) == -1 && errno == EBADF)
        || read(fd, bytes, 4) != 4 || memcmp(bytes, "fixt", 4) != 0
        || read(alias, bytes, 4) != 4 || memcmp(bytes, "ure-", 4) != 0
        || dup2(alias, 1) != 1 || !not_terminal(1, ENOTTY) || !is_console(console)) return 1;
    if (fcntl(fd, F_GETFD) != FD_CLOEXEC || fcntl(alias, F_GETFD)
        || fcntl(fd, F_SETFD, 2) != -1 || errno != EINVAL
        || fcntl(fd, F_GETFL) != O_RDONLY
        || fcntl(alias, F_SETFD, FD_CLOEXEC) || dup2(fd, alias) != alias
        || fcntl(alias, F_GETFD) || fcntl(fd, F_GETFD) != FD_CLOEXEC
        || genrt_syscall3(SYS_FCNTL, fd, GENRT_F_SETFD, 1L << 32) != -GENRT_EINVAL
        || genrt_syscall2(SYS_FCNTL, fd, GENRT_F_GETFD) != GENRT_FD_CLOEXEC) return 10;
    struct stat redirected, original;
    if (fstat(1, &redirected) || !S_ISREG(redirected.st_mode) || fstat(fd, &original)
        || redirected.st_dev != original.st_dev || redirected.st_ino != original.st_ino
        || fstatat(fd, ".", &original, 0) != -1 || errno != ENOTDIR) return 8;
    pid_t child = fork();
    if (child < 0) return 2;
    if (child == 0) {
        char *argv[] = {"api-case", "fd-exec-probe", NULL};
        if (fcntl(fd, F_GETFD) != FD_CLOEXEC || fcntl(console, F_GETFD)
            || fcntl(console, F_SETFD, FD_CLOEXEC)
            || fcntl(alias, F_SETFD, FD_CLOEXEC)
            || execve("/missing", argv, NULL) != -1 || errno != ENOENT
            || fcntl(alias, F_GETFD) != FD_CLOEXEC || fcntl(alias, F_SETFD, 0)
            || fcntl(1, F_SETFD, FD_CLOEXEC) || dup2(alias, 1) != 1
            || fcntl(1, F_GETFD)) _exit(125);
        execve("/.__genrt_test__/bin/api-case", argv, NULL);
        _exit(126);
    }
    int status = -1;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status)
        || WEXITSTATUS(status) != 0 || read(fd, bytes, 3) != 3
        || memcmp(bytes, "nt-", 3) != 0
        || fcntl(1, F_GETFD) || fcntl(console, F_GETFD)
        || dup2(console, 1) != 1 || !is_console(1) || close(console) != 0
        || close(alias) != 0 || close(fd) != 0) return 3;
    /* Closing/reusing stdio is table-driven, including zero-length calls. */
    if (fcntl(0, F_SETFD, FD_CLOEXEC) || close(0) != 0 || !(read(0, bytes, 0) == -1 && errno == EBADF)
        || !not_terminal(0, EBADF) || open("/", O_DIRECTORY) != 0 || !not_terminal(0, ENOTTY) || close(0)
        || open(path, O_RDONLY) != 0 || !not_terminal(0, ENOTTY) || fcntl(0, F_GETFD) || read(0, bytes, 4) != 4
        || memcmp(bytes, "fixt", 4) != 0 || fsync(0) != 0 || close(0) != 0
        || dup(1) != 0 || !is_console(0) || write(0, bytes, 0) != 0
        || !(read(0, bytes, 0) == -1 && errno == EBADF) || close(0) != 0) return 4;
    if (close(1) != 0 || dup(2) != 0 || dup(2) != 1
        || write(1, "", 0) != 0) return 5;
    /* Duplication cannot fail from EMFILE in dup2's chosen destination. */
    long limit = sysconf(_SC_OPEN_MAX);
    if (limit != OPEN_MAX) return 6;
    for (int i = 3; i < limit; i++) if (dup(0) != i) return 6;
    char *resolved = realpath("/bin/../bin/ls", NULL);
    if (!resolved || strcmp(resolved, "/bin/ls")) return 7;
    free(resolved);
    if (!(dup(0) == -1 && errno == EMFILE) || !is_console(0) || !(dup(-1) == -1 && errno == EBADF)
        || sysconf(_SC_OPEN_MAX) != limit || pathconf("/", _PC_NAME_MAX) != NAME_MAX
        || dup2(0, 1) != 1 || dup2(1, 1) != 1) return 7;
    for (int i = 3; i < limit; i++) if (close(i) != 0) return 8;
    return (getdents64(0, bytes, sizeof(bytes)) == -1 && errno == ENOTDIR)
           && (fsync(0) == -1 && errno == EINVAL) ? 0 : 9;
}

static int directory_streams(void) {
    const char *path = "/.__genrt_test__/batch";
    int fd = (int)genrt_syscall4(SYS_OPENAT, GENRT_AT_FDCWD, (long)".", 0, 0);
    if (fd < 0 || close(fd)
        || genrt_syscall3(SYS_MKDIRAT, -1, (long)"dir", 0755) != -GENRT_EBADF
        || genrt_syscall3(SYS_UNLINKAT, -1, (long)path, 1) != -GENRT_EINVAL
        || mkdirat(-1, "/readonly", 0755) != -1 || errno != EROFS
        || unlinkat(-1, "/bin/ls", 0) != -1 || errno != EROFS
        || openat(-100, ".", O_DIRECTORY) != -1 || errno != EBADF) return 20;
    fd = openat(AT_FDCWD, "bin/ls", O_RDONLY | O_NONBLOCK);
    struct pollfd entries[] = {{fd, POLLIN | POLLOUT, 0}, {-3, POLLIN, 7}, {32, 0, 0}};
    if (fd < 0 || fcntl(fd, F_GETFL) != (O_RDONLY | O_NONBLOCK)
        || poll(entries, 3, -1) != 2 || entries[0].revents != (POLLIN | POLLOUT)
        || entries[1].revents || entries[2].revents != POLLNVAL || close(fd)) return 20;
    fd = openat(AT_FDCWD, "bin/ls", O_RDONLY);
    if (fd < 0 || fdopendir(fd) || errno != ENOTDIR || fcntl(fd, F_GETFD)
        || openat(fd, ".", O_DIRECTORY) != -1 || errno != ENOTDIR
        || mkdirat(fd, "name", 0755) != -1 || errno != ENOTDIR
        || unlinkat(fd, "name", 0) != -1 || errno != ENOTDIR || close(fd)
        || fdopendir(fd) || errno != EBADF) return 21;
    DIR *dir = opendir(path);
    if (!dir || fcntl(dirfd(dir), F_GETFD) != FD_CLOEXEC || closedir(dir)) return 22;
    return directory_batch(-1, path);
}

static int directory_io(void) {
    int fd = open("/.__genrt_test__/fixtures/directory", O_RDONLY | O_DIRECTORY);
    if (fd < 0) {
        return 1;
    }
    unsigned found = 0;
    char buffer[256] __attribute__((aligned(8)));
    for (;;) {
        long count = getdents64(fd, buffer, sizeof(buffer));
        if (count < 0) {
            return 2;
        }
        if (count == 0) {
            break;
        }
        size_t offset = 0;
        while (offset < (size_t)count) {
            struct genrt_dirent64 *entry =
                (struct genrt_dirent64 *)(buffer + offset);
            if (entry->d_reclen < DIRENT64_HEADER_SIZE
                || offset + entry->d_reclen > (size_t)count) {
                return 3;
            }
            unsigned bit = (strcmp(entry->d_name, "a") == 0)
                               ? 1u
                               : ((strcmp(entry->d_name, "b") == 0) ? 2u : 0u);
            if (bit == 0 || (found & bit) != 0) {
                return 4;
            }
            found |= bit;
            offset += entry->d_reclen;
        }
    }
    close(fd);
    return found == 3u ? 0 : 5;
}

/* Raw byte buffers avoid imposing C alignment on syscall-only timespec and
 * cpu_set_t storage. Exercise both usercopy directions across mapped pages. */
static int syscall_boundaries(void) {
    /* Diagnostic numbers remain recognized when compiled out. Instrumented
     * regression runs instead validate the controlled no-session responses. */
    long profile_control = genrt_syscall2(SYS_PROFILE_CONTROL, 999, 0);
    long profile_read = genrt_syscall3(SYS_PROFILE_READ, 0, 0, 0);
    if (!((profile_control == -GENRT_ENOSYS && profile_read == -GENRT_ENOSYS)
          || (profile_control == -GENRT_EINVAL && profile_read == -GENRT_ENOENT))) return 10;
    static unsigned char pages[8192] __attribute__((aligned(4096)));
    static const unsigned char readonly[16] = {0};
    /* A read-only input is valid; hardware permission checks must not require
     * write permission. Unmapped addresses inside the user interval still fail. */
    if (genrt_syscall4(SYS_CLOCK_NANOSLEEP, CLOCK_MONOTONIC, TIMER_ABSTIME,
                      (long)readonly, 0) != 0
        || genrt_syscall4(SYS_CLOCK_NANOSLEEP, CLOCK_MONOTONIC, 0,
                         0x0000006000000000L, 0) != -GTRT_EFAULT) return 11;
    const size_t mask_size = sizeof(cpu_set_t);
    for (size_t alignment = 0; alignment < sizeof(unsigned long); alignment++) {
        memset(pages + 128 + alignment, 0, sizeof(struct timespec));
        if (genrt_syscall4(SYS_CLOCK_NANOSLEEP, CLOCK_MONOTONIC, TIMER_ABSTIME,
                          (long)(pages + 128 + alignment), 0) != 0) return 12;
        size_t start = 4096 - mask_size / 2 + alignment;
        memset(pages, 0xa5, sizeof(pages));
        if (genrt_syscall3(SYS_SCHED_GETAFFINITY, 0, mask_size,
                           (long)(pages + start)) != 0) {
            return 1;
        }
        for (size_t index = 0; index < sizeof(pages); index++) {
            unsigned char expected = 0xa5;
            if (index >= start && index < start + mask_size) {
                expected = index == start ? 1 : 0;
            }
            if (pages[index] != expected) {
                return 2;
            }
        }

        start = 4096 - sizeof(struct timespec) / 2 + alignment;
        memset(pages, 0xa5, sizeof(pages));
        memset(pages + start, 0, sizeof(struct timespec));
        if (genrt_syscall4(SYS_CLOCK_NANOSLEEP, CLOCK_MONOTONIC, 0,
                           (long)(pages + start), 0) != 0) {
            return 3;
        }
        for (size_t index = 0; index < sizeof(pages); index++) {
            unsigned char expected = index >= start
                                     && index < start + sizeof(struct timespec)
                                     ? 0 : 0xa5;
            if (pages[index] != expected) {
                return 4;
            }
        }
    }

    if (genrt_syscall2(SYS_CLOCK_GETTIME, CLOCK_MONOTONIC, (long)readonly)
        != -GTRT_EFAULT) {
        return 5;
    }

    /* The controlled AArch64 user map ends its stack here. A 16-byte copy
     * beginning eight bytes below the end must fail before changing anything. */
    volatile unsigned char *edge = (volatile unsigned char *)0x0000007ffffffff8UL;
    unsigned char saved[8];
    for (size_t index = 0; index < sizeof(saved); index++) {
        saved[index] = edge[index];
        edge[index] = 0xa5;
    }
    long output = genrt_syscall2(SYS_CLOCK_GETTIME, CLOCK_MONOTONIC, (long)edge);
    long input = genrt_syscall4(SYS_CLOCK_NANOSLEEP, CLOCK_MONOTONIC, 0,
                                (long)edge, 0);
    int unchanged = 1;
    for (size_t index = 0; index < sizeof(saved); index++) {
        if (edge[index] != 0xa5) unchanged = 0;
        edge[index] = saved[index];
    }
    if (output != -GTRT_EFAULT || input != -GTRT_EFAULT || !unchanged) {
        return 6;
    }

    /* Unknown dispatch must keep the original frame for fault attribution,
     * terminate only this child, and leave the parent's syscall path working. */
    /* Number 19 belonged to the withdrawn, unpublished counter-sleep trial.
     * Zero would return success if its handler accidentally remained. */
    /* No shims for path-only operations or the retired raw UART open (28). */
    const long unknown_calls[] = {3, 19, 24, 25, 26, 28, 0x7fffffff};
    for (size_t i = 0; i < sizeof(unknown_calls) / sizeof(*unknown_calls); i++) {
        pid_t child = fork();
        if (child < 0) return 7;
        if (child == 0) {
            genrt_syscall1(unknown_calls[i], 0);
            exit(42);
        }
        int status = 0;
        if (waitpid(child, &status, 0) != child || status != 0x7f) return 8;
    }
    struct timespec now;
    return clock_gettime(CLOCK_MONOTONIC, &now) == 0 ? 0 : 9;
}

static int cwd_paths(void) {
    char cwd[64];
    if (chdir("/.__genrt_test__/fixtures/directory") != 0
        || getcwd(cwd, sizeof(cwd)) == NULL
        || (strcmp(cwd, "/.__genrt_test__/fixtures/directory") != 0)) {
        return 1;
    }
    int fd = open("a", O_RDONLY);
    if (fd < 0 || close(fd) != 0) {
        return 2;
    }
    if (open("/missing/../.__genrt_test__/fixtures/known-content", O_RDONLY) >= 0) {
        return 3;
    }
    if (chdir("/.__genrt_test__/fixtures/known-content/..") == 0) {
        return 4;
    }
    return 0;
}

static int process_control(void) {
    pid_t child = fork();
    if (child < 0) {
        return 1;
    }
    if (child == 0) {
        char *argv[] = {"echo", "api-child", NULL};
        execve("/bin/echo", argv, NULL);
        exit(127);
    }
    if (!gtrt_affinity_is_only(child, 0)) {
        return 2;
    }
    long malformed_pid = (1L << 34) | (unsigned int)child;
    cpu_set_t mask;
    CPU_ZERO(&mask);
    if (genrt_syscall3(SYS_SCHED_GETAFFINITY,
                       malformed_pid,
                       sizeof(mask),
                       (long)&mask)
        != -GTRT_ESRCH) {
        return 3;
    }
    int status = 0;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status)
        || WEXITSTATUS(status) != 0) {
        return 4;
    }

    CPU_ZERO(&mask);
    return sched_getaffinity(child, sizeof(mask), &mask) == -GTRT_ESRCH ? 0 : 5;
}

static int fork_affinity_validation(void) {
    if (sched_setforkaffinity(1) >= 0) {
        return 1;
    }
    if (sched_setforkaffinity(-2) >= 0) {
        return 2;
    }
    return sched_setforkaffinity(-1) == 0 ? 0 : 3;
}

static int process_affinity_validation(void) {
    struct {
        cpu_set_t mask;
        unsigned long canary;
    } extended;
    cpu_set_t mask;
    CPU_ZERO(&mask);
    CPU_SET(3, &mask);
    if (!CPU_ISSET(3, &mask)) {
        return 1;
    }
    CPU_CLR(3, &mask);
    if (CPU_ISSET(3, &mask) || !gtrt_affinity_is_only(0, 0)) {
        return 2;
    }
    extended.canary = 0x5a5aa5a5UL;
    if (sched_getaffinity(0, sizeof(extended), &extended.mask) != 0
        || extended.canary != 0x5a5aa5a5UL) {
        return 3;
    }
    if (sched_getaffinity(0, sizeof(mask) - 1, &mask) != -GTRT_EINVAL) {
        return 4;
    }
    if (sched_getaffinity(0, sizeof(mask), (cpu_set_t *)1) != -GTRT_EFAULT) {
        return 5;
    }
    if (sched_getaffinity(0x7fffffff, sizeof(mask), &mask) != -GTRT_ESRCH) {
        return 6;
    }
    return 0;
}

static int reboot_validation(void) {
    if (genrt_syscall4(SYS_REBOOT,
                       0,
                       LINUX_REBOOT_MAGIC2,
                       LINUX_REBOOT_CMD_RESTART,
                       0)
        != -GTRT_EINVAL) {
        return 1;
    }
    if (genrt_syscall4(SYS_REBOOT,
                       LINUX_REBOOT_MAGIC1,
                       0,
                       LINUX_REBOOT_CMD_RESTART,
                       0)
        != -GTRT_EINVAL) {
        return 2;
    }
    return genrt_syscall4(SYS_REBOOT,
                          LINUX_REBOOT_MAGIC1,
                          LINUX_REBOOT_MAGIC2,
                          0,
                          0)
                   == -GTRT_EINVAL
               ? 0
               : 3;
}

static int timespec_before(const struct timespec *lhs,
                           const struct timespec *rhs) {
    return lhs->tv_sec < rhs->tv_sec
           || (lhs->tv_sec == rhs->tv_sec && lhs->tv_nsec < rhs->tv_nsec);
}

static struct timespec timespec_add_ns(struct timespec value, long ns) {
    value.tv_nsec += ns;
    if (value.tv_nsec >= 1000000000L) {
        value.tv_sec++;
        value.tv_nsec -= 1000000000L;
    }
    return value;
}

static volatile unsigned long isolated_time_value;

static int time_api(void) {
    struct timespec resolution;
    struct timespec start;
    struct timespec end;
    if (clock_getres(CLOCK_MONOTONIC, &resolution) != 0
        || resolution.tv_sec < 0 || resolution.tv_nsec < 0
        || resolution.tv_nsec >= 1000000000L
        || (resolution.tv_sec == 0 && resolution.tv_nsec == 0)) {
        return 1;
    }
    if (clock_getres(CLOCK_MONOTONIC, NULL) != 0
        || !(clock_getres(77, &resolution) == -1 && errno == EINVAL)
        || genrt_syscall2(SYS_CLOCK_GETRES, CLOCK_MONOTONIC, 1)
               != -GTRT_EFAULT) {
        return 2;
    }
    if (clock_gettime(CLOCK_MONOTONIC, &start) != 0
        || clock_gettime(CLOCK_MONOTONIC, &end) != 0
        || timespec_before(&end, &start) || start.tv_nsec < 0
        || start.tv_nsec >= 1000000000L
        || !(clock_gettime(77, &end) == -1 && errno == EINVAL)
        || genrt_syscall2(SYS_CLOCK_GETTIME, CLOCK_MONOTONIC, 1)
               != -GTRT_EFAULT) {
        return 3;
    }
    /* Bracket the raw ABI sample with EL0 reads. Both paths round down in
     * exactly the same physical-counter domain, on primary and secondary CPUs. */
    for (int iteration = 0; iteration < 100; iteration++) {
        struct timespec raw;
        if (clock_gettime(CLOCK_MONOTONIC, &start) != 0
            || genrt_syscall2(SYS_CLOCK_GETTIME, CLOCK_MONOTONIC, (long)&raw) != 0
            || clock_gettime(CLOCK_MONOTONIC, &end) != 0
            || timespec_before(&raw, &start) || timespec_before(&end, &raw)
            || raw.tv_nsec < 0 || raw.tv_nsec >= 1000000000L) return 14;
    }
    struct timespec raw_resolution;
    if (genrt_syscall2(SYS_CLOCK_GETRES, CLOCK_MONOTONIC,
                       (long)&raw_resolution) != 0
        || raw_resolution.tv_sec != resolution.tv_sec
        || raw_resolution.tv_nsec != resolution.tv_nsec
        || !(clock_gettime(CLOCK_MONOTONIC, NULL) == -1 && errno == EFAULT)) return 15;
    /* Ordinary C output faults stay confined to the child; the raw ABI above
     * continues returning EFAULT rather than faulting for a bad buffer. */
    pid_t fault_child = fork();
    if (fault_child < 0) return 16;
    if (fault_child == 0) {
        clock_gettime(CLOCK_MONOTONIC, (struct timespec *)1);
        exit(99);
    }
    int fault_status = 0;
    if (waitpid(fault_child, &fault_status, 0) != fault_child
        || fault_status != 0x7f || WIFSTOPPED(fault_status) || WIFEXITED(fault_status)) return 17;

    const struct timespec relative = {.tv_sec = 0, .tv_nsec = 2000000L};
    if (clock_gettime(CLOCK_MONOTONIC, &start) != 0
        || clock_nanosleep(CLOCK_MONOTONIC, 0, &relative, NULL) != 0
        || clock_gettime(CLOCK_MONOTONIC, &end) != 0) {
        return 4;
    }
    struct timespec minimum = timespec_add_ns(start, relative.tv_nsec);
    if (timespec_before(&end, &minimum)) {
        return 5;
    }

    const struct timespec short_sleep = {.tv_sec = 0, .tv_nsec = 1000000L};
    const struct timespec zero = {.tv_sec = 0, .tv_nsec = 0};
    const struct timespec bad_nsec = {.tv_sec = 0, .tv_nsec = 1000000000L};
    const struct timespec negative = {.tv_sec = -1, .tv_nsec = 0};
    const struct timespec overflow = {
        .tv_sec = 0x7fffffffffffffffL,
        .tv_nsec = 0,
    };
    if (nanosleep(&short_sleep, NULL) != 0 || usleep(1500) != 0
        || sleep(0) != 0
        || clock_nanosleep(CLOCK_MONOTONIC, 0, &zero,
                           (struct timespec *)1)
               != 0
        || clock_nanosleep(CLOCK_MONOTONIC, 2, &zero, NULL) != EINVAL
        || clock_nanosleep(CLOCK_MONOTONIC, 0, &bad_nsec, NULL) != EINVAL
        || clock_nanosleep(CLOCK_MONOTONIC, 0, &negative, NULL) != EINVAL
        || clock_nanosleep(CLOCK_MONOTONIC, 0, &overflow, NULL) != EOVERFLOW
        || clock_nanosleep(CLOCK_MONOTONIC, 0,
                           (const struct timespec *)1, NULL) != EFAULT) {
        return 6;
    }

    if (clock_gettime(CLOCK_MONOTONIC, &start) != 0) {
        return 7;
    }
    struct timespec past = start;
    if (past.tv_nsec > 0) {
        past.tv_nsec--;
    } else if (past.tv_sec > 0) {
        past.tv_sec--;
        past.tv_nsec = 999999999L;
    }
    if (clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &past, NULL) != 0) {
        return 8;
    }

    struct timespec next = start;
    for (int iteration = 0; iteration < 3; iteration++) {
        next = timespec_add_ns(next, 2000000L);
        if (clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &next, NULL) != 0
            || clock_gettime(CLOCK_MONOTONIC, &end) != 0
            || timespec_before(&end, &next)) {
            return 9;
        }
    }

    pid_t child = fork();
    if (child < 0) {
        return 10;
    }
    if (child == 0) {
        isolated_time_value = 0x51;
        const struct timespec child_sleep = {
            .tv_sec = 0,
            .tv_nsec = 20000000L,
        };
        for (int iteration = 0; iteration < 4; iteration++) {
            if (nanosleep(&child_sleep, NULL) != 0
                || isolated_time_value != 0x51) exit(1);
        }
        exit(0);
    }
    struct timespec progress_deadline = timespec_add_ns(end, 5000000L);
    do {
        if (clock_gettime(CLOCK_MONOTONIC, &start) != 0) {
            return 11;
        }
    } while (timespec_before(&start, &progress_deadline));
    int status = 0;
    if (isolated_time_value != 0
        || waitpid(child, &status, 0) != child || !WIFEXITED(status)
        || WEXITSTATUS(status) != 0) {
        return 12;
    }

    if (sleep(1) != 0) {
        return 13;
    }
    return 0;
}

static int taskset_probe(int argc, char **argv) {
    if (argc != 4
        || (strcmp(argv[0], "/.__genrt_test__/bin/api-case") != 0)
        || (strcmp(argv[2], "alpha") != 0)
        || (strcmp(argv[3], "beta") != 0)) {
        return 1;
    }
    return gtrt_affinity_is_only(0, 0) ? 0 : 2;
}

static int taskset_large_probe(int argc, char **argv) {
    if (argc != 3
        || (strcmp(argv[0], "/.__genrt_test__/bin/api-case") != 0)) {
        return 1;
    }
    for (size_t index = 0; index < TASKSET_LARGE_ARG_BYTES; index++) {
        if (argv[2][index] != 'x') {
            return 2;
        }
    }
    if (argv[2][TASKSET_LARGE_ARG_BYTES] != '\0') {
        return 3;
    }
    return gtrt_affinity_is_only(0, 0) ? 0 : 4;
}

int main(int argc, char **argv) {
    if (argc >= 2 && (strcmp(argv[1], "taskset-probe") == 0)) {
        return taskset_probe(argc, argv);
    }
    if (argc >= 2 && (strcmp(argv[1], "taskset-large-probe") == 0)) {
        return taskset_large_probe(argc, argv);
    }
    if (argc != 2) {
        return 64;
    }
    if (strcmp(argv[1], "system-identity") == 0) return system_identity();
    if (strcmp(argv[1], "abort") == 0) abort();
    if (strcmp(argv[1], "accounts") == 0) {
        int line = accounts();
        if (line) dprintf(2, "accounts failed at line %d\n", line);
        return line != 0;
    }
    if (strcmp(argv[1], "accounts-after-exec") == 0) return !root_identity();
    if (strcmp(argv[1], "configuration") == 0) return configuration();
    if (strcmp(argv[1], "support-library") == 0) {
        int line = support_library();
        if (line != 0) dprintf(STDERR_FILENO, "support library failed at line %d\n", line);
        return line != 0;
    }
    if ((strcmp(argv[1], "file-io") == 0)) {
        return file_io();
    }
    if (strcmp(argv[1], "descriptors") == 0) return descriptors();
    if (strcmp(argv[1], "fd-exec-probe") == 0) return fd_exec_probe();
    if (strcmp(argv[1], "raw-descriptors") == 0) return raw_descriptors();
    if (strcmp(argv[1], "raw-exec-probe") == 0) {
        return (close(3) == -1 && errno == EBADF) && open_test_uart() == 3 ? 0 : 1;
    }
    if (!strcmp(argv[1], "directory-streams")) return directory_streams();
    if ((strcmp(argv[1], "directory-io") == 0)) {
        return directory_io();
    }
    if (strcmp(argv[1], "syscall-boundaries") == 0) {
        return syscall_boundaries();
    }
    if ((strcmp(argv[1], "cwd-paths") == 0)) {
        return cwd_paths();
    }
    if ((strcmp(argv[1], "process-control") == 0)) {
        return process_control();
    }
    if ((strcmp(argv[1], "fork-affinity-validation") == 0)) {
        return fork_affinity_validation();
    }
    if ((strcmp(argv[1], "process-affinity-validation") == 0)) {
        return process_affinity_validation();
    }
    if ((strcmp(argv[1], "reboot-validation") == 0)) {
        return reboot_validation();
    }
    if ((strcmp(argv[1], "time-api") == 0)) {
        return time_api();
    }
    return 65;
}
