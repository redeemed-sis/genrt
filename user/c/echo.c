#include "syscall.h"
#include <unistd.h>

#include <stdio.h>

int main(int argc, char **argv) {
    for (int i = 1; i < argc; i++) {
        if (i > 1) {
            putchar(' ');
        }
        printf("%s", argv[i]);
    }
    return putchar('\n') == EOF || ferror(stdout);
}
