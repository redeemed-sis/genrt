#pragma once

#include_next <sys/syslimits.h>
#include <genrt/limits.h>

#if __POSIX_VISIBLE
/* Neither the generic process/terminal limits nor the optional services
 * they describe are guaranteed by genrt. Keep the _POSIX_* minima. */
#undef CHILD_MAX
#undef IOV_MAX
#undef PASS_MAX
#undef LINK_MAX
#undef MAX_CANON
#undef MAX_INPUT
#undef PIPE_BUF

#undef ARG_MAX
#undef OPEN_MAX
#undef NAME_MAX
#undef PATH_MAX
#define ARG_MAX GENRT_ARG_MAX
#define OPEN_MAX GENRT_OPEN_MAX
#define NAME_MAX GENRT_NAME_MAX
#define PATH_MAX (GENRT_PATH_MAX + 1)
#endif
