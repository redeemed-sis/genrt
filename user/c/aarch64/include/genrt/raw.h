#pragma once

#include <stdint.h>

#define SYS_READ 0
#define SYS_WRITE 1
#define SYS_EXIT 2
#define SYS_CLOSE 4
#define SYS_FORK 5
#define SYS_EXECVE 6
/* Signed child PID (-1 for any), optional status address, zero options.
 * Returns the actual PID consumed, never the selector. */
#define SYS_WAITPID 7
#define SYS_GETDENTS64 8
#define SYS_CHDIR 9
#define SYS_GETCWD 10
#define SYS_SCHED_SETFORKAFFINITY 11
#define SYS_SCHED_GETAFFINITY 12
#define SYS_REBOOT 13
/* Clock IDs and TIMER_ABSTIME use Picolibc <time.h> values directly. */
#define SYS_CLOCK_GETTIME 14
#define SYS_CLOCK_GETRES 15
#define SYS_CLOCK_NANOSLEEP 16
#define SYS_PROFILE_CONTROL 17
#define SYS_PROFILE_READ 18
#define SYS_FSYNC 20
#define SYS_DUP 21
#define SYS_DUP2 22
#define SYS_MOUNT 23
#define SYS_LSEEK 27
/* 28 retired: use /dev/uart0. */
#define SYS_BRK 29
#define SYS_FSTAT 30
#define SYS_FSTATAT 31
#define SYS_FACCESSAT 32
#define SYS_OPENAT 33
#define SYS_MKDIRAT 34
#define SYS_UNLINKAT 35
#define SYS_FCNTL 36
#define SYS_RENAMEAT 37
#define SYS_TRUNCATE 38
#define SYS_FTRUNCATE 39
#define SYS_SYNC 40
#define SYS_UMOUNT 41
#define SYS_POLL 42 /* struct pollfd * (8-byte entries), nfds, sign-extended int ms */
#define SYS_UMASK 43 /* x0: new mask, returns the previous nine permission bits */
#define SYS_UNAME 44 /* x0: writable struct utsname */
#define SYS_SETHOSTNAME 45 /* x0: bytes, x1: length excluding NUL */
#define SYS_SYSCONF 46 /* x0: runtime system selector */
#define SYS_PATHCONF 47 /* x0: source kind, x1: path pointer or fd, x2: selector */
/* fd, buffer, capacity (zero probes only); returns bytes including NUL. */
#define SYS_TTYNAME 48
/* Existing path, output buffer, capacity; returns bytes including NUL. */
#define SYS_REALPATH 49
/* No arguments. Aborts the calling process and never returns. */
#define SYS_ABORT 50
/* Only CLOCK_REALTIME is adjustable. x1 points to a timespec. */
#define SYS_CLOCK_SETTIME 51
/* dirfd, path, mode or times[2], flags; FCHOWNAT takes uid, gid before flags. */
#define SYS_FCHMODAT 52
#define SYS_FCHOWNAT 53
#define SYS_UTIMENSAT 54
#define SYS_SYMLINKAT 55
#define SYS_READLINKAT 56
#define SYS_MKNODAT 57
#define SYS_MMAP 58
#define SYS_MUNMAP 59
/* Aligned shared word, expected u32, absolute CLOCK_MONOTONIC timespec or NULL. */
#define SYS_FUTEX_WAIT 60
/* Same shared word, maximum number of successful notifications (u32). */
#define SYS_FUTEX_WAKE 61
/* Explicit descriptor target: fd in x0, NULL path, no other flags. */
#define GENRT_AT_FD 0x1000

/* SYS_WAITPID result word, distinct from all exit codes and faults. */
#define GENRT_WAIT_ABORTED (1 << 16)

#define GENRT_F_GETFD 1
#define GENRT_F_SETFD 2
#define GENRT_F_GETFL 3
#define GENRT_F_SETFL 4
#define GENRT_FD_CLOEXEC 1
#define GENRT_AT_REMOVEDIR 0x200

#define GENRT_AT_FDCWD (-100L)
#define GENRT_AT_SHM (-101L)
#define GENRT_AT_SYMLINK_NOFOLLOW 0x100
#define GENRT_AT_EACCESS 0x200

static inline long genrt_syscall0(long nr) {
    register long x0 __asm__("x0");
    register long x8 __asm__("x8") = nr;

    __asm__ volatile("svc #0" : "=r"(x0) : "r"(x8) : "memory");
    return x0;
}

static inline long genrt_syscall1(long nr, long a0) {
    register long x0 __asm__("x0") = a0;
    register long x8 __asm__("x8") = nr;

    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8) : "memory");
    return x0;
}

static inline long genrt_syscall2(long nr, long a0, long a1) {
    register long x0 __asm__("x0") = a0;
    register long x1 __asm__("x1") = a1;
    register long x8 __asm__("x8") = nr;

    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x1), "r"(x8) : "memory");
    return x0;
}

static inline long genrt_syscall3(long nr, long a0, long a1, long a2) {
    register long x0 __asm__("x0") = a0;
    register long x1 __asm__("x1") = a1;
    register long x2 __asm__("x2") = a2;
    register long x8 __asm__("x8") = nr;

    __asm__ volatile("svc #0"
                     : "+r"(x0)
                     : "r"(x1), "r"(x2), "r"(x8)
                     : "memory");
    return x0;
}

static inline long genrt_syscall4(long nr, long a0, long a1, long a2,
                                  long a3) {
    register long x0 __asm__("x0") = a0;
    register long x1 __asm__("x1") = a1;
    register long x2 __asm__("x2") = a2;
    register long x3 __asm__("x3") = a3;
    register long x8 __asm__("x8") = nr;

    __asm__ volatile("svc #0"
                     : "+r"(x0)
                     : "r"(x1), "r"(x2), "r"(x3), "r"(x8)
                     : "memory");
    return x0;
}

static inline long genrt_syscall5(long nr, long a0, long a1, long a2,
                                  long a3, long a4) {
    register long x0 __asm__("x0") = a0;
    register long x1 __asm__("x1") = a1;
    register long x2 __asm__("x2") = a2;
    register long x3 __asm__("x3") = a3;
    register long x4 __asm__("x4") = a4;
    register long x8 __asm__("x8") = nr;
    __asm__ volatile("svc #0" : "+r"(x0)
                     : "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x8)
                     : "memory");
    return x0;
}

static inline long genrt_syscall6(long nr, long a0, long a1, long a2,
                                  long a3, long a4, long a5) {
    register long x0 __asm__("x0") = a0;
    register long x1 __asm__("x1") = a1;
    register long x2 __asm__("x2") = a2;
    register long x3 __asm__("x3") = a3;
    register long x4 __asm__("x4") = a4;
    register long x5 __asm__("x5") = a5;
    register long x8 __asm__("x8") = nr;
    __asm__ volatile("svc #0" : "+r"(x0)
                     : "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5), "r"(x8)
                     : "memory");
    return x0;
}

/* Zero queries the break. Failure returns negative errno, not the old break. */
static inline long sys_brk(uintptr_t requested_break) {
    return genrt_syscall1(SYS_BRK, (long)requested_break);
}
