#include <unistd.h>

int main(void) {
    // Fault teardown must reclaim the live heap along with the ELF and stack.
    if (sbrk(4097) == (void *)-1) return 1;
    volatile unsigned long *null_ptr = (volatile unsigned long *)0;
    return (int)*null_ptr;
}
