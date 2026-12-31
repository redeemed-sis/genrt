#pragma once

#include "product_contracts.h"

#define SMOKE_DATA "/mnt/disk/DATA"
#define SMOKE_DIR SMOKE_DATA "/smoke"
#define EXTRA "/mnt/disk/EXTRA"
#define ARGS(...) (char *[]){__VA_ARGS__, NULL}

static char *const default_env[] = {"PATH=/bin", "HOME=/", "USER=root", "LOGNAME=root", NULL};

struct command_child {
    pid_t pid;
    int fd[3];
};

enum capture_mode { CONSOLE, STDERR_ONLY, BOTH_STREAMS };
static char captured_out[16384], captured_err[1024];

static void command_error(const char *subject, const char *step, const char *error) {
    char reason[96];
    snprintf(reason, sizeof(reason), "%s:%s", step, error);
    gtrt_fail(PRODUCER, subject, reason);
}

/* Unlink before exec: even find and ls see only the fixture. The parent
 * retains the same open description, and rewinds it only after waitpid. */
static struct command_child launch(const char *subject, const char *step,
                                   const struct gtrt_program_contract *cmd,
                                   char *const env[], enum capture_mode mode) {
    struct command_child child = {.fd = {-1, -1, -1}};
    for (int i = 0; i < 3; ++i) {
        if ((!i && !cmd->input) || (i == 1 && mode != BOTH_STREAMS)
            || (i == 2 && mode == CONSOLE)) continue;
        char path[] = "/mnt/disk/cmd-XXXXXX";
        int fd = mkstemp(path);
        if (fd < 3 || unlink(path) || fcntl(fd, F_SETFD, FD_CLOEXEC))
            command_error(subject, step, "CAPTURE");
        child.fd[i] = fd;
        if (!i) {
            size_t len = strlen(cmd->input);
            if ((len && write(fd, cmd->input, len) != (ssize_t)len) || lseek(fd, 0, SEEK_SET))
                command_error(subject, step, "STDIN");
        }
    }
    child.pid = fork();
    if (child.pid < 0) command_error(subject, step, "FORK");
    if (!child.pid) {
        for (int i = 0; i < 3; ++i)
            if (child.fd[i] >= 0 && dup2(child.fd[i], i) != i) _exit(250);
        execve(cmd->path, cmd->argv, env);
        _exit(251);
    }
    return child;
}

static void collect(const char *subject, const char *step, struct command_child child,
                    int expected) {
    int status;
    if (waitpid(child.pid, &status, 0) != child.pid) command_error(subject, step, "WAIT");
    for (int i = 0; i < 3; ++i) {
        int fd = child.fd[i];
        if (fd < 0) continue;
        if (i) {
            char *buf = i == 1 ? captured_out : captured_err;
            size_t cap = i == 1 ? sizeof(captured_out) : sizeof(captured_err);
            ssize_t n = lseek(fd, 0, SEEK_SET) ? -1 : read(fd, buf, cap);
            if (n < 0 || (size_t)n == cap || read(fd, buf + n, 1) || memchr(buf, 0, n))
                command_error(subject, step, "CAPTURE_READ");
            buf[n] = 0;
        }
        if (close(fd)) command_error(subject, step, "CLOSE");
    }
    if (!WIFEXITED(status)) command_error(subject, step, "ABNORMAL");
    if (WEXITSTATUS(status) != expected) {
        char error[88];
        size_t used = snprintf(error, sizeof(error), "EXIT_%d_EXPECT_%d",
                               WEXITSTATUS(status), expected);
        /* GTRT fields admit graphic ASCII except the field delimiter. */
        if (WEXITSTATUS(status) && child.fd[2] >= 0 && *captured_err) {
            error[used++] = ':';
            for (size_t i = 0; captured_err[i] && used + 1 < sizeof(error); ++i) {
                unsigned char c = captured_err[i];
                error[used++] = c > ' ' && c <= '~' && c != '|' ? c : '_';
            }
            error[used] = 0;
        }
        command_error(subject, step, error);
    }
}

