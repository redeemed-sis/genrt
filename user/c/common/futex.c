#include <genrt/futex.h>
#include <genrt/raw.h>
#include "abi.h"

_Static_assert(sizeof(_Atomic uint32_t) == 4 && _Alignof(_Atomic uint32_t) == 4,
               "shared wait word ABI");

int futex_wait(const _Atomic uint32_t *word, uint32_t expected,
               const struct timespec *deadline) {
    return genrt_result(genrt_syscall3(SYS_FUTEX_WAIT, (long)word, expected, (long)deadline));
}

int futex_wake(const _Atomic uint32_t *word, uint32_t count) {
    return genrt_result(genrt_syscall2(SYS_FUTEX_WAKE, (long)word, count));
}
