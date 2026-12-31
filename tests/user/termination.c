#include <errno.h>
#include <signal.h>
#include <sys/wait.h>
#include <genrt/errno.h>
#include <genrt/raw.h>

#define CHECK(expr) do { if (!(expr)) return __LINE__; } while (0)

int *test_errno(void) {
    static int value;
    return &value;
}

long genrt_syscall0(long nr) {
    (void)nr;
    __builtin_trap(); /* Unsupported signals must not enter the kernel. */
}

long genrt_syscall1(long nr, long arg) {
    (void)nr;
    (void)arg;
    __builtin_trap();
}

static int raw_status;

long genrt_syscall3(long nr, long pid, long dest, long options) {
    if (nr != SYS_WAITPID) __builtin_trap();
    if (options) return -GENRT_ENOTSUP;
    if (dest) *(int *)dest = raw_status;
    return pid == -1 ? 12 : pid;
}

int main(void) {
    int status;
    CHECK(raise(0) == -1 && errno == EINVAL);
    CHECK(raise(SIGTERM) == -1 && errno == ENOTSUP);
    raw_status = 134 << 8;
    CHECK(waitpid(7, &status, 0) == 7 && WIFEXITED(status)
          && WEXITSTATUS(status) == 134 && !WIFSIGNALED(status));
    raw_status = 0x7f;
    CHECK(waitpid(7, &status, 0) == 7 && status == 0x7f && !WIFSTOPPED(status)
          && !WIFEXITED(status) && !WIFSIGNALED(status));
    raw_status = GENRT_WAIT_ABORTED;
    CHECK(waitpid(7, &status, 0) == 7 && WIFSIGNALED(status)
          && WTERMSIG(status) == SIGABRT && !WIFEXITED(status) && !(status & 0x80));
    CHECK(waitpid(7, 0, 0) == 7);
    CHECK(waitpid(-1, &status, 0) == 12 && WIFSIGNALED(status)
          && WTERMSIG(status) == SIGABRT);
    status = raw_status;
    CHECK(waitpid(7, &status, WNOHANG) == -1 && errno == ENOTSUP && status == raw_status);
    return 0;
}
