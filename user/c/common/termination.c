#include <signal.h>
#include <sys/wait.h>
#include <unistd.h>
#include <genrt/raw.h>
#include "abi.h"

_Noreturn void _exit(int status) {
    genrt_syscall1(SYS_EXIT, status);
    __builtin_unreachable();
}

/* Picolibc's abort() calls raise(SIGABRT) directly, without exit handlers. */
int raise(int sig) {
    if (sig != SIGABRT) {
        errno = sig <= 0 || sig >= NSIG ? EINVAL : ENOTSUP;
        return -1;
    }
    genrt_syscall0(SYS_ABORT);
    __builtin_unreachable();
}

pid_t waitpid(pid_t pid, int *status, int options) {
    /* Pass the original pointer: the kernel validates it before claiming
     * the child. Existing exit and fault words need no conversion. */
    pid_t child = genrt_result(genrt_syscall3(SYS_WAITPID, pid, (long)status, options));
    if (child > 0 && status && *status == GENRT_WAIT_ABORTED)
        *status = __W_EXITCODE(0, SIGABRT);
    return child;
}
