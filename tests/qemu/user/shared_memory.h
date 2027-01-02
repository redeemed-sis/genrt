#pragma once

#include <genrt/futex.h>
#include <stdatomic.h>
#include <sys/mman.h>
#include <sys/mount.h>

#define SHM_PAGE GENRT_PAGE_SIZE
#define SHM_RW (PROT_READ | PROT_WRITE)
#define SHM_NAME "/exchange"
#define SHM_BASE ((void *)0x5000000000UL)
#define SHM_OTHER ((void *)0x6000000000UL)

#define SHM_CHECK(expr) do { \
    if (!(expr)) { \
        char detail[48]; \
        snprintf(detail, sizeof(detail), "LINE_%d_ERRNO_%d", __LINE__, errno); \
        gtrt_fail(producer, subject, detail); \
    } \
} while (0)

static void anonymous_memory(void) {
    const char *subject = "anonymous-memory";
    gtrt_case_start(producer, subject);
    SHM_CHECK(shm_open("/absent", O_RDWR | O_CREAT, 0600) == -1 && errno == ENOENT);
    unsigned char *heap = sbrk(0);
    unsigned char *shared = mmap(heap, 3 * SHM_PAGE, SHM_RW, MAP_SHARED | MAP_ANON, -1, 0);
    SHM_CHECK(shared == heap && !shared[0] && !shared[3 * SHM_PAGE - 1]
          && brk(heap + 1) == -1 && sbrk(0) == heap);
    shared[0] = 9;
    shared[2 * SHM_PAGE] = 10;
    SHM_CHECK(!munmap(shared + SHM_PAGE, 1));
    unsigned char *copy = mmap(shared + SHM_PAGE, 1, SHM_RW, MAP_PRIVATE | MAP_ANON, -1, 0);
    SHM_CHECK(copy == shared + SHM_PAGE && *copy == 0);
    *copy = 17;
    SHM_CHECK(!sched_setforkaffinity(2));
    pid_t pid = fork();
    if (!pid) {
        if (*copy != 17 || *shared != 9 || shared[2 * SHM_PAGE] != 10) _exit(1);
        *copy = 72;
        *shared = 73;
        shared[2 * SHM_PAGE] = 74;
        char *argv[] = {"missing", NULL};
        if (execve("/missing", argv, NULL) != -1 || *copy != 72 || *shared != 73) _exit(2);
        _exit(0);
    }
    SHM_CHECK(pid > 0 && wait_for_exit(pid, 0) && *copy == 17 && *shared == 73
          && shared[2 * SHM_PAGE] == 74);
    SHM_CHECK(!munmap(shared, SHM_PAGE * 3) && !brk(heap + 1) && !brk(heap));

    unsigned char *ro = mmap(NULL, 1, PROT_READ, MAP_PRIVATE | MAP_ANON, -1, 0);
    SHM_CHECK(ro != MAP_FAILED && *ro == 0);
    for (int unmapped = 0; unmapped <= 1; ++unmapped) {
        pid = fork();
        if (!pid) {
            if (unmapped) {
                if (munmap(ro, 1)) _exit(1);
                _exit(*(volatile unsigned char *)ro);
            }
            *(volatile unsigned char *)ro = 1;
            _exit(2);
        }
        int status = 0;
        SHM_CHECK(pid > 0 && waitpid(pid, &status, 0) == pid && status == 0x7f);
    }
    SHM_CHECK(!munmap(ro, 1) && mmap(NULL, 0, PROT_READ, MAP_PRIVATE | MAP_ANON, -1, 0)
          == MAP_FAILED && errno == EINVAL);
    gtrt_pass(producer, subject);
}

/* Use one absolute deadline through notifications and registration races. */
static int await_word(_Atomic unsigned *word, unsigned value) {
    struct timespec deadline;
    if (clock_gettime(CLOCK_MONOTONIC, &deadline)) return 0;
    deadline.tv_sec += 3;
    for (;;) {
        unsigned seen = atomic_load_explicit(word, memory_order_acquire);
        if (seen == value) return 1;
        if (futex_wait(word, seen, &deadline) && errno != EAGAIN) return 0;
    }
}

