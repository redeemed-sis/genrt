#pragma once

#include <genrt/errno.h>
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define HEAP_PAGE GENRT_PAGE_SIZE
extern unsigned char __image_end[];

static int aligned(void *ptr) {
    return ptr && (uintptr_t)ptr % _Alignof(max_align_t) == 0;
}

static int allocator_ready(int argc, char **argv) {
    // First action in main, including every exec on a secondary CPU.
    uintptr_t end = (uintptr_t)__image_end + 64 * 1024;
    if ((uintptr_t)sbrk(0) != end || (uintptr_t)argv % 16 != 8 || argv[argc]) return 0;
    void *first = malloc(1);
    if (!aligned(first) || (uintptr_t)first < (uintptr_t)__image_end
        || (uintptr_t)first >= end || (uintptr_t)sbrk(0) != end) return 0;
    free(first);
    return 1;
}

static int heap_after_exec(void) {
    unsigned char *base = sbrk(0);
    // Same ELF, but the inherited non-aligned break and data must be gone.
    if (!gtrt_affinity_is_only(0, 2) || (uintptr_t)base % HEAP_PAGE
        || sbrk(1) != base || base[0] != 0 || brk(base)) return 80;
    return 0;
}

static void heap_lifecycle(void) {
    const char *name = "userspace-heap";
    gtrt_case_start(producer, name);
    // Exercise raw VM semantics only above TLSF's pools; restore the break
    // before allocating again. The lower bound is the end of the ELF.
    unsigned char *base = sbrk(0);
    uintptr_t start = (uintptr_t)base;
    if (!start || start % HEAP_PAGE || sys_brk(0) != (long)start
        || sys_brk(start) != (long)start || brk((void *)((uintptr_t)__image_end - 1)) >= 0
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
            || !(execve("/.__genrt_test__/invalid-elf", argv, NULL) == -1 && errno == ENOEXEC)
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

static void allocator_lifecycle(void) {
    const char *name = "userspace-allocator";
    gtrt_case_start(producer, name);
    void *initial = sbrk(0);
    if (!gtrt_affinity_is_only(0, 0) || malloc(0) || calloc(SIZE_MAX, 2))
        gtrt_fail(producer, name, "INITIAL");

    unsigned char *blocks[32];
    for (size_t i = 0; i < 32; ++i) {
        blocks[i] = calloc(1, 257 + i);
        if (!aligned(blocks[i])) gtrt_fail(producer, name, "ALIGNMENT");
        for (size_t n = 0; n < 257 + i; ++n) {
            if (blocks[i][n]) gtrt_fail(producer, name, "CALLOC");
            blocks[i][n] = (unsigned char)i;
        }
    }
    for (size_t i = 0; i < 32; i += 2) free(blocks[i]);
    for (size_t i = 0; i < 128; ++i) {
        void *p = malloc(1 + i);
        if (!aligned(p)) gtrt_fail(producer, name, "REUSE");
        free(p);
    }
    if (sbrk(0) != initial) gtrt_fail(producer, name, "FRAGMENTATION");

    const size_t large = 96 * 1024 + 17;
    unsigned char *p = realloc(blocks[1], large);
    if (!aligned(p) || (uintptr_t)sbrk(0) < (uintptr_t)initial + large)
        gtrt_fail(producer, name, "GROW");
    for (size_t n = 0; n < 258; ++n) {
        if (p[n] != 1) gtrt_fail(producer, name, "COPY");
    }
    memset(p, 42, large);
    void *grown = sbrk(0);
    // Larger than QEMU RAM but representable by TLSF: exercise kernel rollback.
    if (realloc(p, 1024u * 1024 * 1024) || sbrk(0) != grown || p[large - 1] != 42)
        gtrt_fail(producer, name, "OOM");

    if (sched_setforkaffinity(2)) gtrt_fail(producer, name, "SET");
    pid_t child = fork();
    if (child == 0) {
        if (!gtrt_affinity_is_only(0, 2) || sbrk(0) != grown
            || p[0] != 42 || p[large - 1] != 42) exit(86);
        p[0] = 9;
        free(p);
        free(blocks[3]);
        unsigned char *more = calloc(2, large);
        if (!aligned(more) || more[large] || sbrk(0) == grown) exit(87);
        more[large] = 9;
        char *argv[] = {"/init", "--heap-exec", NULL};
        execve("/init", argv, NULL);
        exit(88);
    }
    if (child < 0 || !wait_for_exit(child, 0) || sbrk(0) != grown || p[0] != 42)
        gtrt_fail(producer, name, "FORK_EXEC");
    free(p);
    for (size_t i = 3; i < 32; i += 2) {
        if (blocks[i][256 + i] != i) gtrt_fail(producer, name, "ISOLATION");
        free(blocks[i]);
    }

    child = fork();
    if (child == 0) {
        char *argv[] = {"heap-failure", NULL};
        execve("/.__genrt_test__/bin/heap-failure", argv, NULL);
        exit(89);
    }
    if (child < 0 || !wait_for_exit(child, 125))
        gtrt_fail(producer, name, "STARTUP_FAILURE");
    gtrt_pass(producer, name);
}
