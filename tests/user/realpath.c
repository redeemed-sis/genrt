#include <errno.h>
#include <limits.h>
#include <stdlib.h>
#include <string.h>
#include <genrt/errno.h>
#include <genrt/raw.h>

#define CHECK(expr) do { if (!(expr)) return __LINE__; } while (0)

static char storage[PATH_MAX];
static int allocations, releases, calls;

int *test_errno(void) {
    static int value;
    return &value;
}

void *test_malloc(size_t size) {
    if (size != sizeof(storage) || allocations != releases) {
        errno = ENOMEM;
        return NULL;
    }
    allocations++;
    return storage;
}

void test_free(void *ptr) {
    if (ptr != storage) __builtin_trap();
    releases++;
    errno = EIO; /* Cleanup must not hide a lookup error. */
}

long genrt_syscall3(long nr, long path, long dest, long capacity) {
    calls++;
    if (nr != SYS_REALPATH || capacity != PATH_MAX) return -GENRT_EINVAL;
    if (strcmp((const char *)path, ".")) return -GENRT_ENAMETOOLONG;
    memcpy((char *)dest, "/mnt", sizeof("/mnt"));
    return sizeof("/mnt");
}

int main(void) {
    char buf[PATH_MAX];
    CHECK(realpath(".", buf) == buf && !strcmp(buf, "/mnt"));
    CHECK(!realpath("long", buf) && errno == ENAMETOOLONG && !allocations);
    CHECK(!realpath("long", NULL) && errno == ENAMETOOLONG && releases == 1);
    char *owned = realpath(".", NULL);
    CHECK(owned == storage && !strcmp(owned, "/mnt") && releases == 1);
    CHECK(!realpath(".", NULL) && errno == ENOMEM && calls == 4);
    free(owned);
    CHECK(allocations == releases);
    return 0;
}
