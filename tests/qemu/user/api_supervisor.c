#include "affinity.h"
#include "protocol.h"
#include "product_contracts.h"
#include <string.h>
#include <time.h>

#define TASKSET_LARGE_ARG_BYTES 62000

static const char *producer = "api-supervisor";
static char taskset_large_arg[TASKSET_LARGE_ARG_BYTES + 1];

static int exec_and_wait(const char *path, char *const argv[], int expected) {
    pid_t child = fork();
    if (child < 0) {
        return 0;
    }
    if (child == 0) {
        if (strcmp(path, "/.__genrt_test__/bin/init") == 0) {
            int input = open("/.__genrt_test__/init-input", O_RDONLY);
            if (input < 0 || dup2(input, 0) != 0) exit(125);
            if (input != 0) close(input);
        }
        execve(path, argv, NULL);
        exit(126);
    }

    int status = 0;
    return waitpid(child, &status, 0) == child && WIFEXITED(status)
           && WEXITSTATUS(status) == expected;
}

static void init_affinity(void) {
    const char *name = "init-affinity";
    gtrt_case_start(producer, name);
    if (!gtrt_affinity_is_only(0, 0)) {
        gtrt_fail(producer, name, "MASK");
    }
    gtrt_pass(producer, name);
}

static void run_case(const char *name) {
    gtrt_case_start(producer, name);
    pid_t child = fork();
    if (child < 0) {
        gtrt_fail(producer, name, "FORK");
    }
    if (child == 0) {
        char *argv[] = {"api-case", (char *)name, NULL};
        execve("/.__genrt_test__/bin/api-case", argv, NULL);
        exit(126);
    }
    int status = 0;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status)
        || WEXITSTATUS(status) != 0) {
        gtrt_fail(producer, name, "CHILD_STATUS");
    }
    gtrt_pass(producer, name);
}

static void run_program(const struct gtrt_program_contract *contract) {
    gtrt_case_start(producer, contract->case_name);
    if (!exec_and_wait(contract->path,
                       contract->argv,
                       contract->expected_exit)) {
        gtrt_fail(producer, contract->case_name, "CHILD_STATUS");
    }
    gtrt_pass(producer, contract->case_name);
}

static void taskset_cli_validation(void) {
    const char *name = "taskset-cli-validation";
    char *valid[] = {"taskset", "0", "/.__genrt_test__/bin/api-case",
                     "taskset-probe", "alpha", "beta", NULL};
    char *missing_cpu[] = {"taskset", NULL};
    char *malformed_cpu[] = {"taskset", "1x", "echo", NULL};
    char *overflow_cpu[] = {"taskset", "2147483648", "echo", NULL};
    char *missing_program[] = {"taskset", "0", NULL};
    char *empty_program[] = {"taskset", "0", "", NULL};
    char *unavailable_cpu[] = {"taskset", "1", "echo", NULL};
    char *missing_executable[] = {"taskset", "0", "missing-executable",
                                  NULL};
    char *child_status[] = {"taskset", "0",
                            "/.__genrt_test__/bin/api-case", "unknown",
                            NULL};
    char *aborted[] = {"taskset", "0", "/.__genrt_test__/bin/api-case", "abort", NULL};
    char *large_argv[] = {"taskset", "0", "/.__genrt_test__/bin/api-case",
                          "taskset-large-probe", taskset_large_arg, NULL};

    gtrt_case_start(producer, name);
    if (!exec_and_wait("/bin/taskset", valid, 0)
        || !exec_and_wait("/bin/taskset", missing_cpu, 2)
        || !exec_and_wait("/bin/taskset", malformed_cpu, 2)
        || !exec_and_wait("/bin/taskset", overflow_cpu, 2)
        || !exec_and_wait("/bin/taskset", missing_program, 2)
        || !exec_and_wait("/bin/taskset", empty_program, 2)
        || !exec_and_wait("/bin/taskset", unavailable_cpu, 1)
        || !exec_and_wait("/bin/taskset", missing_executable, 127)
        || !exec_and_wait("/bin/taskset", child_status, 65)
        || !exec_and_wait("/bin/taskset", aborted, 1)) {
        gtrt_fail(producer, name, "RESULT");
    }

    memset(taskset_large_arg, 'x', TASKSET_LARGE_ARG_BYTES);
    taskset_large_arg[TASKSET_LARGE_ARG_BYTES] = '\0';
    if (!exec_and_wait("/bin/taskset", large_argv, 0)) {
        gtrt_fail(producer, name, "LARGE_ARGV");
    }

    char *lifecycle[] = {"taskset", "0", "echo", NULL};
    for (size_t iteration = 0; iteration < 20; iteration++) {
        if (!exec_and_wait("/bin/taskset", lifecycle, 0)) {
            gtrt_fail(producer, name, "REAP");
        }
    }
    gtrt_pass(producer, name);
}