static void invoke(const struct gtrt_program_contract *cmd, const char *step,
                   char *const env[], enum capture_mode mode) {
    const char *subject = cmd->case_name;
    struct command_child child = launch(subject, step, cmd, env, mode);
    collect(subject, step, child, cmd->expected_exit);
    if (cmd->output && strcmp(captured_out, cmd->output)) command_error(subject, step, "STDOUT");
}

/* Grouped checks can inspect the capture instead of matching a literal. */
static char *tool(const char *subject, const char *step, char *const args[],
                  int expected, const char *input, const char *output) {
    char path[64];
    snprintf(path, sizeof(path), "/bin/%s", args[0]);
    const struct gtrt_program_contract cmd = {subject, path, args, expected, input, output};
    invoke(&cmd, step, default_env, BOTH_STREAMS);
    if (!expected && *captured_err) command_error(subject, step, "STDERR");
    return captured_out;
}

static void run_program(const char *subject, const char *program, char **args, int expected,
                        const char *output, const char *diagnostic) {
    const struct gtrt_program_contract cmd = {subject, program, args, expected, NULL, output};
    invoke(&cmd, args[0], default_env, output ? BOTH_STREAMS : CONSOLE);
    if (diagnostic && strcmp(captured_err, diagnostic)) command_error(subject, args[0], "STDERR");
}

static int smoke_commands(void) {
    int made_data = 0;
    for (size_t i = 0; i < GTRT_PROGRAM_CONTRACT_COUNT; ++i) {
        const struct gtrt_program_contract *cmd = &GTRT_PROGRAM_CONTRACTS[i];
        gtrt_case_start(PRODUCER, cmd->case_name);
        if (!i) {
            made_data = !mkdir(SMOKE_DATA, 0755);
            check((made_data || errno == EEXIST) && !mkdir(SMOKE_DIR, 0755)
                  && !chdir(SMOKE_DIR), cmd->case_name);
            int fd = open("sample", O_WRONLY | O_CREAT | O_EXCL, 0644);
            check(fd >= 3 && write(fd, "hello\n", 6) == 6 && !close(fd), cmd->case_name);
        }
        invoke(cmd, cmd->path, default_env, cmd->output ? BOTH_STREAMS : STDERR_ONLY);
        gtrt_pass(PRODUCER, cmd->case_name);
    }
    return made_data;
}

static void contents(const char *subject, const char *path, const char *expected) {
    char bytes[256];
    int fd = open(path, O_RDONLY);
    size_t len = strlen(expected);
    if (fd < 3 || len >= sizeof(bytes) || read(fd, bytes, sizeof(bytes)) != (ssize_t)len
        || memcmp(bytes, expected, len) || close(fd)) command_error(subject, path, "CONTENTS");
}

static void absent(const char *subject, const char *path) {
    if (!access(path, F_OK) || errno != ENOENT) command_error(subject, path, "NOT_ABSENT");
}

static void remount_extra(const char *subject, unsigned flags) {
    check(!umount(EXTRA) && !mount("/dev/disk0p2", EXTRA, "vfat", flags, NULL), subject);
}

