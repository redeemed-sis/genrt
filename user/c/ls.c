#include <stdio.h>
#include <stdlib.h>
#include "file_io.h"

static int list_path(const char *path, char *buffer) {
    int fd = open(path, O_RDONLY | O_DIRECTORY);
    if (fd < 0) {
        dprintf(STDERR_FILENO, "ls: cannot open\n");
        return 1;
    }

    for (;;) {
        long n = getdents64(fd, buffer, FILE_IO_SIZE);
        if (n < 0 || n > FILE_IO_SIZE) {
            dprintf(STDERR_FILENO, "ls: cannot read\n");
            close(fd);
            return 1;
        }
        if (n == 0) {
            close(fd);
            return 0;
        }

        size_t offset = 0;
        while (offset < (size_t)n) {
            const struct genrt_dirent64 *entry = next_dirent(buffer, (size_t)n, &offset);
            if (!entry || printf("%s\n", entry->d_name) < 0) {
                if (!entry) dprintf(STDERR_FILENO, "ls: bad dirent\n");
                close(fd);
                return 1;
            }
        }
    }
}

int main(int argc, char **argv) {
    char *buffer = malloc(FILE_IO_SIZE);
    if (!buffer) {
        dprintf(STDERR_FILENO, "ls: out of memory\n");
        return 1;
    }
    int failed = argc < 2 ? list_path(".", buffer) : 0;
    for (int i = 1; i < argc; i++) {
        if (list_path(argv[i], buffer) != 0) failed = 1;
    }
    free(buffer);
    return failed;
}
