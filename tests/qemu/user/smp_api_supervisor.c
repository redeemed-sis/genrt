#include "affinity.h"
#include "protocol.h"
#include <signal.h>
#include <string.h>
#include <sys/utsname.h>
#include <time.h>

#define CHILD_EXIT_CODE 41
#define MAX_EXHAUSTION_CHILDREN 31

static const char *producer = "smp-api-supervisor";

static void check(int ok, const char *subject) {
    if (!ok) gtrt_fail(producer, subject, "ASSERT");
}

#include "temporary_files.h"

static void tmpfs_diskless(void) {
    const char *subject = "tmpfs-diskless";
    gtrt_case_start(producer, subject);
    struct stat root, tmp;
    check(stat("/", &root) == 0 && stat("/tmp", &tmp) == 0
          && tmp.st_dev == root.st_dev && mkdir("/tmp/before", 0700) == -1
          && errno == EROFS, subject);
    run_init(subject);
    check(stat("/tmp", &tmp) == 0 && tmp.st_dev != root.st_dev
          && mkdir("/outside", 0700) == -1 && errno == EROFS, subject);
    text_file("/tmp/boot-mounts", "tmpfs on /tmp type tmpfs (rw)\n"
             "tmpfs on /dev/shm type tmpfs (rw)\n", subject);
    check(unlink("/tmp/boot-mounts") == 0, subject);
    temporary_pairs(subject, "/tmp");
    gtrt_pass(producer, subject);
}

static int wait_for_exit(pid_t child, int expected) {
    int status = 0;
    return waitpid(child, &status, 0) == child && WIFEXITED(status)
           && WEXITSTATUS(status) == expected;
}

static pid_t fork_exit_child(size_t expected_cpu) {
    pid_t child = fork();
    if (child == 0) {
        exit(gtrt_affinity_is_only(0, expected_cpu) ? CHILD_EXIT_CODE : 70);
    }
    return child;
}

#include "fpsimd.h"
#include "heap.h"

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

#include "shared_memory.h"

static int await_hostname(const char *expected) {
    char node[GENRT_UTSNAME_LEN + 1];
    struct timespec now, deadline;
    if (clock_gettime(CLOCK_MONOTONIC, &deadline)) return 0;
    deadline.tv_sec += 2;
    do {
        if (gethostname(node, sizeof(node))) return 0;
        if (!strcmp(node, expected)) return 1;
    } while (!clock_gettime(CLOCK_MONOTONIC, &now) && timespec_before(&now, &deadline));
    return 0;
}

static void hostname_updates(void) {
    const char *name = "hostname-updates";
    gtrt_case_start(producer, name);
    struct utsname initial, first, second, observed;
    if (uname(&initial) || sched_setforkaffinity(1)) gtrt_fail(producer, name, "SETUP");
    first = second = initial;
    memset(first.nodename, 'a', GENRT_UTSNAME_LEN);
    memset(second.nodename, 0, sizeof(second.nodename));
    second.nodename[0] = 'b';
    pid_t child = fork();
    if (child < 0) gtrt_fail(producer, name, "FORK");
    if (!child) {
        /* Wait for the reader to acknowledge the first full-length name. */
        if (sethostname(first.nodename, GENRT_UTSNAME_LEN) || !await_hostname(second.nodename))
            _exit(1);
        for (int i = 0; i < 128; i++) {
            if (sethostname(first.nodename, GENRT_UTSNAME_LEN)
                || sethostname(second.nodename, 1)) _exit(1);
        }
        _exit(0);
    }
    if (!await_hostname(first.nodename) || sethostname(second.nodename, 1))
        gtrt_fail(producer, name, "START");
    for (int i = 0; i < 256; i++) {
        if (uname(&observed) || (memcmp(&observed, &first, sizeof(observed))
            && memcmp(&observed, &second, sizeof(observed)))) gtrt_fail(producer, name, "SNAPSHOT");
    }
    char node[GENRT_UTSNAME_LEN + 1];
    if (!wait_for_exit(child, 0) || gethostname(node, sizeof(node)) || strcmp(node, "b")
        || sethostname(initial.nodename, strlen(initial.nodename))) gtrt_fail(producer, name, "FINAL");
    gtrt_pass(producer, name);
}