static void cross_volume(const char *subject) {
    tool(subject, "LS_RO", ARGS("ls", EXTRA "/seed.txt"), 0, NULL, EXTRA "/seed.txt\n");
    tool(subject, "FIND_RO", ARGS("find", EXTRA, "-name", "seed.txt", "-type", "f"),
         0, NULL, EXTRA "/seed.txt\n");
    tool(subject, "COPY_FROM_RO", ARGS("cp", EXTRA "/seed.txt", "from-ro"), 0, NULL, "");
    contents(subject, "from-ro", "second FAT seed\n");
    tool(subject, "CP_RO", ARGS("cp", "sample", EXTRA "/rejected"), 1, NULL, "");
    tool(subject, "MV_RO", ARGS("mv", "renamed", EXTRA "/rejected"), 1, NULL, "");
    tool(subject, "MKDIR_RO", ARGS("mkdir", EXTRA "/rejected"), 1, NULL, "");
    absent(subject, EXTRA "/rejected");
    contents(subject, "renamed", "hello\n");

    remount_extra(subject, 0);
    check(!mkdir(EXTRA "/empty", 0755), subject);
    /* A read-only destination file forces a failed copy on a writable
     * second filesystem. Neither source nor existing bytes may be lost. */
    tool(subject, "BLOCKER", ARGS("cp", "from-ro", EXTRA "/blocked"), 0, NULL, "");
    check(!chmod(EXTRA "/blocked", 0444), subject);
    tool(subject, "MV_BLOCKED", ARGS("mv", "renamed", EXTRA "/blocked"), 1, NULL, "");
    contents(subject, EXTRA "/blocked", "second FAT seed\n");
    contents(subject, "renamed", "hello\n");
    check(!chmod(EXTRA "/blocked", 0644) && !unlink(EXTRA "/blocked"), subject);
    tool(subject, "MV_EXDEV", ARGS("mv", "renamed", EXTRA "/moved"), 0, NULL, "");
    absent(subject, "renamed");
    contents(subject, EXTRA "/moved", "hello\n");

    remount_extra(subject, MS_RDONLY);
    tool(subject, "RM_RO", ARGS("rm", EXTRA "/moved"), 1, NULL, "");
    tool(subject, "RMDIR_RO", ARGS("rmdir", EXTRA "/empty"), 1, NULL, "");
    tool(subject, "RENAME_RO", ARGS("mv", EXTRA "/moved", EXTRA "/other"), 1, NULL, "");
    contents(subject, EXTRA "/moved", "hello\n");
    absent(subject, EXTRA "/other");
    remount_extra(subject, 0);
    check(!unlink(EXTRA "/moved") && !rmdir(EXTRA "/empty") && !unlink("from-ro"), subject);
    remount_extra(subject, MS_RDONLY);
}

