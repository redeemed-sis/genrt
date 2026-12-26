#include <stdlib.h>

extern char **environ;
extern void __libc_init_array(void);
extern int main(int, char **);

/* The kernel supplies argc, argv[], NULL, envp[], NULL on the entry stack. */
_Noreturn void genrt_start(int argc, char **argv) {
    environ = argv + argc + 1;
    __libc_init_array();
    exit(main(argc, argv));
}
