#ifndef GENRT_SYS_SYSMACROS_H
#define GENRT_SYS_SYSMACROS_H

#include <stdint.h>
#include <sys/stat.h>

/* Picolibc also provides major/minor in BSD visibility mode. */
#ifndef major
#define major(d) ((uint32_t)((dev_t)(d) >> 32))
#endif
#ifndef minor
#define minor(d) ((uint32_t)(d))
#endif
#ifndef makedev
#define makedev(ma, mi) (((dev_t)(uint32_t)(ma) << 32) | (uint32_t)(mi))
#endif

#endif