static void sbase_files(void) {
    const char *subject = "sbase-files";
    gtrt_case_start(PRODUCER, subject);
    contents(subject, "sample", "hello\n");
    /* dd reports transfer counts to stderr even on success. */
    run_program(subject, "/bin/dd", ARGS("dd", "if=sample", "of=ddout", "bs=1", "count=4", "skip=1"),
                0, "", NULL);
    contents(subject, "ddout", "ello");
    run_program(subject, "/bin/dd", ARGS("dd", "if=sample", "of=ddout", "bs=1", "count=1", "seek=1"),
                0, "", NULL);
    contents(subject, "ddout", "eh");
    check(!unlink("ddout"), subject);
    tool(subject, "MKDIR", ARGS("mkdir", "tree"), 0, NULL, "");
    tool(subject, "CP", ARGS("cp", "sample", "tree/item"), 0, NULL, "");
    contents(subject, "tree/item", "hello\n");
    const struct timespec stamp[] = {{1700000000, 0}, {1700000000, 0}};
    check(!utimensat(AT_FDCWD, "tree/item", stamp, 0)
          && !utimensat(AT_FDCWD, "tree", stamp, 0), subject);
    tool(subject, "CP_P", ARGS("cp", "-p", "tree/item", "saved"), 0, NULL, "");
    tool(subject, "CP_A", ARGS("cp", "-a", "tree", "archive"), 0, NULL, "");
    struct stat st;
    contents(subject, "saved", "hello\n");
    contents(subject, "archive/item", "hello\n");
    check(!stat("saved", &st) && st.st_mtime == stamp[1].tv_sec
          && !stat("archive/item", &st) && st.st_mtime == stamp[1].tv_sec, subject);
    tool(subject, "MV", ARGS("mv", "saved", "renamed"), 0, NULL, "");
    absent(subject, "saved");
    contents(subject, "renamed", "hello\n");
    tool(subject, "FIND_NAME", ARGS("find", "tree", "-name", "item", "-type", "f",
                                   "-user", "root", "-group", "root"), 0, NULL, "tree/item\n");
    tool(subject, "FIND_DIR", ARGS("find", "tree", "-type", "d"), 0, NULL, "tree\n");
    tool(subject, "FIND_EXEC", ARGS("find", "tree", "-type", "f", "-exec", "/bin/cat",
                                   "{}", ";"), 0, NULL, "hello\n");
    tool(subject, "FIND_PLUS", ARGS("find", "tree", "-type", "f", "-exec", "echo",
                                   "{}", "+"), 0, NULL, "tree/item\n");
    tool(subject, "LS_FILE", ARGS("ls", "tree/item"), 0, NULL, "tree/item\n");
    tool(subject, "CP_MISSING", ARGS("cp", "missing", "reject"), 1, NULL, "");
    tool(subject, "MV_MISSING", ARGS("mv", "missing", "reject"), 1, NULL, "");
    tool(subject, "RM_MISSING", ARGS("rm", "missing"), 1, NULL, "");
    tool(subject, "FIND_MISSING", ARGS("find", "missing"), 1, NULL, "");
    absent(subject, "reject");
    /* The initramfs epoch predates FAT, and FAT has no device nodes. */
    tool(subject, "CP_EPOCH", ARGS("cp", "-p", "/etc/fstab", "epoch"), 1, NULL, "");
    if (unlink("epoch")) check(errno == ENOENT, subject);
    tool(subject, "CP_NODE", ARGS("cp", "-a", "/dev/console", "node"), 1, NULL, "");
    absent(subject, "node");
    cross_volume(subject);
    tool(subject, "RM", ARGS("rm", "tree/item", "archive/item"), 0, NULL, "");
    tool(subject, "RMDIR", ARGS("rmdir", "tree", "archive"), 0, NULL, "");
    absent(subject, "tree");
    absent(subject, "archive");

    tool(subject, "SHELL", ARGS("shell"), 0,
         "echo writable > shell-file\ncat shell-file > shell-copy\n"
         "ls -l shell-file > shell-list\nrm shell-file\nexit\n", NULL);
    contents(subject, "shell-copy", "writable\n");
    absent(subject, "shell-file");
    char *row = tool(subject, "SHELL_LIST", ARGS("cat", "shell-list"), 0, NULL, NULL);
    check(!strncmp(row, "-rw-r--r--", 10) && strstr(row, " shell-file\n")
          && !unlink("shell-copy") && !unlink("shell-list"), subject);
    gtrt_pass(PRODUCER, subject);
}

static void concurrent_commands(const char *subject) {
    struct command_child children[2];
    char *vars[] = {"TOKEN=one", "TOKEN=two"};
    /* Four process slots: supervisor, two env commands and one xargs child. */
    const char *answers[] = {"one\none\n", "two\n"};
    for (int i = 0; i < 2; ++i) {
        check(!sched_setforkaffinity(i + 1), subject);
        const struct gtrt_program_contract cmd = {
            subject, "/bin/env",
            i ? ARGS("env", vars[i], "printenv", "TOKEN")
              : ARGS("env", vars[i], "xargs", "-n", "1", "printenv"),
            0, i ? NULL : "TOKEN TOKEN\n", NULL
        };
        children[i] = launch(subject, "ENV_XARGS", &cmd, default_env, BOTH_STREAMS);
    }
    for (int i = 0; i < 2; ++i) {
        collect(subject, "ENV_XARGS", children[i], 0);
        if (*captured_err || strcmp(captured_out, answers[i]))
            command_error(subject, "ENV_XARGS", "INHERITANCE");
    }
}

/* Each echo contributes one line. Directory order is unspecified; xargs
 * must preserve input order. Count every terminator and aligned table. */
