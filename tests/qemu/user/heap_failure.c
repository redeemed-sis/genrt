#include <genrt/errno.h>

/* Link this ELF alone with --wrap=brk. Reject the CRT's first extension. */
int __wrap_brk(void *addr) {
    (void)addr;
    return -GENRT_ENOMEM;
}

int main(void) {
    return 1; /* Unreachable: the parent expects CRT exit status 125. */
}
