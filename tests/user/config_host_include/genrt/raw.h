#pragma once

#define SYS_EXIT 2
#define SYS_WAITPID 7
#define SYS_CLOCK_GETTIME 14
#define SYS_CLOCK_SETTIME 51
#define SYS_SYSCONF 46
#define SYS_PATHCONF 47
#define SYS_REALPATH 49
#define SYS_ABORT 50
#define GENRT_WAIT_ABORTED (1 << 16)
long genrt_syscall0(long);
long genrt_syscall1(long, long);
long genrt_syscall2(long, long, long);
long genrt_syscall3(long, long, long, long);
