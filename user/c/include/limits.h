#pragma once

#include_next <limits.h>
#include <genrt/limits.h>

#ifndef HOST_NAME_MAX
#define HOST_NAME_MAX GENRT_UTSNAME_LEN
#endif
