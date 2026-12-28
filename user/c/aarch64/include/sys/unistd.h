#pragma once

#include_next <sys/unistd.h>

/* The libc version does not imply full OS conformance. */
#undef _POSIX_VERSION

/* Extensions after Picolibc 1.8.12's last public selector (137). */
#if __GNU_VISIBLE
#define _SC_NPROCESSORS_CONF 138
#define _SC_NPROCESSORS_ONLN 139
#endif
