#pragma once

#include <stdatomic.h>
#include <stdint.h>
#include <time.h>

/* A naturally aligned MAP_SHARED word. Recheck the application predicate
 * after a notification (0) or mismatch (-1, EAGAIN). NULL waits indefinitely. */
int futex_wait(const _Atomic uint32_t *word, uint32_t expected,
               const struct timespec *deadline);

/* Publish data before waking. Returns the number notified, or -1 on error. */
int futex_wake(const _Atomic uint32_t *word, uint32_t count);
