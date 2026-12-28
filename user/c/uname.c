#include <stdio.h>
#include <sys/utsname.h>
#include <unistd.h>

static int usage(void) {
    fputs("usage: uname [-asnrvm]\n", stderr);
    return 2;
}

int main(int argc, char **argv) {
    enum { SYSTEM = 1, NODE = 2, RELEASE = 4, VERSION = 8, MACHINE = 16 };
    unsigned fields = 0;
    int option;
    opterr = 0;
    while ((option = getopt(argc, argv, "asnrvm")) != -1) {
        switch (option) {
            case 'a': fields = SYSTEM | NODE | RELEASE | VERSION | MACHINE; break;
            case 's': fields |= SYSTEM; break;
            case 'n': fields |= NODE; break;
            case 'r': fields |= RELEASE; break;
            case 'v': fields |= VERSION; break;
            case 'm': fields |= MACHINE; break;
            default: return usage();
        }
    }
    if (optind != argc) return usage();
    if (!fields) fields = SYSTEM;

    struct utsname info;
    if (uname(&info) < 0) {
        perror("uname");
        return 1;
    }
    const char *values[] = {info.sysname, info.nodename, info.release, info.version, info.machine};
    const char *separator = "";
    for (unsigned i = 0; i < sizeof(values) / sizeof(values[0]); i++) {
        if (!(fields & (1u << i))) continue;
        if (printf("%s%s", separator, values[i]) < 0) return 1;
        separator = " ";
    }
    return putchar('\n') == EOF || fflush(stdout) == EOF;
}