static void explicit_placement(void) {
    const char *name = "explicit-placement";
    gtrt_case_start(producer, name);
    if (sched_setforkaffinity(1) != 0) {
        gtrt_fail(producer, name, "SET");
    }
    pid_t child = fork_exit_child(1);
    if (child < 0 || !gtrt_affinity_is_only(child, 1)
        || !wait_for_exit(child, CHILD_EXIT_CODE)) {
        gtrt_fail(producer, name, "CHILD");
    }
    gtrt_pass(producer, name);
}

static void one_shot_placement(void) {
    const char *name = "one-shot-placement";
    gtrt_case_start(producer, name);
    if (sched_setforkaffinity(1) != 0) {
        gtrt_fail(producer, name, "SET");
    }
    pid_t explicit_child = fork_exit_child(1);
    if (explicit_child < 0
        || !wait_for_exit(explicit_child, CHILD_EXIT_CODE)) {
        gtrt_fail(producer, name, "EXPLICIT_CHILD");
    }
    pid_t default_child = fork_exit_child(0);
    if (default_child < 0 || !wait_for_exit(default_child, CHILD_EXIT_CODE)) {
        gtrt_fail(producer, name, "DEFAULT_CHILD");
    }
    gtrt_pass(producer, name);
}

static void override_placement(void) {
    const char *name = "override-placement";
    gtrt_case_start(producer, name);
    if (sched_setforkaffinity(1) != 0 || sched_setforkaffinity(2) != 0) {
        gtrt_fail(producer, name, "SET");
    }
    pid_t child = fork_exit_child(2);
    if (child < 0 || !wait_for_exit(child, CHILD_EXIT_CODE)) {
        gtrt_fail(producer, name, "CHILD");
    }
    gtrt_pass(producer, name);
}

static void reset_placement(void) {
    const char *name = "reset-placement";
    gtrt_case_start(producer, name);
    if (sched_setforkaffinity(1) != 0 || sched_setforkaffinity(-1) != 0) {
        gtrt_fail(producer, name, "RESET");
    }
    pid_t child = fork_exit_child(0);
    if (child < 0 || !wait_for_exit(child, CHILD_EXIT_CODE)) {
        gtrt_fail(producer, name, "CHILD");
    }
    gtrt_pass(producer, name);
}

static void failed_fork_preserves_placement(void) {
    const char *name = "failed-fork-preserves-placement";
    pid_t children[MAX_EXHAUSTION_CHILDREN];
    size_t child_count = 0;

    gtrt_case_start(producer, name);
    while (child_count < MAX_EXHAUSTION_CHILDREN) {
        pid_t child = fork_exit_child(0);
        if (child < 0) {
            break;
        }
        children[child_count++] = child;
    }
    if (child_count == 0 || child_count == MAX_EXHAUSTION_CHILDREN) {
        gtrt_fail(producer, name, "NO_BOUNDED_EXHAUSTION");
    }
    if (sched_setforkaffinity(3) != 0 || fork_exit_child(3) >= 0) {
        gtrt_fail(producer, name, "EXPECTED_FAILURE");
    }
    if (!wait_for_exit(children[0], CHILD_EXIT_CODE)) {
        gtrt_fail(producer, name, "REAP_FOR_RETRY");
    }
    pid_t retry = fork_exit_child(3);
    if (retry < 0 || !wait_for_exit(retry, CHILD_EXIT_CODE)) {
        gtrt_fail(producer, name, "RETRY");
    }
    for (size_t index = 1; index < child_count; index++) {
        if (!wait_for_exit(children[index], CHILD_EXIT_CODE)) {
            gtrt_fail(producer, name, "REAP_REMAINDER");
        }
    }
    gtrt_pass(producer, name);
}