static void check_batches(const char *subject, const char *step, size_t env_bytes, int ordered) {
    unsigned char seen[256] = {0};
    unsigned count = 0, batches = 0, args = 0;
    for (const char *p = captured_out; *p; p += 7) {
        if (strncmp(p, "./F", 3) || strspn(p + 3, "0123456789") != 3
            || (p[6] != ' ' && p[6] != '\n')) command_error(subject, step, "TOKEN");
        unsigned id = (unsigned)strtoul(p + 3, NULL, 10);
        if (id >= 256 || seen[id]++ || (ordered && id != count))
            command_error(subject, step, "DUPLICATE_OR_REORDERED");
        count++;
        args++;
        if (p[6] == '\n') {
            /* argc, echo, args, two environment entries and two NULLs. */
            size_t table = ((args + 6) * sizeof(char *) + 15) & ~(size_t)15;
            if (table + env_bytes + sizeof("echo") + args * 7 > GENRT_ARG_MAX)
                command_error(subject, step, "OVERSIZE");
            batches++;
            args = 0;
        }
    }
    if (args || count != 256 || batches < 2) command_error(subject, step, "INCOMPLETE");
}

static void argument_limits(const char *subject) {
    check(sysconf(_SC_ARG_MAX) == GENRT_ARG_MAX, subject);
    const size_t bytes = GENRT_ARG_MAX - 1024;
    char *pad = malloc(bytes);
    check(pad != NULL, subject);
    memset(pad, 'x', bytes);
    memcpy(pad, "PAD=", 4);
    pad[bytes - 1] = 0;
    char *env[] = {"PATH=/bin", pad, NULL};
    char input[256 * 7 + 1];
    for (unsigned i = 0; i < 256; ++i)
        snprintf(input + i * 7, 8, "./F%03u\n", i);
    const struct gtrt_program_contract xargs = {
        subject, "/bin/xargs", ARGS("xargs", "echo"), 0, input, NULL
    };
    invoke(&xargs, "XARGS_LIMIT", env, BOTH_STREAMS);
    check_batches(subject, "XARGS_LIMIT", bytes + sizeof("PATH=/bin"), 1);
    /* Reuse the scale fixture, avoiding hundreds of FAT mutations. */
    check(!chdir("/mnt/disk/SCALE/D00"), subject);
    const struct gtrt_program_contract find = {
        subject, "/bin/find", ARGS("find", ".", "-type", "f", "-exec", "echo", "{}", "+"),
        0, NULL, NULL
    };
    invoke(&find, "FIND_LIMIT", env, BOTH_STREAMS);
    check_batches(subject, "FIND_LIMIT", bytes + sizeof("PATH=/bin"), 0);
    check(!chdir(SMOKE_DIR), subject);

    /* Leave room for the original invocation but not one long operand.
     * The same token arrives via stdin in one case and readdir in the other. */
    char filler[1024 - 192], path[220] = "over/";
    memset(filler, 'x', sizeof(filler));
    memcpy(filler, "MORE=", 5);
    filler[sizeof(filler) - 1] = 0;
    char *full_env[] = {"PATH=/bin", pad, filler, NULL};
    memset(path + 5, 'x', sizeof(path) - 6);
    check(!mkdir("over", 0755), subject);
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0644);
    check(fd >= 3 && !close(fd), subject);
    const struct gtrt_program_contract too_long[] = {
        {subject, "/bin/xargs", ARGS("xargs", "echo"), 1, path, ""},
        {subject, "/bin/find", ARGS("find", "over", "-type", "f", "-exec", "echo", "{}", "+"),
         1, NULL, ""}
    };
    for (unsigned i = 0; i < 2; ++i) {
        const char *step = i ? "FIND_E2BIG" : "XARGS_E2BIG";
        invoke(&too_long[i], step, full_env, BOTH_STREAMS);
        if (!*captured_err) command_error(subject, step, "NO_ERROR");
    }
    check(!unlink(path) && !rmdir("over"), subject);
    free(pad);
}

