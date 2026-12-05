#pragma once

#include <sys/types.h>

/* Create one directory; mode is accepted but not enforced. */
int mkdir(const char *path, mode_t mode);