static void remote_exec(void) {
    const char *name = "remote-exec";
    gtrt_case_start(producer, name);
    if (sched_setforkaffinity(2) != 0) {
        gtrt_fail(producer, name, "SET");
    }
    pid_t child = fork();
    if (child < 0) {
        gtrt_fail(producer, name, "FORK");
    }
    if (child == 0) {
        char *argv[] = {"echo", "smp-contract", NULL};
        execve("/bin/echo", argv, NULL);
        exit(126);
    }
    if (!wait_for_exit(child, 0)) {
        gtrt_fail(producer, name, "CHILD_STATUS");
    }
    gtrt_pass(producer, name);
}

static void exec_preserves_affinity(void) {
    const char *name = "exec-preserves-affinity";
    gtrt_case_start(producer, name);
    if (sched_setforkaffinity(2) != 0) {
        gtrt_fail(producer, name, "SET");
    }
    pid_t child = fork();
    if (child < 0) {
        gtrt_fail(producer, name, "FORK");
    }
    if (child == 0) {
        char *argv[] = {"init", "--affinity-probe", "2", NULL};
        execve("/init", argv, NULL);
        exit(126);
    }
    if (!gtrt_affinity_is_only(child, 2)
        || !wait_for_exit(child, CHILD_EXIT_CODE)) {
        gtrt_fail(producer, name, "CHILD");
    }
    gtrt_pass(producer, name);
}

static void wait_any(void) {
    const char *name = "wait-any";
    gtrt_case_start(producer, name);
    if (waitpid(0, NULL, 0) != -1 || errno != ENOTSUP
        || waitpid(-2, NULL, 0) != -1 || errno != ENOTSUP
        || waitpid(-1, NULL, WNOHANG) != -1 || errno != ENOTSUP)
        gtrt_fail(producer, name, "UNSUPPORTED");

    // Reuse process slots and exec images. Either CPU may finish first.
    pid_t stale = 0;
    for (int batch = 0; batch < 4; ++batch) {
        pid_t children[2];
        for (int i = 0; i < 2; ++i) {
            if (sched_setforkaffinity(i + 1)) gtrt_fail(producer, name, "PLACEMENT");
            children[i] = fork();
            if (children[i] < 0) gtrt_fail(producer, name, "FORK");
            if (!children[i]) {
                if (batch == 0 && i == 1
                    && (waitpid(children[0], NULL, 0) != -1 || errno != ECHILD
                        || wait(NULL) != -1 || errno != ECHILD)) _exit(70);
                char *argv[] = {"init", "--affinity-probe", i ? "2" : "1", NULL};
                execve("/init", argv, NULL);
                _exit(126);
            }
        }
        if (stale && (waitpid(stale, NULL, 0) != -1 || errno != ECHILD))
            gtrt_fail(producer, name, "STALE");
        if (wait((int *)1) != -1 || errno != EFAULT)
            gtrt_fail(producer, name, "BAD_STATUS");
        for (int i = 0; i < 2; ++i) {
            int status;
            // In the first batch leave CPU1 uncollected until CPU2 has
            // checked that its sibling is not its child, even if a zombie.
            pid_t pid = batch == 0 && i == 0 ? waitpid(children[1], &status, 0) : wait(&status);
            if (pid <= 0 || (pid != children[0] && pid != children[1])
                || !WIFEXITED(status) || WEXITSTATUS(status) != CHILD_EXIT_CODE)
                gtrt_fail(producer, name, "REAP");
            children[pid == children[0] ? 0 : 1] = 0;
            stale = pid;
        }
        if (wait(NULL) != -1 || errno != ECHILD) gtrt_fail(producer, name, "ECHILD");
    }
    gtrt_pass(producer, name);
}

static void unexpected_cleanup(void) {
    _exit(70);
}

