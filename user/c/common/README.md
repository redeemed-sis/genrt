# Static C runtime

Every production program, example and QEMU guest links the same Picolibc
1.8.12 headers and archive. [xtask](../../../tools/xtask/src/picolibc.rs)
builds the verified [upstream source](../third_party/README.md) offline.
The portable genrt archive provides the OS adapters, startup, TLSF
and strict decimal parsers. There is no dynamic linker, semihosting, TLS
or second heap.

## Process lifetime

[CRT0](../aarch64/crt0.S) initializes TLSF or terminates with status 125.
[start.c](start.c) points `environ` at the kernel-supplied environment,
runs Picolibc's preinit and init arrays, then calls `exit(main(argc, argv))`.
The [linker](../linker.ld) keeps constructor priorities and the reverse
finalization order: exit handlers, destructors, final output flush, then
`_exit`. Calling `_exit` directly bypasses all cleanup.

Fork copies ordinary process memory, including errno, buffered bytes, exit
handlers and allocator state. Descriptors still share file positions. Flush
output before forking when needed, pass `environ` to inherit the environment
on exec, and use `_exit` on a failed child exec to avoid duplicate output.
Successful exec starts a fresh runtime; it does not flush the old one.

`/init` supplies `PATH=/bin`, `HOME=/`, `USER=root` and `LOGNAME=root`
when absent. Picolibc's `execvp` delegates the search to [execvpe](exec.c).
It uses the caller's `PATH` (default `/bin`), treats empty components as
the current directory and passes the supplied environment to the new
image. Paths containing a slash go directly to `execve`. The port also
supplies `execlp`. There is no implicit interpreter for non-ELF files.

### Abnormal termination

Picolibc's `abort()` and `raise(SIGABRT)` terminate only the calling
process. They bypass `atexit` handlers, destructors and userspace stream
flushing, even with stderr closed. Kernel descriptor cleanup still runs.
The [port](termination.c) supports no other signal action. `raise` fails
with -1 and `EINVAL` for numbers outside `1..NSIG-1`, or `ENOTSUP` for
other in-range signals. It does not install handlers or send signals to
other processes.

### Waiting for children

Picolibc implements `wait(&status)` as `waitpid(-1, &status, 0)`. It returns
the PID of one terminated direct child, blocking if necessary. Use a
positive PID for one specific child. Either call accepts `NULL` to discard
the status. A child can be collected only once across both forms.
No matching child gives `ECHILD`; process groups and nonzero options
(including `WNOHANG`) give `ENOTSUP`. On `EFAULT`, retry with valid storage.

After a successful wait, test `WIFSIGNALED(status)` before reading
`WTERMSIG(status)`. An abort reports `SIGABRT` without a core dump.
`exit(134)` is an ordinary exit; an EL0 fault retains its distinct
terminal status `0x7f` (neither exit, signal nor stop).

## Syscall adapters