static int publish_word(_Atomic unsigned *word, unsigned value) {
    atomic_store_explicit(word, value, memory_order_release);
    return futex_wake(word, 1) >= 0;
}

static void address_waits(void) {
    const char *subject = "address-waits";
    gtrt_case_start(producer, subject);
    _Atomic unsigned *p = mmap(NULL, SHM_PAGE, SHM_RW, MAP_SHARED | MAP_ANON, -1, 0);
    SHM_CHECK(p != MAP_FAILED);
    struct timespec deadline = {0};
    SHM_CHECK(futex_wait(p, 1, NULL) == -1 && errno == EAGAIN);
    SHM_CHECK(futex_wait(p, 0, &deadline) == -1 && errno == ETIMEDOUT);
    SHM_CHECK(futex_wake((void *)((char *)p + 1), 1) == -1 && errno == EINVAL);
    _Atomic unsigned private_word = 0;
    SHM_CHECK(futex_wait(&private_word, 0, NULL) == -1 && errno == EFAULT);
    SHM_CHECK(!clock_gettime(CLOCK_MONOTONIC, &deadline));
    deadline = timespec_add_ns(deadline, 20000000);
    SHM_CHECK(futex_wait(p, 0, &deadline) == -1 && errno == ETIMEDOUT);
    SHM_CHECK(!futex_wake(p, UINT32_MAX));
    SHM_CHECK(!munmap(p, SHM_PAGE) && futex_wake(p, 1) == -1 && errno == EFAULT);
    gtrt_pass(producer, subject);
}

static int shm_creator(void) {
    umask(0027);
    int fd = shm_open(SHM_NAME, O_CREAT | O_EXCL | O_RDWR, 0666);
    if (fd < 0 || ftruncate(fd, 2 * SHM_PAGE)) return 1;
    _Atomic unsigned *p = mmap(SHM_BASE, SHM_PAGE, SHM_RW, MAP_SHARED, fd, SHM_PAGE);
    if (p != SHM_BASE || close(fd)) return 2;
    if (!publish_word(p, 1) || !await_word(p, 2) || ((char *)p)[16] != 'A') return 3;
    ((char *)p)[17] = 'B';
    /* Race notifications against registration on the peer's other VA. */
    for (unsigned i = 3; i < 131; i += 2)
        if (!publish_word(p, i) || !await_word(p, i + 1)) return 4;
    return 0;
}

static int shm_exec(void) {
    if (fcntl(8, F_GETFD) != -1 || errno != EBADF || fcntl(9, F_GETFD) != 0) return 1;
    char *p = mmap(SHM_OTHER, SHM_PAGE, PROT_READ, MAP_SHARED, 9, SHM_PAGE);
    return p == SHM_OTHER && p[17] == 'B' ? 0 : 2;
}

