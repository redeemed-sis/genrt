# Freestanding support library

This directory owns the generic implementation shared by production programs,
examples, and QEMU userspace tests. Public headers live in `../include/`.
`write.c` implements the public `write()` wrapper through the architecture's
`syscall.h`, selected by the build include path. The code here contains no
AArch64 registers or inline assembly. xtask compiles a static archive and links
it into every userspace ELF. CRT0 initializes the allocator; no dynamic
loader is needed.

The shared include directory also owns the public `sched.h`, `time.h`,
`unistd.h`, and `sys/reboot.h` interfaces. `unistd.h` contains declarations
only and uses scalar types from `sys/types.h`, so formatted output does not
pull syscall assembly into its translation unit. `common/unistd.c` implements
the `sleep`/`usleep` conversions through the time API and
[`brk`/`sbrk`](../aarch64/README.md#process-heap) through `sys_brk`.
`sbrk` checks signed increments without negating `INTPTR_MIN` and sends an
absolute address to the kernel. It returns the previous break or `(void *)-1`
without setting errno. Other syscall
wrappers use `syscall.h` from the architecture include directory, rather than
containing register or instruction details themselves.

`<unistd.h>` defines `STDIN_FILENO`, `STDOUT_FILENO`, and `STDERR_FILENO`
for standard descriptors 0, 1, and 2. Use these names in descriptor-based I/O.

## Dynamic allocation

[`<stdlib.h>`](../include/stdlib.h) provides `malloc`, `calloc`, `realloc`
and `free`. Allocations are aligned to 16 bytes (`max_align_t` on AArch64).
Zero-size and failed requests return NULL without setting errno. `free(NULL)`
does nothing. `calloc` rejects multiplication overflow and clears all requested
bytes. `realloc(NULL, n)` acts like `malloc(n)`; `realloc(p, 0)` frees `p`.
Otherwise resizing preserves the common prefix and leaves the original
allocation valid on failure.

Before `main`, [genrt_heap_init](malloc.c) acquires exactly 64 KiB (16 pages)
through `brk`. This includes the [TLSF](../third_party/tlsf/README.md) control
structure and first pool, not 64 KiB of payload. Only the control pointer
lives in static storage. TLSF uses 8-byte size words. The adapter aligns the
first payload and rounds each block's **total** size, including its size word,
to 16 bytes. Splitting, merging and moving blocks preserve that alignment.

On a miss, the adapter adds one independent pool and retries once. It rounds
up the search class, metadata and padding to 4 KiB pages, with a 16 KiB
minimum extension. TLSF's LP64 free block size must be below 2^32 bytes
after rounding. The stack guard and available frames also constrain growth;
there is no separate total heap quota. Failed registration or retry rolls
back the extension. Free blocks coalesce within a pool only. `free` does
not shrink the break.

TLSF's in-pool lookup and free are bounded. Zeroing and copying cost time
proportional to the bytes touched. Growth can allocate frames and update page
tables; do not rely on it in hard real-time paths. Preallocate before entry.

Applications must not move the break. Fork copies the allocator and data at
the same addresses without rerunning startup. Exec creates fresh state; exit
reclaims the whole heap. The allocator assumes one thread per process;
shared-process threads would require synchronization.

## String and memory

`<string.h>` provides `strlen`, `strcmp`, `strncmp`, `strchr`, `memcpy`,
`memmove`, `memcmp`, and `memset`. `strnlen` provides bounded length scans.

- String pointers designate readable NUL-terminated strings, except that
  `strncmp` inspects at most its count. `strlen` excludes the terminator.
- Comparisons return a negative value, zero, or a positive value according to
  unsigned-byte ordering; callers must not assume the nonzero values are 1.
- `strchr` returns the first matching byte, including the terminating NUL when
  requested, or `NULL`.
- Memory operations use the supplied byte count, including embedded zeroes.
  Sources must be readable and destinations writable for that count.
- `memcpy` requires nonoverlapping ranges. `memmove` permits overlap.
  Both and `memset` return the original destination. `memcmp` compares unsigned
  bytes and does not stop at NUL.

These are ordinary C pointer contracts, not kernel usercopy operations.

## Formatting

`<stdio.h>` exposes `printf`, `dprintf`, `snprintf`, and their `va_list`
variants without `FILE` or streams. The supported conversions are `%s`, `%c`,
`%d`, `%i`, `%u`, `%x`, `%X`, `%p`, and `%%`, with decimal field width, zero
padding, and integer `l`, `ll`, and `z` length modifiers. Unsupported conversion
forms fail explicitly; floating point, locale, positional arguments, and `%n`
are not provided. Use only conversion forms documented by this header.

`snprintf(buffer, size, format, ...)` returns the required byte count excluding
NUL. If `size` is nonzero, it writes at most `size - 1` bytes and terminates
them. `buffer == NULL` is valid with `size == 0` for length-only queries.
Input and output must not overlap. Caller strings must be valid, and variadic
argument types must match their conversions. Pass untrusted text as a `%s`
argument, never as a format.

`printf` writes to descriptor 1. `dprintf` takes the descriptor explicitly.
Descriptor formatting uses fixed-size stack staging, handles short writes, and
returns the formatted byte count or a negative error. It does not promise an
atomic write for an arbitrarily long message; an error may follow a written
prefix. A zero-progress backend write fails instead of looping forever.

Errors use direct negative `GENRT_E*` constants from `<genrt/errno.h>`;
there is no global `errno`. No formatter allocates memory. Runtime work is
proportional to the supplied format and data and, for descriptor output, the
number of emitted bytes. Fixed temporary storage is not a bound on the size
of caller-provided strings.

QEMU protocol code stays outside this library. It formats a complete bounded
record, checks truncation, and writes that record separately.

## Command-line parsing

`<getopt.h>` exposes short-option parsing and the process-private globals
`optarg`, `optind`, `opterr`, and `optopt`. `optind` starts at 1. Parsing accepts
clusters such as `-ab` and required arguments specified by `:` after an option
letter. Arguments can be attached (`-n42`) or separate (`-n 42`). Parsing stops
at the first non-option, a lone `-`, or `--`; it never reorders argv.

The result is the next option character, `-1` at end, or `?` for an unknown
option or missing required argument. A leading `:` in the option specification
makes a missing argument return `:` and suppresses diagnostics. `optopt`
identifies an erroneous option; `opterr = 0` suppresses diagnostics too.
Set `optind = 1` after a completed parse to start another. Setting `optind = 0`
also resets a partially consumed option cluster. The parser is not
reentrant; fork copies its state and exec starts fresh process state.

`<genrt/parse.h>` exposes `genrt_parse_u32_decimal(text, max_value, value)` and
`genrt_parse_u64_decimal(text, max_value, value)` with matching-width arguments.
It accepts only a nonempty sequence of ASCII decimal digits, checks arithmetic
and the caller's inclusive maximum, stores the result on success, and returns
zero. Invalid input returns `-GENRT_EINVAL`; overflow or an exceeded maximum
returns `-GENRT_ERANGE`. `text` must be a readable C string and `value` a
writable result pointer. Failure leaves the result unchanged. The u32 entry
point reuses the checked u64 parser with its inclusive u32 bound.
Leading zeroes are allowed; signs, whitespace, and
suffixes are not. This explicit checked API does not pretend to implement
`strtoul` or libc errno semantics.

## Monotonic clock

`clock_gettime(CLOCK_MONOTONIC, ...)` and `clock_getres` read the architected
physical counter/frequency through `aarch64/include/genrt/counter.h`, without
SVC. They share the kernel epoch and integer rounding. No library clock state
or initialization is needed. Unsupported IDs return negative EINVAL, NULL
gettime returns EFAULT, and NULL getres succeeds. Other output pointers must
be writable C objects; a bad pointer can fault the process. Raw clock syscalls
retain kernel validation and EFAULT. Sleeps still use the syscall transport.

See [ADR-0053](../../../memory/decisions/ADR-0053-el0-monotonic-counter-fast-path.md).

## Boundaries and tests

The library has no TLS, locale, file streams or hosted startup dependency.
Formatting and parsing do not allocate. The library never links into the kernel.
Test defines, marker headers, and protocol strings are not archive inputs.

Archive members use the same profile flags as their callers: `-O0` for debug
and `-O2` for release, with freestanding, no-builtin, FP/SIMD-enabled code.

The `support-library` case in `userspace-contract` checks the public interfaces
through a statically linked child process. Host tests substitute only the write
call with the host linker's `--wrap=write` to exercise short writes, errors,
and output spanning multiple staging buffers. Test diagnostics use
`__real_write` so a simulated output failure cannot swallow its own report.
The [allocator host test](../../../tests/user/malloc.c) substitutes the break
and injects failed pool registration. The host suite also covers the portable
string, formatting, and parser modules;
QEMU contracts cover syscall-backed `write`, `sleep`, `usleep`, `brk` and `sbrk`.
Both host and QEMU support tests cover u64 limits and preserve existing u32 behavior.
Separate clock host tests substitute the counter adapter to check limits and
rounding. Guest build verification inspects the complete clock object for
counter reads, rejects SVC, and requires no undefined helper dependencies.
Existing shell, SMP, and product contracts verify migrated callers.

See [ADR-0046](../../../memory/decisions/ADR-0046-shared-freestanding-userspace-library.md)
for the durable ownership decision.
