#include <errno.h>
#include <limits.h>
#include <string.h>
#include <sys/utsname.h>
#include <unistd.h>
#include <genrt/errno.h>
#include <genrt/raw.h>

#define CHECK(condition) do { if (!(condition)) return __LINE__; } while (0)

static char full[HOST_NAME_MAX];
static int fault;

long genrt_syscall1(long nr, long destination) {
    if (nr != SYS_UNAME) return -GENRT_ENOSYS;
    if (fault) return -GENRT_EFAULT;
    struct utsname *info = (struct utsname *)destination;
    memset(info, 0, sizeof(*info));
    memcpy(info->nodename, full, sizeof(full));
    return 0;
}

long genrt_syscall2(long nr, long name, long length) {
    if (nr != SYS_SETHOSTNAME) return -GENRT_ENOSYS;
    return name == (long)full && length == HOST_NAME_MAX ? 0 : -GENRT_EINVAL;
}

static const char console[] = "/dev/console";

long genrt_syscall3(long nr, long fd, long buf, long len) {
    if (nr != SYS_TTYNAME) return -GENRT_ENOSYS;
    if (fd < 0) return -GENRT_EBADF;
    if (fd != 7) return -GENRT_ENOTTY;
    if (len) {
        if ((size_t)len < sizeof(console)) return -GENRT_ERANGE;
        memcpy((void *)buf, console, sizeof(console));
    }
    return sizeof(console);
}

int main(void) {
    CHECK(getuid() == 0 && geteuid() == 0);
    CHECK(getgid() == 0 && getegid() == 0);
    memset(full, 'x', sizeof(full));
    char name[HOST_NAME_MAX + 1] = {0};
    CHECK(sethostname(full, sizeof(full)) == 0);
    CHECK(sethostname(full, 0) == -1 && errno == EINVAL);
    CHECK(gethostname(name, sizeof(full)) == -1 && errno == ENAMETOOLONG && !name[0]);
    CHECK(gethostname(name, sizeof(name)) == 0 && !memcmp(name, full, sizeof(full))
          && !name[HOST_NAME_MAX]);
    fault = 1;
    struct utsname info;
    CHECK(uname(&info) == -1 && errno == EFAULT);
    CHECK(gethostname(name, sizeof(name)) == -1 && errno == EFAULT);
    char buf[sizeof(console)];
    memset(buf, 'x', sizeof(buf));
    CHECK(isatty(7) == 1 && isatty(0) == 0 && errno == ENOTTY);
    CHECK(isatty(-1) == 0 && errno == EBADF);
    errno = EIO;
    CHECK(ttyname_r(0, buf, sizeof(buf)) == ENOTTY);
    CHECK(ttyname_r(-1, buf, sizeof(buf)) == EBADF);
    CHECK(ttyname_r(7, buf, 0) == ERANGE);
    CHECK(ttyname_r(7, buf, sizeof(buf) - 1) == ERANGE && buf[0] == 'x');
    CHECK(ttyname_r(7, buf, sizeof(buf)) == 0 && !memcmp(buf, console, sizeof(buf)));
    CHECK(errno == EIO);
    char *result = ttyname(7);
    CHECK(result && !strcmp(result, console));
    CHECK(!ttyname(0) && errno == ENOTTY);
    CHECK(!ttyname(-1) && errno == EBADF);
    return 0;
}
