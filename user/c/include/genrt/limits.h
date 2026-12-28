#pragma once

/* VFS limits in bytes, excluding the terminating NUL. */
#define GENRT_PATH_MAX 4096
#define GENRT_NAME_MAX 255

/* System identity fields, excluding the terminating NUL. */
#define GENRT_UTSNAME_LEN 64

/* Separate working stack and exec argument block (including both vectors). */
#define GENRT_USER_STACK_BYTES (64u * 1024u)
#define GENRT_ARG_MAX (64u * 1024u)
