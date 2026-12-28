#pragma once

#define SYS_SYSCONF 46
#define SYS_PATHCONF 47
long genrt_syscall1(long, long);
long genrt_syscall3(long, long, long, long);