static void stream_commands(const char *subject) {
    tool(subject, "CAT_EMPTY", ARGS("cat"), 0, "", "");
    tool(subject, "WC_EMPTY", ARGS("wc", "-c"), 0, "", "0\n");
    tool(subject, "GREP_EMPTY", ARGS("grep", "x"), 1, "", "");
    tool(subject, "SORT_EMPTY", ARGS("sort"), 0, "", "");
    /* Cross multiple stdio buffers. The UTF-8 token is two bytes, one rune. */
    const char pair[] = "zulu\nalpha\n\xc3\xa9\n";
    char input[768 * (sizeof(pair) - 1) + 1];
    for (unsigned i = 0; i < 768; ++i)
        memcpy(input + i * (sizeof(pair) - 1), pair, sizeof(pair));
    tool(subject, "CAT_BYTES", ARGS("cat"), 0, input, input);
    tool(subject, "WC_RUNES", ARGS("wc", "-m"), 0, input, "9984\n");
    tool(subject, "WC_LINES", ARGS("wc", "-l"), 0, input, "2304\n");
    tool(subject, "GREP_UTF8", ARGS("grep", "-Fc", "\xc3\xa9"), 0, input, "768\n");
    tool(subject, "SORT_UNIQUE", ARGS("sort", "-u"), 0, input, "alpha\nzulu\n\xc3\xa9\n");
    tool(subject, "GREP_USAGE", ARGS("grep"), 2, "", "");
}

static void sbase_processes(void) {
    const char *subject = "sbase-processes";
    gtrt_case_start(PRODUCER, subject);
    tool(subject, "ENV", ARGS("env", "printenv", "PATH", "HOME", "USER", "LOGNAME"),
         0, NULL, "/bin\n/\nroot\nroot\n");
    tool(subject, "WHICH", ARGS("env", "PATH=/missing:/bin", "which", "echo"),
         0, NULL, "/bin/echo\n");
    tool(subject, "WHICH_MISSING", ARGS("which", "no-such-command"), 2, NULL, "");
    tool(subject, "XARGS_QUOTED", ARGS("xargs", "-n", "1", "echo"), 0,
         "'a b' \"c d\" e\\ f ;\n", "a b\nc d\ne f\n;\n");
    tool(subject, "XARGS_EMPTY", ARGS("xargs", "-r", "echo", "unexpected"), 0, "", "");
    tool(subject, "XARGS_DEFAULT", ARGS("xargs", "echo", "empty"), 0, "", "empty\n");
    tool(subject, "XARGS_SIZE", ARGS("xargs", "-s", "11", "echo"), 0,
         "aa bb cc\n", "aa bb\ncc\n");
    tool(subject, "XARGS_OVERSIZE", ARGS("xargs", "-s", "11", "echo"), 1, "12345678901\n", "");
    tool(subject, "XARGS_MISSING", ARGS("xargs", "no-such-command"), 127, "a\n", "");
    tool(subject, "XARGS_NOEXEC", ARGS("xargs", "./sample"), 126, "a\n", "");
    tool(subject, "XARGS_EXIT", ARGS("xargs", "false"), 123, "a\n", "");
    tool(subject, "XARGS_255", ARGS("xargs", "/init", "--exit-255"), 124, "a\n", "");
    tool(subject, "XARGS_ABORT", ARGS("xargs", "/init", "--abort"), 125, "a\n", "");
    argument_limits(subject);
    concurrent_commands(subject);
    stream_commands(subject);
    int status;
    check(wait(&status) == -1 && errno == ECHILD, subject);
    gtrt_pass(PRODUCER, subject);
}

