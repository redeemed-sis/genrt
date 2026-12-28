#include <errno.h>
#include <limits.h>
#include <string.h>
#include <unistd.h>
#include <genrt/errno.h>
#include <genrt/raw.h>

#if defined(CHILD_MAX) || defined(PIPE_BUF) || defined(PASS_MAX) || defined(_POSIX_VERSION)
#error "unexpected implementation guarantees from the generic sysroot"
#endif

#define CHECK(expr) do { if (!(expr)) return __LINE__; } while (0)

int *test_errno(void) {
    static int value;
    return &value;
}

long genrt_syscall1(long nr, long key) {
    if (nr != SYS_SYSCONF) return -GENRT_ENOSYS;
    return key == 1 ? 4 : key == 2 ? 3 : -GENRT_EINVAL;
}

long genrt_syscall3(long nr, long kind, long target, long key) {
    if (nr != SYS_PATHCONF) return -GENRT_ENOSYS;
    if (!kind && !strcmp((const char *)target, "/mnt") && key == 1) return 14;
    if (kind == 1 && target == 7 && key == 2) return 1025;
    return -GENRT_ENAMETOOLONG;
}

int main(void) {
    CHECK(sysconf(_SC_ARG_MAX) == GENRT_ARG_MAX && ARG_MAX == GENRT_ARG_MAX);
    CHECK(sysconf(_SC_OPEN_MAX) == GENRT_OPEN_MAX && OPEN_MAX == GENRT_OPEN_MAX);
    CHECK(sysconf(_SC_HOST_NAME_MAX) == GENRT_UTSNAME_LEN);
    CHECK(sysconf(_SC_PAGESIZE) == GENRT_PAGE_SIZE && _SC_PAGESIZE == _SC_PAGE_SIZE);
    CHECK(NAME_MAX == GENRT_NAME_MAX && PATH_MAX == GENRT_PATH_MAX + 1);
    CHECK(sysconf(_SC_NPROCESSORS_CONF) == 4 && sysconf(_SC_NPROCESSORS_ONLN) == 3);
    CHECK(pathconf("/mnt", _PC_NAME_MAX) == 14 && fpathconf(7, _PC_PATH_MAX) == 1025);
    CHECK(pathconf("/long", _PC_PATH_MAX) == -1 && errno == ENAMETOOLONG);
    CHECK(sysconf(_SC_LOGIN_NAME_MAX) == -1 && errno == ENAMETOOLONG);
    CHECK(sysconf(-1) == -1 && errno == EINVAL);

    /* getconf first asks for the buffer size, then requests the string. */
    size_t size = confstr(_CS_PATH, NULL, 0);
    char path[sizeof("/bin")];
    CHECK(size == sizeof(path) && confstr(_CS_PATH, path, size) == size && !strcmp(path, "/bin"));
    CHECK(confstr(_CS_PATH, path, 3) == size && !strcmp(path, "/b") && path[3] == 'n');
    CHECK(confstr(_CS_PATH, path, 1) == size && path[0] == '\0');
    return 0;
}