static void named_memory(void) {
    const char *subject = "named-memory";
    gtrt_case_start(producer, subject);
    struct stat st, tmp;
    SHM_CHECK(!stat("/tmp", &tmp) && !stat("/dev/shm", &st) && st.st_dev != tmp.st_dev);
    SHM_CHECK(shm_open("/../escape", O_CREAT | O_RDWR, 0600) < 0 && errno == EINVAL
          && shm_open("//absolute", O_RDWR, 0) < 0 && errno == EINVAL);
    if (!symlink("/tmp/redirect", "/dev/shm/link")) {
        SHM_CHECK(shm_open("/link", O_CREAT | O_RDWR, 0600) < 0 && errno == ELOOP
                  && !shm_unlink("/link") && access("/tmp/redirect", F_OK) < 0);
    } else {
        SHM_CHECK(errno == ENOTSUP);
    }
    SHM_CHECK(!sched_setforkaffinity(3));
    pid_t child = fork();
    if (!child) {
        char *argv[] = {"/init", "--shm-creator", NULL};
        execve("/init", argv, NULL);
        _exit(125);
    }
    struct timespec now, deadline;
    SHM_CHECK(child > 0 && !clock_gettime(CLOCK_MONOTONIC, &deadline));
    deadline.tv_sec += 3;
    do {
        if (!stat("/dev/shm/exchange", &st) && st.st_size == 2 * SHM_PAGE) break;
        SHM_CHECK(!clock_gettime(CLOCK_MONOTONIC, &now) && timespec_before(&now, &deadline));
    } while (1);
    SHM_CHECK((st.st_mode & 0777) == 0640);
    int fd = shm_open(SHM_NAME, O_RDWR, 0);
    SHM_CHECK(fd >= 3 && fcntl(fd, F_GETFD) == FD_CLOEXEC);
    _Atomic unsigned *p = mmap(SHM_OTHER, SHM_PAGE, SHM_RW, MAP_SHARED, fd, SHM_PAGE);
    SHM_CHECK(p == SHM_OTHER && await_word(p, 1));
    SHM_CHECK(lseek(fd, SHM_PAGE + 16, SEEK_SET) == SHM_PAGE + 16 && write(fd, "A", 1) == 1);
    SHM_CHECK(publish_word(p, 2));
    for (unsigned i = 3; i < 131; i += 2)
        SHM_CHECK(await_word(p, i) && publish_word(p, i + 1));
    char byte;
    SHM_CHECK(read(fd, &byte, 1) == 1 && byte == 'B'
          && wait_for_exit(child, 0));
    int ro = shm_open(SHM_NAME, O_RDONLY, 0);
    SHM_CHECK(ro >= 3 && mmap(NULL, 1, SHM_RW, MAP_SHARED, ro, 0) == MAP_FAILED
          && errno == EACCES);
    /* Copy from a read-only shared source into a distinct file offset. */
    const char *view = mmap(NULL, SHM_PAGE, PROT_READ, MAP_SHARED, ro, SHM_PAGE);
    SHM_CHECK(view != MAP_FAILED && !close(ro) && lseek(fd, 0, SEEK_SET) == 0
              && write(fd, view + 16, 2) == 2 && lseek(fd, 0, SEEK_SET) == 0
              && read(fd, (char *)p + 32, 2) == 2 && !memcmp((char *)p + 32, "AB", 2)
              && !munmap((void *)view, SHM_PAGE));
    SHM_CHECK(ftruncate(fd, SHM_PAGE) == -1 && errno == EBUSY);
    child = fork();
    if (!child) {
        if (dup2(fd, 8) != 8 || fcntl(8, F_SETFD, FD_CLOEXEC) || dup2(fd, 9) != 9) _exit(1);
        char *argv[] = {"/init", "--shm-exec", NULL};
        execve("/init", argv, NULL);
        _exit(125);
    }
    SHM_CHECK(child > 0 && wait_for_exit(child, 0) && !close(fd) && !shm_unlink(SHM_NAME));
    int replacement = shm_open(SHM_NAME, O_RDWR | O_CREAT | O_EXCL, 0600);
    SHM_CHECK(replacement == fd && !fstat(replacement, &st) && !st.st_size
          && !close(replacement) && !shm_unlink(SHM_NAME) && ((char *)p)[17] == 'B');
    SHM_CHECK(umount("/dev/shm") == -GENRT_EBUSY && !munmap(p, SHM_PAGE) && !umount("/dev/shm"));

    SHM_CHECK(!mount("tmpfs", "/dev/shm", "tmpfs", 0, "size=8192"));
    fd = shm_open(SHM_NAME, O_CREAT | O_RDWR, 0600);
    SHM_CHECK(fd >= 3 && !ftruncate(fd, 10 * SHM_PAGE + 1)
          && mmap(NULL, 2 * SHM_PAGE, SHM_RW, MAP_SHARED, fd, 0) == MAP_FAILED
          && errno == ENOSPC && !fstat(fd, &st) && st.st_blocks == 0);
    unsigned char *tail = mmap(NULL, 1, SHM_RW, MAP_SHARED, fd, 10 * SHM_PAGE);
    SHM_CHECK(tail != MAP_FAILED && !tail[0] && !tail[1]);
    tail[1] = 55;
    SHM_CHECK(!ftruncate(fd, 10 * SHM_PAGE + 2) && !tail[1] && !munmap(tail, 1)
          && !ftruncate(fd, 0) && !close(fd) && !shm_unlink(SHM_NAME) && !umount("/dev/shm"));
    gtrt_pass(producer, subject);
}

#undef SHM_CHECK
