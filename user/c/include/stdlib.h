#pragma once

#include <stddef.h>

/* Zero sizes and allocation failures return NULL, without setting errno.
 * The runtime owns the program break. Growth may enter the kernel. */
void *malloc(size_t size);
void *calloc(size_t count, size_t size);
/* NULL acts like malloc; zero frees ptr. Failure otherwise preserves ptr. */
void *realloc(void *ptr, size_t size);
void free(void *ptr);
