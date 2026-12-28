#pragma once

#include <genrt/limits.h>

struct utsname {
    char sysname[GENRT_UTSNAME_LEN + 1];
    char nodename[GENRT_UTSNAME_LEN + 1];
    char release[GENRT_UTSNAME_LEN + 1];
    char version[GENRT_UTSNAME_LEN + 1];
    char machine[GENRT_UTSNAME_LEN + 1];
};

#ifdef __cplusplus
extern "C" {
#endif
int uname(struct utsname *buf);
#ifdef __cplusplus
}
#endif
