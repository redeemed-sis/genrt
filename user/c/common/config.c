#include <limits.h>
#include <string.h>
#include <unistd.h>
#include <genrt/raw.h>

#include "abi.h"

/* Private ABI values, independent of the public Picolibc selectors. */
enum { CPUS_CONFIGURED = 1, CPUS_ONLINE = 2 };
enum { BY_PATH = 0, BY_FD = 1 };
enum { COMPONENT_BYTES = 1, PATH_BUFFER_BYTES = 2 };

long sysconf(int name) {
    switch (name) {
        case _SC_ARG_MAX: return ARG_MAX;
        case _SC_OPEN_MAX: return OPEN_MAX;
        case _SC_PAGESIZE: return GENRT_PAGE_SIZE;
        case _SC_HOST_NAME_MAX: return HOST_NAME_MAX;
        case _SC_NPROCESSORS_CONF:
            return genrt_result(genrt_syscall1(SYS_SYSCONF, CPUS_CONFIGURED));
        case _SC_NPROCESSORS_ONLN:
            return genrt_result(genrt_syscall1(SYS_SYSCONF, CPUS_ONLINE));
        case _SC_LOGIN_NAME_MAX:
            /* No login database yet: indeterminate, not an errno failure. */
            return -1;
        default:
            errno = EINVAL;
            return -1;
    }
}

static long path_limit(int kind, long target, int name) {
    int query;
    switch (name) {
        case _PC_NAME_MAX: query = COMPONENT_BYTES; break;
        case _PC_PATH_MAX: query = PATH_BUFFER_BYTES; break;
        default: errno = EINVAL; return -1;
    }
    return genrt_result(genrt_syscall3(SYS_PATHCONF, kind, target, query));
}

long pathconf(const char *path, int name) {
    return path_limit(BY_PATH, (long)path, name);
}

long fpathconf(int fd, int name) {
    return path_limit(BY_FD, fd, name);
}

size_t confstr(int name, char *buf, size_t len) {
    static const char path[] = "/bin";
    if (name != _CS_PATH) {
        errno = EINVAL;
        return 0;
    }
    if (len) {
        size_t count = len < sizeof(path) ? len - 1 : sizeof(path) - 1;
        memcpy(buf, path, count);
        buf[count] = '\0';
    }
    return sizeof(path);
}