static void abnormal_termination(void) {
    const char *name = "abnormal-termination";
    gtrt_case_start(producer, name);
    if (raise(-1) != -1 || errno != EINVAL || raise(SIGTERM) != -1 || errno != ENOTSUP)
        gtrt_fail(producer, name, "UNSUPPORTED");

    pid_t child = fork();
    if (!child) exit(134);
    if (child < 0 || !wait_for_exit(child, 134)) gtrt_fail(producer, name, "EXIT_134");

    // Exceed the process table capacity, alternating local and remote exits.
    for (int i = 0; i < 8; ++i) {
        int cpu = (i & 1) ? 3 : 0;
        if (sched_setforkaffinity(cpu)) gtrt_fail(producer, name, "PLACEMENT");
        child = fork();
        if (child < 0) gtrt_fail(producer, name, "FORK");
        if (!child) {
            if (!gtrt_affinity_is_only(0, cpu) || atexit(unexpected_cleanup)
                || close(STDOUT_FILENO) || close(STDERR_FILENO)) _exit(71);
            if (i & 2) abort();
            raise(SIGABRT);
            _exit(72);
        }
        int status = 0;
        if (waitpid(child, (int *)1, 0) != -1 || errno != EFAULT)
            gtrt_fail(producer, name, "BAD_STATUS");
        pid_t reaped = (i & 4) ? wait(&status) : waitpid(child, &status, 0);
        if (reaped != child || !WIFSIGNALED(status)
            || WTERMSIG(status) != SIGABRT || WIFEXITED(status) || (status & 0x80))
            gtrt_fail(producer, name, "ABORT_STATUS");
        if (waitpid(child, NULL, 0) != -1 || errno != ECHILD)
            gtrt_fail(producer, name, "SECOND_REAP");
    }
    gtrt_pass(producer, name);
}

static void remote_fault_reap(void) {
    const char *name = "remote-fault-reap";
    gtrt_case_start(producer, name);
    if (sched_setforkaffinity(3) != 0) {
        gtrt_fail(producer, name, "SET");
    }
    pid_t child = fork();
    if (child < 0) {
        gtrt_fail(producer, name, "FORK");
    }
    if (child == 0) {
        char *argv[] = {"fault-null", NULL};
        execve("/.__genrt_test__/bin/fault-null", argv, NULL);
        exit(126);
    }
    if (!gtrt_affinity_is_only(child, 3)) {
        gtrt_fail(producer, name, "AFFINITY");
    }
    int status = 0;
    if (wait(&status) != child || status != 0x7f || WIFSIGNALED(status)) {
        gtrt_fail(producer, name, "FAULT_STATUS");
    }
    gtrt_pass(producer, name);
}

static void affinity_validation(void) {
    const char *name = "affinity-validation";
    cpu_set_t mask;
    gtrt_case_start(producer, name);
    if (sched_setforkaffinity(4) >= 0 || sched_setforkaffinity(-2) >= 0
        || sched_setforkaffinity(-1) != 0 || !gtrt_affinity_is_only(0, 0)
        || sched_getaffinity(-1, sizeof(mask), &mask) != -GTRT_ESRCH) {
        gtrt_fail(producer, name, "INVALID_ACCEPTED");
    }
    gtrt_pass(producer, name);
}

static void taskset_placement(void) {
    const char *name = "taskset-placement";
    char *argv[] = {"taskset", "1", "/init", "--taskset-probe", "1",
                    "alpha", "beta", NULL};

    gtrt_case_start(producer, name);
    pid_t child = fork();
    if (child < 0) {
        gtrt_fail(producer, name, "FORK");
    }
    if (child == 0) {
        execve("/bin/taskset", argv, NULL);
        exit(126);
    }
    if (!wait_for_exit(child, 0)) {
        gtrt_fail(producer, name, "CHILD_STATUS");
    }
    gtrt_pass(producer, name);
}

#include "realtime.h"

