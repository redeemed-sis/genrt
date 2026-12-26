#pragma once
#include_next <time.h>

/* The host's clock_gettime declaration assumes a non-null result; genrt
 * explicitly reports EFAULT. Exercise the implementation without that attribute. */
#define clock_gettime test_clock_gettime
#define clock_getres test_clock_getres
int test_clock_gettime(clockid_t, struct timespec *);
int test_clock_getres(clockid_t, struct timespec *);
