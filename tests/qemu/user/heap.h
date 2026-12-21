#pragma once

#include <stdint.h>
#include <unistd.h>

#define HEAP_PAGE 4096u
#define GTRT_ENOEXEC 8

static int heap_after_exec(void) {
    unsigned char *base = sbrk(0);
    // Same ELF, but the inherited non-aligned break and data must be gone.
    if (!gtrt_affinity_is_only(0, 2) || (uintptr_t)base % HEAP_PAGE
        || sbrk(1) != base || base[0] != 0) return 80;
    return 0;
}

static void heap_lifecycle(void) {
    const char *name = "userspace-heap";
    gtrt_case_start(producer, name);
    unsigned char *base = sbrk(0);
    uintptr_t start = (uintptr_t)base;
    if (!start || start % HEAP_PAGE || sys_brk(0) != (long)start
        || sys_brk(start) != (long)start || brk((void *)(start - 1)) >= 0
        || sys_brk(UINTPTR_MAX) >= 0 || sbrk(INTPTR_MIN) != (void *)-1
        || sbrk(-(intptr_t)start) != (void *)-1 || sbrk(INTPTR_MAX) != (void *)-1
        || sbrk(0) != base) gtrt_fail(producer, name, "QUERY_RANGE");

    if (sbrk(1) != base || *base != 0) gtrt_fail(producer, name, "FIRST_BYTE");
    base[0] = 42;
    const intptr_t extra = 2 * HEAP_PAGE;
    if (sbrk(extra) != base + 1 || base[extra] != 0
        || !getcwd((char *)base + HEAP_PAGE, HEAP_PAGE))
        gtrt_fail(producer, name, "GROW");
    base[extra] = 17;
    if (sbrk(-extra) != base + 1 + extra || base[0] != 42
        || getcwd((char *)base + HEAP_PAGE, HEAP_PAGE))
        gtrt_fail(producer, name, "SHRINK");
    // The unused tail is still writable at page granularity.
    base[1] = 99;
    if (sbrk(extra) != base + 1 || base[0] != 42)
        gtrt_fail(producer, name, "REGROW");
    for (intptr_t i = 1; i <= extra; ++i) {
        if (base[i]) gtrt_fail(producer, name, "STALE_BYTES");
    }
    base[extra] = 17;

    if (sched_setforkaffinity(2)) gtrt_fail(producer, name, "SET");
    pid_t child = fork();
    if (child == 0) {
        char *argv[] = {"/init", "--heap-exec", NULL};
        if (!gtrt_affinity_is_only(0, 2) || sbrk(0) != base + extra + 1
            || base[0] != 42 || base[extra] != 17) exit(81);
        base[0] = 9;
        if (sbrk(HEAP_PAGE) != base + extra + 1
            || execve("/.__genrt_test__/invalid-elf", argv, NULL) != -GTRT_ENOEXEC
            || sbrk(0) != base + extra + HEAP_PAGE + 1 || base[0] != 9) exit(82);
        execve("/init", argv, NULL);
        exit(83);
    }
    if (child < 0 || !wait_for_exit(child, 0) || sbrk(0) != base + extra + 1
        || base[0] != 42 || base[extra] != 17) gtrt_fail(producer, name, "FORK_EXEC");

    child = fork();
    if (child == 0) {
        // AArch64 RET would return normally if the heap were executable.
        *(volatile uint32_t *)base = 0xd65f03c0u;
        ((void (*)(void))base)();
        exit(85);
    }
    int status = 0;
    if (child < 0 || waitpid(child, &status, 0) != child || status != 0x7f)
        gtrt_fail(producer, name, "EXECUTABLE_HEAP");

    child = fork();
    if (child == 0) {
        volatile unsigned char *last = base + extra;
        if (*last != 17 || brk(base + 1)) exit(84);
        // The same CPU and root just cached this translation. Must fault.
        exit(*last);
    }
    status = 0;
    if (child < 0 || waitpid(child, &status, 0) != child || status != 0x7f
        || base[extra] != 17 || brk(base) || sbrk(0) != base)
        gtrt_fail(producer, name, "STALE_MAPPING");
    gtrt_pass(producer, name);
}
