#include <genrt/affinity.h>
#include <genrt/parse.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define TASKSET_PATH_PREFIX "/bin/"
#define TASKSET_CPU_MAX 2147483647U
#define TASKSET_FAILURE 1
#define TASKSET_USAGE 2

int main(int argc, char **argv) {
    if (argc < 3 || argv[2][0] == '\0') {
        dprintf(STDERR_FILENO, "%s", "taskset: usage: taskset <cpu> <program> [args...]\n");
        return TASKSET_USAGE;
    }

    uint32_t cpu;
    if (genrt_parse_u32_decimal(argv[1], TASKSET_CPU_MAX, &cpu) != 0) {
        dprintf(STDERR_FILENO, "%s", "taskset: invalid cpu\n");
        return TASKSET_USAGE;
    }

    char *program_path = NULL;
    const char *path = argv[2];
    if (strchr(path, '/') == NULL) {
        size_t length = sizeof(TASKSET_PATH_PREFIX) + strlen(path);
        if (length > GENRT_PATH_MAX + 1) {
            dprintf(STDERR_FILENO, "%s", "taskset: program path too long\n");
            return TASKSET_USAGE;
        }
        program_path = malloc(length);
        if (!program_path) {
            dprintf(STDERR_FILENO, "%s", "taskset: out of memory\n");
            return TASKSET_FAILURE;
        }
        memcpy(program_path, TASKSET_PATH_PREFIX, sizeof(TASKSET_PATH_PREFIX) - 1);
        memcpy(program_path + sizeof(TASKSET_PATH_PREFIX) - 1, path, strlen(path) + 1);
        path = program_path;
    }

    if (sched_setforkaffinity((int)cpu) != 0) {
        free(program_path);
        dprintf(STDERR_FILENO, "%s", "taskset: unavailable cpu\n");
        return TASKSET_FAILURE;
    }

    pid_t child = fork();
    if (child != 0) free(program_path);
    if (child < 0) {
        dprintf(STDERR_FILENO, "%s", "taskset: fork failed\n");
        return TASKSET_FAILURE;
    }
    if (child == 0) {
        execve(path, &argv[2], environ);
        dprintf(STDERR_FILENO, "%s", "taskset: exec failed\n");
        _exit(127);
    }

    int status = 0;
    if (waitpid(child, &status, 0) != child) {
        dprintf(STDERR_FILENO, "%s", "taskset: wait failed\n");
        return TASKSET_FAILURE;
    }
    if (!WIFEXITED(status)) {
        dprintf(STDERR_FILENO, "%s", WIFSIGNALED(status)
                ? "taskset: child aborted\n" : "taskset: child faulted\n");
        return TASKSET_FAILURE;
    }
    return WEXITSTATUS(status);
}
