#pragma once

#include_next <sys/stat.h>

/* Picolibc 1.8.12 declares the functions but omits their tv_nsec selectors. */
#define UTIME_NOW  1073741823L
#define UTIME_OMIT 1073741822L
