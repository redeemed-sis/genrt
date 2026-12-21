#include <stdio.h>
#include <stdlib.h>
#include "file_io.h"

int main(int argc, char **argv) {
    char *buffer = malloc(FILE_IO_SIZE);
    if (!buffer) {
        dprintf(STDERR_FILENO, "cat: out of memory\n");
        return 1;
    }

    int failed = 0;
    if (argc < 2 && copy_to_stdout(STDIN_FILENO, buffer) != 0) {
        dprintf(STDERR_FILENO, "cat: copy failed\n");
        failed = 1;
    }
    for (int i = 1; i < argc; i++) {
        int fd = open(argv[i], O_RDONLY);
        if (fd < 0) {
            dprintf(STDERR_FILENO, "cat: cannot open\n");
            failed = 1;
            continue;
        }

        if (copy_to_stdout(fd, buffer) != 0) {
            dprintf(STDERR_FILENO, "cat: copy failed\n");
            failed = 1;
        }
        close(fd);
    }

    free(buffer);
    return failed;
}
