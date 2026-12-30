#pragma once

#define SYS_UNAME 44
#define SYS_SETHOSTNAME 45
#define SYS_TTYNAME 48
long genrt_syscall1(long, long);
long genrt_syscall2(long, long, long);
long genrt_syscall3(long, long, long, long);