static void sleep_cli_validation(void) {
    const char *name = "sleep-cli-validation";
    char *zero[] = {"sleep", "0", NULL};
    char *millisecond[] = {"sleep", ".001", NULL};
    char *fractional[] = {"sleep", "1.125", NULL};
    char *missing[] = {"sleep", NULL};
    char *extra[] = {"sleep", "0", "extra", NULL};
    char *negative[] = {"sleep", "-1", NULL};
    char *malformed[] = {"sleep", "1..5", NULL};
    char *too_precise[] = {"sleep", "0.0000000001", NULL};
    char *non_decimal[] = {"sleep", "one", NULL};
    char *overflow[] = {"sleep", "4294967296", NULL};
    char *fraction_overflow[] = {"sleep", "4294967295.000000001", NULL};

    gtrt_case_start(producer, name);
    struct timespec start, end;
    if (clock_gettime(CLOCK_MONOTONIC, &start) != 0
        || !exec_and_wait("/bin/sleep", fractional, 0)
        || clock_gettime(CLOCK_MONOTONIC, &end) != 0
        || (end.tv_sec - start.tv_sec) * 1000000000L + end.tv_nsec - start.tv_nsec
               < 1125000000L) {
        gtrt_fail(producer, name, "FRACTIONAL_SLEEP");
    }
    if (!exec_and_wait("/bin/sleep", zero, 0)
        || !exec_and_wait("/bin/sleep", millisecond, 0)
        || !exec_and_wait("/bin/sleep", missing, 2)
        || !exec_and_wait("/bin/sleep", extra, 2)
        || !exec_and_wait("/bin/sleep", negative, 2)
        || !exec_and_wait("/bin/sleep", malformed, 2)
        || !exec_and_wait("/bin/sleep", too_precise, 2)
        || !exec_and_wait("/bin/sleep", non_decimal, 2)
        || !exec_and_wait("/bin/sleep", overflow, 2)
        || !exec_and_wait("/bin/sleep", fraction_overflow, 2)) {
        gtrt_fail(producer, name, "RESULT");
    }
    gtrt_pass(producer, name);
}

static void rtbench_cli_validation(void) {
    const char *name = "rtbench-cli-validation";
    char *valid[] = {"rtbench", "-p", "1000000", "-n", "3", "-o", "7", NULL};
    // Exercise the production utility with a long but valid numeric argument.
    memset(taskset_large_arg, '0', TASKSET_LARGE_ARG_BYTES);
    taskset_large_arg[TASKSET_LARGE_ARG_BYTES] = '\0';
    char *padded[] = {"rtbench", "-p1", "-n1", "-o", taskset_large_arg, NULL};
    char *expanded[] = {"rtbench", "-p1", "-n10001", "-o0", NULL};
    char *verbose[] = {"rtbench", "-p", "1000000", "-n", "3", "-o", "7", "-v", NULL};
    char *invalid[][10] = {
        {"rtbench", NULL},
        {"rtbench", "-p", "1000000", "-n", "3", NULL},
        {"rtbench", "-p0", "-n1", "-o0", NULL},
        {"rtbench", "-p1x", "-n1", "-o0", NULL},
        {"rtbench", "-p18446744073709551616", "-n1", "-o0", NULL},
        {"rtbench", "-p1", "-n0", "-o0", NULL},
        {"rtbench", "-p1", "-n4294967296", "-o0", NULL},
        {"rtbench", "-p1", "-n1", "-o4294967296", NULL},
        {"rtbench", "-p1", "-n1", "-o-1", NULL},
        {"rtbench", "-p1", "-n1", "-o0", "-p2", NULL},
        {"rtbench", "-p1", "-n1", "-o0", "extra", NULL},
        {"rtbench", "-p1", "-n1", "-o0", "-x", NULL},
        {"rtbench", "-p1", "-n1", "-o0", "-vv", NULL},
        {"rtbench", "-p1", "-n1", "-o0", "-C", NULL},
        {"rtbench", "-p1", "-n1", "-o0", "-CC", NULL},
    };
    char *overflow[] = {"rtbench", "-p18446744073709551615", "-n2", "-o0", NULL};
    gtrt_case_start(producer, name);
    if (!exec_and_wait("/bin/rtbench", valid, 0)
        || !exec_and_wait("/bin/rtbench", padded, 0)
        || !exec_and_wait("/bin/rtbench", expanded, 0)
        || !exec_and_wait("/bin/rtbench", verbose, 0)
        || !exec_and_wait("/bin/rtbench", overflow, 1)) {
        gtrt_fail(producer, name, "RESULT");
    }
    for (size_t index = 0; index < sizeof(invalid) / sizeof(*invalid); index++) {
        if (!exec_and_wait("/bin/rtbench", invalid[index], 2)) {
            gtrt_fail(producer, name, "INVALID_ACCEPTED");
        }
    }
    gtrt_pass(producer, name);
}

int main(void) {
    gtrt_ready(producer, "userspace-contract");
    init_affinity();
    run_case("support-library");
    run_case("system-identity");
    run_case("accounts");
    run_case("configuration");
    run_case("file-io");
    run_case("descriptors");
    run_case("raw-descriptors");
    run_case("directory-io");
    run_case("directory-streams");
    run_case("syscall-boundaries");
    run_case("cwd-paths");
    run_case("process-control");
    run_case("fork-affinity-validation");
    run_case("process-affinity-validation");
    run_case("reboot-validation");
    run_case("time-api");
    taskset_cli_validation();
    sleep_cli_validation();
    rtbench_cli_validation();
    for (size_t index = 0; index < GTRT_PROGRAM_CONTRACT_COUNT; index++) {
        run_program(&GTRT_PROGRAM_CONTRACTS[index]);
    }
    gtrt_done(producer, "userspace-contract");
}