static void secondary_monotonic_sleep(void) {
    const char *name = "secondary-monotonic-sleep";
    struct timespec parent_before;
    struct timespec parent_after;

    gtrt_case_start(producer, name);
    if (clock_gettime(CLOCK_MONOTONIC, &parent_before) != 0
        || sched_setforkaffinity(2) != 0) {
        gtrt_fail(producer, name, "SETUP");
    }
    pid_t child = fork();
    if (child < 0) {
        gtrt_fail(producer, name, "FORK");
    }
    if (child == 0) {
        struct timespec deadline;
        struct timespec actual;
        struct timespec raw;
        if (!gtrt_affinity_is_only(0, 2)
            || clock_gettime(CLOCK_MONOTONIC, &deadline) != 0
            || timespec_before(&deadline, &parent_before)
            || genrt_syscall2(SYS_CLOCK_GETTIME, CLOCK_MONOTONIC, (long)&raw) != 0
            || clock_gettime(CLOCK_MONOTONIC, &actual) != 0
            || timespec_before(&raw, &deadline) || timespec_before(&actual, &raw)) {
            exit(80);
        }
        deadline = timespec_add_ns(deadline, 5000000L);
        if (clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &deadline, NULL)
                != 0
            || clock_gettime(CLOCK_MONOTONIC, &actual) != 0
            || timespec_before(&actual, &deadline)
            || !gtrt_affinity_is_only(0, 2)) {
            exit(81);
        }
        exit(0);
    }
    if (!wait_for_exit(child, 0)
        || clock_gettime(CLOCK_MONOTONIC, &parent_after) != 0
        || timespec_before(&parent_after, &parent_before)) {
        gtrt_fail(producer, name, "CHILD");
    }
    gtrt_pass(producer, name);
}

static void secondary_rtbench(void) {
    const char *name = "secondary-rtbench";
    char *taskset_argv[] = {"taskset", "1", "rtbench", "-p", "1000000",
                            "-n", "3", "-o", "0", NULL};
    gtrt_case_start(producer, name);
    pid_t launcher = fork();
    if (launcher < 0) gtrt_fail(producer, name, "FORK_LAUNCHER");
    if (launcher == 0) {
        execve("/bin/taskset", taskset_argv, NULL);
        exit(126);
    }
    if (!wait_for_exit(launcher, 0)) gtrt_fail(producer, name, "TASKSET_STATUS");

    /* taskset's grandchild PID is private. A second production exec gives
     * this supervisor a child handle for the immutable owner assertion. */
    if (sched_setforkaffinity(1) != 0) gtrt_fail(producer, name, "SET");
    pid_t child = fork();
    if (child < 0) gtrt_fail(producer, name, "FORK");
    if (child == 0) {
        char *argv[] = {"rtbench", "-p", "1000000", "-n", "3", "-o", "7", NULL};
        if (!gtrt_affinity_is_only(0, 1)) exit(82);
        execve("/bin/rtbench", argv, NULL);
        exit(126);
    }
    if (!gtrt_affinity_is_only(child, 1) || !wait_for_exit(child, 0)
        || !gtrt_affinity_is_only(0, 0)) gtrt_fail(producer, name, "CHILD");
    gtrt_pass(producer, name);
}

// argc + three args + one env entry + two NULLs: seven 8-byte words,
// padded to 64 bytes. All remaining bytes belong to terminated strings.
#define EXEC_VALUE_BYTES (GENRT_ARG_MAX - 64 - sizeof("/init") - sizeof("--args") - sizeof("KEY=value"))

static int check_exec_args(char **argv) {
    char **envp = argv + 4;
    if (environ != envp || !getenv("KEY") || strcmp(getenv("KEY"), "value")) return 91;
    if (strcmp(argv[0], "/init") || !envp[0] || strcmp(envp[0], "KEY=value") || envp[1]
        || strlen(argv[2]) != EXEC_VALUE_BYTES - 1) return 90;

    // The original SP points at argc, one word below argv. Exercise the
    // bottom of the working stack and probe the guard without faulting.
    uintptr_t sp = (uintptr_t)argv - sizeof(uintptr_t);
    volatile char *bottom = (volatile char *)(sp - GENRT_USER_STACK_BYTES);
    if (sp % HEAP_PAGE || getcwd((char *)bottom - HEAP_PAGE, HEAP_PAGE)) return 91;
    *bottom = 's';
    pid_t child = fork();
    if (child == 0) {
        if (*bottom != 's' || argv[2][0] != 'x' || envp[0][0] != 'K') exit(92);
        *bottom = argv[2][0] = envp[0][0] = 'c';
        exit(0);
    }
    if (child < 0 || !wait_for_exit(child, 0) || *bottom != 's'
        || argv[2][0] != 'x' || envp[0][0] != 'K') return 93;
    return 0;
}

