#include <limits.h>
#include <stddef.h>
#include <string.h>
#include <sys/utsname.h>
#include <unistd.h>
#include <genrt/account.h>
#include <genrt/limits.h>
#include <genrt/raw.h>

#include "abi.h"

uid_t getuid(void)  { return GENRT_UID; }
uid_t geteuid(void) { return GENRT_UID; }
gid_t getgid(void)  { return GENRT_GID; }
gid_t getegid(void) { return GENRT_GID; }

_Static_assert(HOST_NAME_MAX == GENRT_UTSNAME_LEN, "hostname limit");
_Static_assert(sizeof(struct utsname) == 325
               && offsetof(struct utsname, sysname) == 0
               && offsetof(struct utsname, nodename) == 65
               && offsetof(struct utsname, release) == 130
               && offsetof(struct utsname, version) == 195
               && offsetof(struct utsname, machine) == 260, "uname ABI");

int uname(struct utsname *buf) {
    return (int)genrt_result(genrt_syscall1(SYS_UNAME, (long)buf));
}

int gethostname(char *name, size_t len) {
    struct utsname info;
    if (uname(&info) < 0) return -1;
    size_t bytes = strlen(info.nodename) + 1;
    if (len < bytes) {
        errno = ENAMETOOLONG;
        return -1;
    }
    memcpy(name, info.nodename, bytes);
    return 0;
}

int sethostname(const char *name, size_t len) {
    return (int)genrt_result(genrt_syscall2(SYS_SETHOSTNAME, (long)name, (long)len));
}

int isatty(int fd) {
    return genrt_result(genrt_syscall3(SYS_TTYNAME, fd, 0, 0)) >= 0;
}

int ttyname_r(int fd, char *buf, size_t len) {
    long bytes = genrt_syscall3(SYS_TTYNAME, fd, (long)buf, (long)len);
    if (bytes < 0) return genrt_errno((int)-bytes);
    /* A zero-size probe can identify a terminal but cannot return its name. */
    return (size_t)bytes > len ? ERANGE : 0;
}

char *ttyname(int fd) {
    static char name[GENRT_PATH_MAX + 1];
    int error = ttyname_r(fd, name, sizeof(name));
    if (!error) return name;
    errno = error;
    return NULL;
}