Include standard headers such as `<fcntl.h>`, `<unistd.h>`,
`<sys/wait.h>` and `<time.h>`. [path.c](path.c) and [unistd.c](unistd.c)
translate public interfaces through [abi.h](abi.h) and the AArch64
[transport](../aarch64/include/genrt/raw.h). Rebuild programs with
the matching kernel after the [directory ABI change](../../../memory/decisions/ADR-0100-directory-streams.md).
Raw results use negative errno. Public failures return -1 and set errno,
except for pointer results (NULL or `(void *)-1` for sbrk),
`clock_nanosleep` and `posix_memalign` (positive error number), and
`sleep` (unslept seconds). The void sync wrapper sets errno only on
failure; see [file lifecycle](../aarch64/README.md#file-lifecycle) for
rename, truncate and sync. An unsupported open flag fails with EINVAL.
F_GETFD and F_SETFD operate on one descriptor. F_GETFL and F_SETFL operate
on its shared file status. There is no permission enforcement or general
signal delivery.

[identity.c](identity.c) implements `uname` from `<sys/utsname.h>` and
`gethostname` and `sethostname` from `<unistd.h>`. The getter reads
`uname().nodename` on each call. Provide `HOST_NAME_MAX + 1` bytes
(`<limits.h>`) to fit any name. A buffer too small for the current name
and its NUL is left unchanged; the call returns -1 with `ENAMETOOLONG`.
The setter takes an explicit byte length. See the [ABI](../aarch64/README.md#system-identity).

Genrt-specific mount, reboot, affinity and profiling APIs retain
their direct negative error convention. Use `<genrt/errno.h>` only for
these interfaces, the strict parsers and explicit raw calls.

## Account identity

`getuid()`, `geteuid()`, `getgid()` and `getegid()` in `<unistd.h>` return
zero, including after fork and exec. These are local reads of the
[fixed IDs](../../../kernel/src/config/account.rs) used by VFS, not
system calls. The name `root` grants no permission override.

Picolibc looks up users (`getpwuid`, `getpwnam` in `<pwd.h>`) and groups
(`getgrgid`, `getgrnam` in `<grp.h>`) in the read-only initramfs files
[`/etc/passwd`](../../initramfs/etc/passwd) and
[`/etc/group`](../../initramfs/etc/group). Both have one entry, `root`.
Clear `errno` before a lookup: NULL with zero means no match; NULL with
nonzero `errno` means the database could not be opened or read.
Copy any fields needed beyond the next lookup.

`getlogin()` looks up the real UID, so it returns `root` in the stock
image even if `LOGNAME` differs. It does not authenticate a user or
identify a terminal session. A custom `--initramfs-root` must provide its
own databases; missing files do not change process IDs or trigger a
fallback record.

## Canonical paths

Include `<stdlib.h>` for [`realpath(path, resolved_path)`](realpath.c)
and `<limits.h>` for `PATH_MAX`. The result is the absolute name of an
existing object, with the stored spelling even for FAT short names or
case variants. Relative paths start at cwd. The call neither changes cwd
nor needs a free file descriptor.

- Provide a buffer of at least `PATH_MAX` bytes (4097 including NUL).
  Success returns that same pointer. The C interface cannot check the
  actual size of the caller's buffer.
- Pass `NULL` for an owned result. Call `free()` on success. The adapter
  allocates once before lookup and frees its buffer on failure.

Failure returns `NULL` and sets `errno`. `missing/..` fails with `ENOENT`
and `file/..` or `file/` with `ENOTDIR` for a regular file. An empty path
or a result [hidden by a mount](../../../kernel/src/fs/README.md#canonical-paths)
also gives `ENOENT`. A denied directory search gives `EACCES`. Oversized
input, components or output give `ENAMETOOLONG`, never a truncated name.
The VFS follows symbolic links, including relative targets across mount
boundaries. It reports ELOOP after 40 expansions. Use [readlink](../aarch64/README.md#links-and-nodes)
to read the stored spelling instead of the resolved path.

## Terminal identification

Include `<unistd.h>`. These [functions](identity.c) identify the object
currently open on the descriptor, not its number or readiness:

- `isatty(fd)` returns 1 for a terminal, otherwise 0 and sets `errno`.
- `ttyname(fd)` returns a NUL-terminated name in static storage, or NULL
  and sets `errno`. Copy the name before another call.
- `ttyname_r(fd, buf, len)` returns 0 or an error number directly, without
  setting `errno`. The buffer must include space for NUL. Short buffers
  return `ERANGE` without a partial name.

Invalid or closed slots give `EBADF`. Files, directories and `/dev/uart0`
give `ENOTTY`. Console aliases report `/dev/console` even during binary
transfers. To check for available I/O use `poll`, not `isatty`.

## Configuration queries

Include `<unistd.h>` for [the four functions](config.c) and `<limits.h>`
for target constants. The following selectors are supported:

| Function | Selector | Value |
| --- | --- | --- |
| sysconf | `_SC_ARG_MAX` | 65536 bytes for all argv/envp strings including NULs and the aligned pointer table |
| sysconf | `_SC_OPEN_MAX` | 32 descriptor slots per process, including occupied slots |
| sysconf | `_SC_PAGESIZE`, `_SC_PAGE_SIZE` | 4096 bytes |
| sysconf | `_SC_NPROCESSORS_CONF` | CPUs in the boot topology |
| sysconf | `_SC_NPROCESSORS_ONLN` | CPUs running a scheduler context, not this process's affinity |
| sysconf | `_SC_HOST_NAME_MAX` | 64 bytes excluding NUL |
| sysconf | `_SC_LOGIN_NAME_MAX` | Indeterminate: the stock name is not an enforced login-name limit |
| pathconf, fpathconf | `_PC_NAME_MAX` | Component bytes excluding NUL, at most 255 |
| pathconf, fpathconf | `_PC_PATH_MAX` | Relative pathname buffer bytes including NUL, at most 4097 |
| confstr | `_CS_PATH` | `/bin`, the default executable search path, independent of the environment |

Clear errno before numeric queries. A return of -1 with unchanged errno
means the value is indeterminate. An invalid selector sets `EINVAL`.
Path and FD errors propagate. `pathconf` follows mounts from cwd or root;
`fpathconf` uses the object pinned by the existing descriptor.

`confstr(_CS_PATH, NULL, 0)` returns 5, including NUL. The same count is
returned for a short buffer; any nonzero capacity gets a terminated string.
An invalid selector returns zero and sets `EINVAL`.

## Descriptor readiness

Include [`<poll.h>`](../include/poll.h) for `poll(fds, nfds, timeout_ms)`.
The result counts array entries with nonzero `revents`, not event bits.
Zero means timeout, -1 sets errno. Check POLLERR, POLLHUP and POLLNVAL
even if not requested. A negative timeout waits indefinitely, zero checks
once and a positive timeout is in milliseconds.

Open a stream with O_NONBLOCK or use `fcntl(fd, F_SETFL, flags | O_NONBLOCK)`
after a successful `flags = fcntl(fd, F_GETFL)`. Another reader may consume
the data between poll and read: handle EAGAIN and short transfers.
See the [raw ABI and supported objects](../aarch64/README.md#descriptor-readiness).

## Directory streams

Use Picolibc's `<dirent.h>`. [directory.c](directory.c) allocates DIR once
and refills its 512-byte buffer with getdents64. It converts raw types
2/4/6/8/10 to DT_CHR/DT_DIR/DT_BLK/DT_REG/DT_LNK, validates each record and returns a stream-local
dirent. The next readdir may overwrite it. Set errno to zero before readdir:
NULL with unchanged errno indicates EOF; errors set errno. Names are not
truncated and do not hold children open.

- opendir owns a new close-on-exec descriptor. fdopendir adopts a directory
  descriptor only on success and keeps its current position and flags.
- dirfd borrows that descriptor, suitable for fstatat or openat. closedir
  closes it and frees the stream; do not close a borrowed FD separately.
- Independent opens start at zero. Dup and fork share the kernel cursor,
  which can be ahead of the last returned name due to read-ahead. Seeking
  through an alias does not invalidate a stream's local buffer. rewinddir
  resets the shared cursor and discards this stream's buffered names and EOF.
  Directory changes between refills can cause skipped or repeated names.

## File metadata

[path.c](path.c) translates the Picolibc chmod, chown and utimens families
to [three operations](../aarch64/README.md#changing-file-metadata). It
passes the timespec pointer through to checked kernel usercopy, including
NULL. The [stat overlay](../aarch64/include/sys/stat.h) supplies the two
timestamp selectors missing from the pinned headers. Modes are passed
without consulting umask. Unsupported changes fail with errno; no libc
cache supplies synthetic results.

## Temporary files and directories

Include `<stdlib.h>` and pass a writable array ending in at least six
`X` characters. The [adapter](temporary.c) replaces the trailing run in
place. For example, on a stock diskless boot:

```c
char path[] = "/tmp/log-XXXXXX";
int fd = mkstemp(path);
```

`mkstemp` returns the new read/write descriptor or -1. `mkdtemp` creates
a directory and returns the same array or NULL. Invalid templates set
EINVAL. Use a fresh template for each call. The caller chooses the parent:
relative paths use cwd, and neither function consults TMPDIR or creates
`/tmp`. The stock initializer mounts
[volatile storage](../../../docs/storage.md#temporary-storage) there over a
read-only archive directory. Files on FAT32 are persistent;
close descriptors and remove unwanted entries with unlink or rmdir.

The monotonic clock selects a starting name, not a secret. Each attempt
uses one exclusive open (O_RDWR | O_CREAT | O_EXCL, 0600) or mkdir (0700).
Only EEXIST advances to another candidate, up to TMP_MAX attempts (32 in
this sysroot). The kernel applies [umask](../aarch64/README.md#file-creation-mask)
once. Tmpfs records the resulting mode. FAT32 synthesizes permissions; the
requested modes do not provide Unix access isolation on that backend.

## Shared memory

Include [`<sys/mman.h>`](../include/sys/mman.h), `<fcntl.h>` and `<unistd.h>`.
Create one name per object. For example, inside a function returning int:

```c
int fd = shm_open("/queue", O_CREAT | O_EXCL | O_RDWR, 0600);
if (fd < 0) return -1;
void *queue = MAP_FAILED;
if (ftruncate(fd, 4096) == 0)
    queue = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
close(fd);
if (queue == MAP_FAILED) {
    shm_unlink("/queue");
    return -1;
}
/* Let peers open /queue and coordinate access before removing the name. */
shm_unlink("/queue");
return munmap(queue, 4096);
```

[shm_open and shm_unlink](mman.c) use one nonempty `/name` component
other than `.` or `..`, with no embedded slash or final link traversal.
Open with `O_RDONLY` or `O_RDWR`; creation uses the process umask.
`O_EXCL` requires `O_CREAT`, `O_TRUNC` requires `O_RDWR`. New objects
start empty. Descriptors default to `FD_CLOEXEC`; clear it with `fcntl`
to retain the FD (not the mapping) across exec. Unlink removes only the
name. A replacement has distinct storage. Without the tmpfs mount,
named calls fail with `ENOENT`.

Use `MAP_SHARED` with a readable tmpfs file and a nonnegative page-aligned
byte offset. The requested bytes must fit within EOF. Writable mappings
require a read/write FD. Use `MAP_ANONYMOUS` with `MAP_PRIVATE` or
`MAP_SHARED`, fd -1 and offset zero for zeroed memory without a file.
`PROT_READ` and `PROT_READ | PROT_WRITE` are supported. No executable
mapping, `MAP_FIXED`, private file snapshot, device or disk mapping.

`mmap` returns `MAP_FAILED` on failure; `munmap` returns zero or -1.
Both set errno on failure: `EINVAL` for invalid length, offset, range or
flag combinations, `EOVERFLOW` for arithmetic overflow, `ENOTSUP` for
unsupported facilities, `EBADF` for a bad FD, `EACCES` for access mismatch,
`ENOMEM` for exhausted space or memory, `ENOSPC` for a tmpfs quota.
Shrinking a file through a mapped page fails with `EBUSY`.
[Placement and lifetime](../../../kernel/src/memory/README.md#dynamic-mappings)
are per process; use offsets inside shared data and synchronize explicitly.

## Shared word waits

[`<genrt/futex.h>`](../include/genrt/futex.h) provides two genrt extensions.
Use a naturally aligned 32-bit atomic in a readable `MAP_SHARED` mapping.
Peers may map the same word at different addresses. Do not mix file I/O or
non-atomic updates with synchronization on the same bytes.

```c
#include <errno.h>
#include <genrt/futex.h>

/* One-way publication: initialize ready to 0 before sharing. */
int await_ready(const _Atomic uint32_t *ready, const struct timespec *end) {
    while (!atomic_load_explicit(ready, memory_order_acquire)) {
        if (futex_wait(ready, 0, end) < 0 && errno != EAGAIN)
            return -1;
    }
    return 0;
}

int publish_ready(_Atomic uint32_t *ready) {
    /* Finish writing the payload first. */
    atomic_store_explicit(ready, 1, memory_order_release);
    return futex_wake(ready, UINT32_MAX);
}
```

`futex_wait` returns 0 on a notification, not ownership or proof of a change.
It returns -1 with `EAGAIN` if the observed value no longer matches, or
`ETIMEDOUT` if the absolute `CLOCK_MONOTONIC` deadline wins. Recheck the
predicate after a notification or mismatch; reuse the original deadline.
NULL means no deadline. `futex_wake` changes no data and returns the number
notified, up to the supplied count. Zero wakes nobody. Both calls return
-1 on errors; see [raw ABI](../aarch64/README.md#shared-word-waits).

This example always notifies. A mutex can avoid **both** calls without
contention by atomically distinguishing free, held and possibly contended
states, as in the [SMP probe](../../../tests/qemu/user/wakeup_probe.c).
An ordinary store alone never wakes a sleeper. Use a sequence counter for
repeated transitions if cycling back to the old value would hide an event.

Neither a timeout nor a quiet peer proves owner death. For crash recovery
use a finite deadline and a supervisor that can confirm exit (for example
by reaping its child), invalidate the old generation, repair or replace the
object and notify surviving waiters. Peer exit alone does not wake them.
There is no priority inheritance, robust-owner recovery or signal cancellation.

## Dynamic allocation

Picolibc's `<stdlib.h>` provides `malloc`, `calloc`, `realloc`
and `free`. Allocations are aligned to 16 bytes (`max_align_t` on AArch64).
Zero-size requests return NULL. Nonzero failures set ENOMEM.
`aligned_alloc`, `memalign` and `posix_memalign` use the same TLSF pools.
Invalid alignments fail with EINVAL. `free(NULL)`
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

## Standard I/O

Picolibc tinystdio binds stdin/stdout/stderr to 0/1/2. Stdin buffers input,
stdout is line buffered even when redirected, stderr uses a single byte.
The shell explicitly flushes the prompt before descriptor input. Ordinary
files are fully buffered. Check `fflush` or `fclose` for delayed errors;
`fflush(NULL)` flushes all output without consuming the stream list.
Use `fflush(stream)` before `fsync(fileno(stream))` for persistence.
Do not mix buffered and direct descriptor I/O without synchronizing them.

`fopen(..., "a")` uses kernel O_APPEND. For an existing fd without O_APPEND,
`fdopen(..., "a")` seeks before each flush; this is not atomic against
other writers. Use an O_APPEND descriptor for concurrent append.
YMODEM uses nonblocking binary read/write and poll on the exclusive
[raw UART](../aarch64/README.md#exclusive-uart).

## Parsing and timing

Picolibc supplies getopt, string functions, double and 64-bit formatting.
[parse.c](parse.c) retains unsigned decimal parsing without signs, spaces,
prefixes or partial consumption. It checks the caller's limit before every
multiply and addition.

[time.c](time.c) observes monotonic time and both resolutions at EL0;
non-NULL outputs must be writable. Raw syscalls validate pointers. Clock IDs
and sleep flags use [Picolibc values directly](../aarch64/README.md#calendar-time).
rtbench prepares all buffers before the first observation and does not
allocate, initialize streams or format output in the measured interval.

[realtime.c](realtime.c) reads and sets the shared Unix clock. Picolibc's
`time()` calls `gettimeofday()`, which truncates normalized nanoseconds to
microseconds and ignores the obsolete timezone pointer without touching it.
Supply a writable `struct timeval`; NULL returns `EFAULT`. Both APIs report
the same epoch as `clock_gettime(CLOCK_REALTIME, ...)`. A read failure
returns -1 and sets errno.

Calendar conversion stays in Picolibc. With `TZ` unset the default is
zero-offset GMT. `TZ=UTC0` with `tzset()` selects the UTC abbreviation
at the same offset. `localtime`, `mktime` and `strftime` use this
process-local setting; it never changes the kernel clock.

See [ADR-0098](../../../memory/decisions/ADR-0098-picolibc.md) and
[verification](../../../docs/testing.md).