static void leap_calendar(const char *subject, const char *step, char **args) {
    char *month = tool(subject, step, args, 0, NULL, NULL);
    char *days = strstr(month, "Su Mo Tu We Th Fr Sa");
    if (!days || !strstr(month, "February 2024") || strchr(month, '\033'))
        command_error(subject, step, "MONTH");
    char *p = strchr(days, '\n');
    for (unsigned day = 1; day <= 29; ++day)
        if (!p || strtoul(p, &p, 10) != day) command_error(subject, step, "DAY");
    if (p[strspn(p, " \n\t")]) command_error(subject, step, "EXTRA_DAY");
}

static void sbase_clocks(int made_data) {
    const char *subject = "sbase-clocks";
    gtrt_case_start(PRODUCER, subject);
    const struct timespec now = {1709208000, 0}; /* 2024-02-29 12:00 UTC */
    const struct timespec past[] = {now, {now.tv_sec - 2 * 86400, 0}};
    check(!clock_settime(CLOCK_REALTIME, &now) && !utimensat(AT_FDCWD, "sample", past, 0), subject);
    tool(subject, "FIND_OLD", ARGS("find", "sample", "-mtime", "+1"), 0, NULL, "sample\n");
    tool(subject, "FIND_NEW", ARGS("find", "sample", "-mtime", "-1"), 0, NULL, "");
    tool(subject, "DATE_UTC", ARGS("date", "-u", "+%Y-%m-%d"), 0, NULL, "2024-02-29\n");
    tool(subject, "DATE_SET", ARGS("date", "-u", "022912342024"), 0, NULL, "");
    struct timespec start, end;
    check(!clock_gettime(CLOCK_REALTIME, &start) && start.tv_sec >= 1709210040
          && start.tv_sec < 1709210100, subject);
    tool(subject, "DATE_READ", ARGS("date", "-u", "+%H:%M"), 0, NULL, "12:34\n");
    tool(subject, "DATE_BAD", ARGS("date", "0229xx342024"), 1, NULL, "");
    leap_calendar(subject, "CAL_LEAP", ARGS("cal", "2", "2024"));
    leap_calendar(subject, "CAL_NOW", ARGS("cal"));
    tool(subject, "CAL_BAD", ARGS("cal", "13", "2024"), 1, NULL, "");

    /* Terminal behavior is exercised on the real console. Serial prose
     * isn't a protocol record; assert calendar contents only on a file. */
    const struct gtrt_program_contract terminal = {
        subject, "/bin/cal", ARGS("cal"), 0, NULL, NULL
    };
    check(isatty(1), subject);
    invoke(&terminal, "CAL_TTY", default_env, STDERR_ONLY);
    tool(subject, "TTY", ARGS("tty"), 0, NULL, "/dev/console\n");
    tool(subject, "TTY_FILE", ARGS("tty"), 1, "", "not a tty\n");
    tool(subject, "TEST_CONSOLE", ARGS("test", "-t", "0"), 0, NULL, "");
    tool(subject, "TEST_FILE", ARGS("test", "-t", "1"), 1, NULL, "");
    char limit[32];
    snprintf(limit, sizeof(limit), "%ld\n", sysconf(_SC_ARG_MAX));
    tool(subject, "GETCONF", ARGS("getconf", "ARG_MAX"), 0, NULL, limit);
    tool(subject, "UNAME", ARGS("uname", "-sm"), 0, NULL, "genrt aarch64\n");
    check(!clock_gettime(CLOCK_MONOTONIC, &start), subject);
    tool(subject, "SLEEP", ARGS("sleep", "0.025"), 0, NULL, "");
    check(!clock_gettime(CLOCK_MONOTONIC, &end)
          && (end.tv_sec - start.tv_sec) * 1000000000L + end.tv_nsec - start.tv_nsec
                 >= 25000000L, subject);
    tool(subject, "SLEEP_BAD", ARGS("sleep", "0.0000000001"), 2, NULL, "");
    check(!unlink("sample") && !chdir("/") && !rmdir(SMOKE_DIR)
          && (!made_data || !rmdir(SMOKE_DATA)), subject);
    gtrt_pass(PRODUCER, subject);
}
