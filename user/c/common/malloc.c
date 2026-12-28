#include <errno.h>
#include <genrt/limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include "../third_party/tlsf/tlsf.h"

enum {
    PAGE_BYTES = GENRT_PAGE_SIZE,
    INITIAL_BYTES = 64 * 1024,
    MIN_GROWTH = 16 * 1024,
    INIT_FAILURE = 125,
    ALIGNMENT = _Alignof(max_align_t),
    HEADER = sizeof(size_t),
};

_Static_assert(sizeof(void *) == 8 && sizeof(long) == 8 && HEADER == 8, "LP64");
_Static_assert(ALIGNMENT == 16, "AArch64 C alignment");
_Static_assert(INITIAL_BYTES % PAGE_BYTES == 0 && MIN_GROWTH % PAGE_BYTES == 0,
               "all extensions must preserve page alignment");

/* TLSF control and all pools live below the break. fork copies this pointer
 * unchanged together with the process image at the same virtual addresses. */
static tlsf_t heap;

static size_t round_up(size_t size, size_t alignment) {
    return (size + alignment - 1) & ~(alignment - 1);
}

/* The first payload starts one size word into a pool. Each split advances
 * by one size word plus the adjusted payload. Align BOTH distances, including
 * for realloc, so that no split or coalescing can lose ABI alignment. */
static size_t aligned_payload(size_t bytes) {
    return round_up(bytes + HEADER, ALIGNMENT) - HEADER;
}

static void *extend(size_t bytes) {
    void *base = sbrk(0);
    uintptr_t start = (uintptr_t)base;
    if (base == (void *)-1 || start % PAGE_BYTES || bytes > UINTPTR_MAX - start
        || brk((void *)(start + bytes)) != 0) return NULL;
    return base;
}

/* Called exactly once by crt0, never on a fork return. */
int genrt_heap_init(void) {
    size_t offset = aligned_payload(tlsf_size());
    if (tlsf_alloc_overhead() != HEADER || tlsf_align_size() != HEADER
        || aligned_payload(tlsf_block_size_min()) != tlsf_block_size_min()
        || offset >= INITIAL_BYTES) return INIT_FAILURE;

    unsigned char *base = extend(INITIAL_BYTES);
    if (!base) return INIT_FAILURE;
    tlsf_t control = tlsf_create(base);
    if (!control || !tlsf_add_pool(control, base + offset, INITIAL_BYTES - offset)) {
        brk(base);
        return INIT_FAILURE;
    }
    heap = control;
    return 0;
}

static void *allocate(void *ptr, size_t size, size_t alignment) {
    /* TLSF's LP64 block limit is exclusive (2^32). Check before rounding:
     * a zero adjusted size is not a valid nonzero realloc request. */
    if (!heap || !size || size > tlsf_block_size_max() - HEADER) return NULL;
    size_t payload = aligned_payload(size);
    size_t search = payload;
    if (alignment > ALIGNMENT) {
        /* Match tlsf_memalign's leading-block allowance and class rounding. */
        if (alignment >= tlsf_block_size_max()) return NULL;
        search = round_up(payload + alignment + tlsf_block_size_min() + HEADER, alignment);
        if (search >= tlsf_block_size_max()) return NULL;
    }
    void *result = alignment > ALIGNMENT ? tlsf_memalign(heap, alignment, payload)
                                         : tlsf_realloc(heap, ptr, payload);
    if (result) return result;

    /* One independent pool and one retry. A fresh block must reach TLSF's
     * search class, not merely contain the requested number of bytes. */
    size_t needed = tlsf_pool_size_for(search);
    if (!needed) return NULL;
    size_t offset = aligned_payload(0);
    size_t bytes = round_up(offset + needed, PAGE_BYTES);
    if (bytes < MIN_GROWTH) bytes = MIN_GROWTH;
    unsigned char *base = extend(bytes);
    if (!base) return NULL;
    pool_t pool = tlsf_add_pool(heap, base + offset, bytes - offset);
    if (pool) {
        result = alignment > ALIGNMENT ? tlsf_memalign(heap, alignment, payload)
                                       : tlsf_realloc(heap, ptr, payload);
        if (result) return result;
        tlsf_remove_pool(heap, pool);
    }
    brk(base);
    return NULL;
}

void *malloc(size_t size) {
    void *ptr = allocate(NULL, size, ALIGNMENT);
    if (!ptr && size) errno = ENOMEM;
    return ptr;
}

void *calloc(size_t count, size_t size) {
    size_t bytes;
    if (__builtin_mul_overflow(count, size, &bytes)) {
        errno = ENOMEM;
        return NULL;
    }
    void *ptr = malloc(bytes);
    if (ptr) memset(ptr, 0, bytes);
    return ptr;
}

void *realloc(void *ptr, size_t size) {
    if (!size) {
        free(ptr);
        return NULL;
    }
    void *result = allocate(ptr, size, ALIGNMENT);
    if (!result) errno = ENOMEM;
    return result;
}

void free(void *ptr) {
    if (ptr) tlsf_free(heap, ptr);
}

void *memalign(size_t alignment, size_t size) {
    if (!alignment || (alignment & (alignment - 1))) {
        errno = EINVAL;
        return NULL;
    }
    void *p = allocate(NULL, size, alignment);
    if (!p && size) errno = ENOMEM;
    return p;
}

void *aligned_alloc(size_t alignment, size_t size) {
    if (!alignment || size % alignment) {
        errno = EINVAL;
        return NULL;
    }
    return memalign(alignment, size);
}

int posix_memalign(void **out, size_t alignment, size_t size) {
    if (alignment < sizeof(void *) || (alignment & (alignment - 1))) return EINVAL;
    int saved = errno;
    void *p = allocate(NULL, size, alignment);
    errno = saved;
    if (!p && size) return ENOMEM;
    *out = p;
    return 0;
}