static void exec_arguments(void) {
    const char *name = "exec-arguments";
    gtrt_case_start(producer, name);
    if (sysconf(_SC_ARG_MAX) != GENRT_ARG_MAX || sysconf(_SC_NPROCESSORS_CONF) != 4
        || sysconf(_SC_NPROCESSORS_ONLN) != 4) gtrt_fail(producer, name, "CONFIG");
    pid_t child = fork();
    if (child == 0) {
        char *value = malloc(EXEC_VALUE_BYTES + 1);
        if (!value) exit(94);
        memset(value, 'x', EXEC_VALUE_BYTES);
        value[EXEC_VALUE_BYTES] = 0;
        char *argv[] = {"/init", "--args", value, NULL};
        char *envp[] = {"KEY=value", NULL};
        if (!(execve("/init", argv, envp) == -1 && errno == E2BIG)) exit(95);
        value[EXEC_VALUE_BYTES - 1] = 0;
        execve("/init", argv, envp);
        exit(96);
    }
    if (child < 0 || !wait_for_exit(child, 0)) gtrt_fail(producer, name, "ARG_STACK");
    gtrt_pass(producer, name);
}

int main(int argc, char **argv) {
    if (!allocator_ready(argc, argv)) return 79;
    if (argc == 2 && !strcmp(argv[1], "--shm-creator")) return shm_creator();
    if (argc == 2 && !strcmp(argv[1], "--shm-exec")) return shm_exec();
    if (argc == 3 && !strcmp(argv[1], "--args")) return check_exec_args(argv);
    if (argc == 2 && strcmp(argv[1], "--heap-exec") == 0) {
        return heap_after_exec();
    }
    if (argc == 2 && strcmp(argv[1], "--fp-exec") == 0) {
        return memcmp(&entry_bank, &zero_bank, sizeof(entry_bank)) == 0 ? 0 : 97;
    }
    if (argc == 5 && (strcmp(argv[0], "/init") == 0)
        && (strcmp(argv[1], "--taskset-probe") == 0)
        && (strcmp(argv[2], "1") == 0) && (strcmp(argv[3], "alpha") == 0)
        && (strcmp(argv[4], "beta") == 0)) {
        return gtrt_affinity_is_only(0, 1) ? 0 : 73;
    }
    if (argc == 3 && (strcmp(argv[1], "--affinity-probe") == 0)) {
        if (argv[2][0] < '0' || argv[2][0] > '3' || argv[2][1] != '\0') {
            return 71;
        }
        return gtrt_affinity_is_only(0, (size_t)(argv[2][0] - '0'))
                   ? CHILD_EXIT_CODE
                   : 72;
    }

    gtrt_ready(producer, "smp-userspace-contract");
    fp_lifecycle("/init");
    heap_lifecycle();
    allocator_lifecycle();
    exec_arguments();
    hostname_updates();
    explicit_placement();
    one_shot_placement();
    override_placement();
    reset_placement();
    failed_fork_preserves_placement();
    remote_exec();
    exec_preserves_affinity();
    wait_any();
    abnormal_termination();
    remote_fault_reap();
    affinity_validation();
    taskset_placement();
    realtime_clock();
    secondary_monotonic_sleep();
    secondary_rtbench();
    anonymous_memory();
    address_waits();
    tmpfs_diskless();
    named_memory();
    gtrt_done(producer, "smp-userspace-contract");
}
