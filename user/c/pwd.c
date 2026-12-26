#include "syscall.h"
#include <unistd.h>

#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv) {
    (void)argc;
    (void)argv;

    char *path = malloc(GENRT_PATH_MAX + 1);
    if (!path || !getcwd(path, GENRT_PATH_MAX + 1)) {
        free(path);
        write(STDERR_FILENO, "pwd: failed\n", 12);
        return 1;
    }

    int failed = printf("%s\n", path) < 0;
    free(path);
    return failed;
}
