#include <stddef.h>
#include <errno.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include "../../user/c/third_party/tlsf/tlsf.h"

#define CHECK(condition) do { if (!(condition)) return __LINE__; } while (0)
enum { INITIAL = 64 * 1024 };

/* The mock kernel owns these pages. Only the allocator under test sees
 * the renamed brk/sbrk and allocation symbols, never the host runtime. */
static _Alignas(4096) unsigned char memory[1024 * 1024];
static size_t limit, committed, extensions;
static int reject_pool;
static pool_t pools[16];
static size_t pool_count;

int genrt_heap_init(void);

void *sbrk(intptr_t increment) {
    return increment ? (void *)-1 : memory + committed;
}

int brk(void *addr) {
    size_t size = (uintptr_t)addr - (uintptr_t)memory;
    if (size > limit || size % 4096) return -1;
    if (size > committed) {
        memset(memory + committed, 0, size - committed);
        ++extensions;
    }
    committed = size;
    return 0;
}

pool_t __real_tlsf_add_pool(tlsf_t, void *, size_t);
pool_t __wrap_tlsf_add_pool(tlsf_t control, void *start, size_t bytes) {
    if (reject_pool || control != memory || pool_count == 16
        || (uintptr_t)start + bytes != (uintptr_t)sbrk(0)) return NULL;
    pool_t pool = __real_tlsf_add_pool(control, start, bytes);
    if (pool) pools[pool_count++] = pool;
    return pool;
}

static int intact(void) {
    if (tlsf_check(memory)) return 0;
    for (size_t i = 0; i < pool_count; ++i) {
        if (tlsf_check_pool(pools[i])) return 0;
    }
    return 1;
}

static int aligned(void *p) {
    return p && (uintptr_t)p % _Alignof(max_align_t) == 0;
}

int main(void) {
    CHECK(!malloc(1) && !extensions); // No lazy initialization.
    CHECK(genrt_heap_init() == 125 && !committed);
    limit = INITIAL;
    reject_pool = 1;
    CHECK(genrt_heap_init() == 125 && !committed && !malloc(1));
    reject_pool = 0;
    CHECK(!genrt_heap_init() && committed == INITIAL && pool_count == 1 && intact());

    void *page = aligned_alloc(4096, 4096);
    CHECK(page && (uintptr_t)page % 4096 == 0);
    memset(page, 17, 4096);
    page = realloc(page, 5000);
    CHECK(page && ((unsigned char *)page)[4095] == 17);
    free(page);
    errno = EIO;
    page = NULL;
    CHECK(posix_memalign(&page, 3, 10) == EINVAL && !page);
    CHECK(posix_memalign(&page, 64, SIZE_MAX) == ENOMEM && !page && errno == EIO);
    CHECK(!posix_memalign(&page, 64, 97) && page && (uintptr_t)page % 64 == 0);
    free(page);
    CHECK(!malloc(SIZE_MAX) && errno == ENOMEM && intact());
    free(NULL);
    CHECK(!malloc(0) && !calloc(0, 1) && !calloc(1, 0) && !realloc(NULL, 0));
    CHECK(!calloc(SIZE_MAX / 2 + 2, 2) && !malloc(SIZE_MAX));
    // Neither half nor the free tail can serve 32 KiB alone.
    void *a = malloc(20000), *b = malloc(20000);
    CHECK(aligned(a) && aligned(b));
    free(a);
    CHECK(!malloc(32768));
    free(b);
    a = malloc(32768);
    CHECK(aligned(a) && intact());
    free(a);

    for (size_t n = 1; n <= 2048; ++n) {
        unsigned char *p = realloc(NULL, n);
        CHECK(aligned(p));
        memset(p, 0xa5, n);
        CHECK(realloc(p, n + 96) == p && p[n - 1] == 0xa5);
        CHECK(realloc(p, n) == p && p[n - 1] == 0xa5);
        free(p);
        p = calloc(n, 1);
        CHECK(aligned(p));
        for (size_t i = 0; i < n; ++i) CHECK(!p[i]);
        CHECK(!realloc(p, 0));
    }
    CHECK(intact() && committed == INITIAL);

    unsigned char *p = malloc(4097);
    CHECK(aligned(p));
    memset(p, 17, 4097);
    CHECK(!realloc(p, SIZE_MAX) && !realloc(p, INITIAL) && intact());
    limit = sizeof(memory);
    reject_pool = 1;
    size_t before = extensions;
    CHECK(!realloc(p, INITIAL) && extensions == before + 1);
    CHECK(committed == INITIAL && pool_count == 1 && intact());
    reject_pool = 0;
    // Just beyond a TLSF class boundary; page rounding alone is insufficient.
    p = realloc(p, 256 * 1024 + 1);
    CHECK(aligned(p) && pool_count == 2 && intact());
    for (size_t i = 0; i < 4097; ++i) CHECK(p[i] == 17);
    void *other = malloc(100000);
    CHECK(aligned(other) && pool_count == 3 && intact());
    CHECK(!realloc(p, limit) && p[4096] == 17);
    free(other);
    free(p);
    before = committed;
    p = malloc(256 * 1024);
    CHECK(aligned(p) && committed == before);
    free(p);
    CHECK(intact());
    return 0;
}
