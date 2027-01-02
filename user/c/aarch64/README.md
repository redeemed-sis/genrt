# AArch64 userspace startup ABI

This directory contains the AArch64-specific freestanding C runtime pieces:

- `crt0.S`: process entry stub;
- `include/genrt/raw.h`: syscall transport and AArch64 syscall numbers;
- `include/syscall.h`: genrt extensions and guest convenience includes;
- `include/genrt/counter.h`: read-only physical-counter/frequency adapter.

Architecture-neutral [support APIs](../common/README.md) live in
`../include/` and `../common/`. xtask supplies both include directories and
statically links the common archive; architecture wrappers keep ownership of
the syscall ABI.

Picolibc supplies standard headers. Genrt extensions stay under
`../include/`; portable C adapters translate Picolibc values to raw ABI
values. Unless explicitly describing a C function below, negative errors
and numeric constants refer to raw SVC, not libc.

## FP and Advanced SIMD

The freestanding target supports FP32, FP64 and 128-bit NEON via
`<arm_neon.h>`. At fresh ELF entry, V0-V31, FPCR and FPSR are zero.
`fork()` copies the live state at the syscall boundary, even when the child
starts on another CPU. Successful `execve()` resets it; a failed call
preserves it. The kernel preserves the complete bank across scheduling
and ordinary syscalls. C function calls still follow the normal AArch64
calling convention, including caller-saved registers.

## `execve` initial stack

When the kernel commits `execve(path, argv, envp)`, it creates a fresh EL0 stack
and enters the new image at the ELF entry point with `SP_EL0` pointing at the
argument table below. The initial SP is page-aligned and thus 16-byte aligned.

```text
lower VA
           unmapped guard page
           working stack (64 KiB, grows toward lower VA)
SP_EL0 ->  argc: u64
           argv[0]: u64  -> "program\0"
           argv[1]: u64  -> "arg\0"
           ...
           argv[argc - 1]: u64
           0: u64
           envp[0]: u64  -> "KEY=value\0"
           ...
           0: u64

           padding/alignment
           NUL-terminated argument and environment strings
           unused tail of the last argument page
higher VA  end of user mappings
```

`argc` is the number of `argv` entries before the first NULL pointer. The kernel
copies both `argv` and `envp` strings into the argument pages. [Startup](../common/start.c) sets `environ`
to `argv + argc + 1` before constructors and main.

The [limits](../../../kernel/src/config/limits.rs) are independent. The working stack
always has 64 KiB below the initial SP. The entry block uses 1 to 16 additional
4 KiB pages above it. Its 64 KiB budget (`GENRT_ARG_MAX`) includes the table
of `argc + envc + 3` words rounded up to 16 bytes, plus all string bytes
including NULs. There is no separate argc limit. Oversized blocks return
`-E2BIG` before replacement. The pages are writable and non-executable;
fork copies the values and pointers at the same virtual addresses.

## Entry convention

`crt0.S` expects:

```text
x0..x7   unspecified
SP_EL0   initial stack described above
ELR_EL1  ELF entry point
SPSR_EL1 EL0t
```

The stub calls `genrt_heap_init` with the original 16-byte-aligned stack.
On failure it passes status 125 directly to `SYS_EXIT`, without calling
`main` or printing. On success it loads `argc` from `[sp]`, computes
`argv = sp + 8`, calls `genrt_start`, then returns through Picolibc `exit` and `_exit`. The zero
FP/SIMD entry guarantee applies before the first C call, not at `main`.

## Process termination

`SYS_EXIT` (2) takes an exit code in x0. `SYS_ABORT` (50) takes no
arguments and aborts only the caller. Neither returns. The new operation
does not interpret spare registers on existing exit calls.

`SYS_WAITPID` (7) takes a signed PID, optional writable 32-bit status
pointer and zero options. A positive PID selects one direct child; `-1`
selects any terminated direct child or blocks until one terminates. The
result is the actual reaped PID or a negative errno. No eligible child
gives `ECHILD`. Group selectors (`0` and below `-1`) and nonzero options
give `ENOTSUP`. Invalid status storage gives `EFAULT` before a child is
claimed. Both selectors use the same status encoding:

| Cause | Raw word | Picolibc `waitpid` result in `*status` |
|---|---|---|
| Normal exit | `(code & 255) << 8` | Unchanged; `WIFEXITED` |
| EL0 fault | `0x7f` | Unchanged; neither exit, signal nor stop |
| Explicit abort | `GENRT_WAIT_ABORTED` (`0x10000`) | `WIFSIGNALED` and `WTERMSIG == SIGABRT` |

Use the [libc adapter](../common/termination.c), not public wait macros
on the raw word. Relink parents with this adapter before using aborting
children. See [ADR-0116](../../../memory/decisions/ADR-0116-process-abort.md).

## Process heap

`sys_brk(uintptr_t requested_break)` uses `SYS_BRK=29` in x8 and an absolute
byte address in x0. Zero queries the current break. An equal address is a
no-op. Success returns the resulting address; an invalid address returns
`-EINVAL` and frame exhaustion returns `-ENOMEM`, leaving the break unchanged.

`<unistd.h>` exposes `brk(void *)` (zero or -1) and
`sbrk(ptrdiff_t)` (previous break or `(void *)-1`). Both set errno on failure.
`sbrk(0)` queries without allocating. The runtime reserves the first 64 KiB
for [TLSF](../common/README.md#dynamic-allocation) before `main`. Application
changes to the break would invalidate its ownership and are unsupported.

```c
#include <stdlib.h>

unsigned char *buffer = malloc(4096);
if (buffer) {
    buffer[0] = 42;
    free(buffer);
}
```

The heap starts after the highest mapped ELF segment. It can grow up to
the guard page below the stack while physical frames are available. There
is no fixed per-process quota. Newly exposed bytes are zeroed.
Protection is page-granular: shrinking may leave a partial page
mapped. Fork copies the heap; successful exec resets it. Neither operation
on the break is intended for hard real-time paths.

## Path and cwd syscall ABI

The regular-file seek syscall (27) takes `fd`, signed LP64 byte displacement
and `SEEK_SET`, `SEEK_CUR` or `SEEK_END`; it returns the signed-representable
new position or direct negative errno. UART devices return `-ESPIPE`, directories
`-EISDIR`. A failed seek leaves the shared position unchanged.
`O_EXCL` (0200) requires `O_CREAT` and never truncates an existing name.

The AArch64 syscall wrappers use `x8` for the syscall number and `x0..x5` for
arguments. `chdir(path)` changes the current process cwd. `getcwd(buf, size)`
invokes a kernel ABI that returns the byte count including the terminating NUL;
the C wrapper translates success to `buf` and any negative errno to `NULL` with errno set.

The initial process cwd is `/`. Forked children inherit the parent's stable cwd
directory identity, and successful `execve` preserves it. Relative `open`,
`chdir`, and `execve` paths are resolved component by component from cwd. The pathname ABI is
bounded by `GENRT_PATH_MAX = 4096` bytes excluding NUL.

## Canonical paths

`SYS_REALPATH` (49) takes an existing NUL-terminated pathname in x0, a
writable destination in x1 and its capacity in bytes in x2. It returns
the number of bytes written including NUL or negative errno. The input
and canonical output each allow `GENRT_PATH_MAX` bytes excluding NUL.
Longer names fail with `-ENAMETOOLONG`. A short capacity (including zero)
gives `-ERANGE`; an inaccessible range gives `-EFAULT`. The kernel checks
the entire result before writing. There is no size probe: the
[libc adapter](../common/README.md#canonical-paths) supplies the buffer
even for `realpath(path, NULL)`.

## Terminal identification

`SYS_TTYNAME` (48) takes the descriptor in x0, destination in x1 and
capacity in x2. It returns the byte count including NUL, or negative errno.
Zero capacity only probes identity and does not access x1. Otherwise a
short buffer fails with `-ERANGE` before copying, and an inaccessible
destination fails with `-EFAULT`. `-EBADF` distinguishes an invalid slot
from a valid non-terminal (`-ENOTTY`). The [libc wrappers](../common/README.md#terminal-identification)
each issue one query; they never reopen the device.

## Exclusive UART

Syscall 28 is retired without a compatibility shim. Rebuild static callers.
Use ordinary devfs opens, Picolibc error conventions and [poll](#descriptor-readiness):

```c
int fd = open("/dev/uart0", O_RDWR | O_NONBLOCK);
```

- `/dev/console` (character 5:1) is the text terminal. The initial descriptors
  0, 1 and 2 are three independent opens (read, write, write). Multiple opens
  work; redirection with O_TRUNC does not truncate the terminal.
- `/dev/uart0` (character 4:0) is an exclusive byte stream. Ownership conflict
  or recovery fails with EBUSY. Blocking open waits for physical idle.
  Nonblocking open reserves immediately: while draining, reads and writes
  fail with EAGAIN. Closing the last alias cancels the reservation.
- Poll for POLLOUT before sending. POLLIN means input is available. POLLERR
  reports transport failure or loss, POLLHUP revocation. Check both even
  when polling for just one direction. Nonblocking I/O can be short and
  returns EAGAIN for no progress. Raw transfers are at most 2 KiB per call.
  A write acknowledges queue admission, not physical completion.
- Terminal descriptors remain open but lose readiness during raw ownership.
  Text I/O then fails with EBUSY (EAGAIN if nonblocking). Normal last raw
  close preserves queued binary bytes ahead of later text. Both devices
  reject seeking with ESPIPE.
- Raw dup aliases share the session. Fork skips all of them. Successful
  exec detaches them regardless of FD_CLOEXEC. Failed exec preserves them.

There are no per-FD protocol timeouts. See the
[runtime transfer guide](../../../docs/uart-transfer.md) for YMODEM deadlines.

## Metadata and advisory access

Use Picolibc's `<sys/stat.h>` for `stat`, `lstat`, `fstat`, `fstatat`,
`struct stat` and the file-type/mode macros. Use `<unistd.h>` for `access`,
`faccessat`, F_OK and R_OK/W_OK/X_OK. Include `<fcntl.h>` for AT_FDCWD,
AT_SYMLINK_NOFOLLOW (fstatat) and AT_EACCESS (faccessat). Real and
effective credentials still coincide. All six calls return 0
or -1 with errno set. Access checks are advisory; X_OK does not parse ELF.

Use `S_ISCHR` and `S_ISBLK` to identify device nodes. For those nodes,
`<sys/sysmacros.h>` provides `major(st.st_rdev)`, `minor(st.st_rdev)` and
`makedev(major, minor)` with two 32-bit components. The containing filesystem
and inode are still identified by `st_dev` and `st_ino`.

[The port](../common/path.c) translates the signed directory sentinel and
flags. It checks compatibility with the fixed output layout at build time.
Raw operations 30 (FSTAT), 31 (FSTATAT) and 32 (FACCESSAT) use the
[genrt ABI](../../../memory/decisions/ADR-0099-file-metadata.md), not
Picolibc constant values. See [field policies](../../../kernel/src/fs/README.md#metadata-and-access).

## Changing file metadata

Use `<sys/stat.h>` for `chmod`, `fchmod`, `fchmodat`, `utimensat` and
`futimens`; `<unistd.h>` for `chown`, `lchown`, `fchown` and `fchownat`.
They return 0 or -1 with errno. The `*at` calls accept 0 or
`AT_SYMLINK_NOFOLLOW`. `lchown` selects the latter. An FD operation
continues to address the open file after rename or unlink.

| Raw syscall | Arguments |
| --- | --- |
| FCHMODAT (52) | dirfd, path, mode, flags |
| FCHOWNAT (53) | dirfd, path, uid, gid, flags |
| UTIMENSAT (54) | dirfd, path, times, flags |

The [ABI](../../../memory/decisions/ADR-0119-file-metadata-updates.md)
reserves `GENRT_AT_FD` for the port's descriptor forms only. The C API
does not accept it. Invalid flags or nanoseconds return EINVAL, inaccessible
input EFAULT, invalid required descriptors EBADF and missing names ENOENT.
Pass -1 independently for uid or gid to leave it untouched.

The timespec pair gives atime then mtime. Set `tv_nsec` to `UTIME_OMIT`
to preserve a field or `UTIME_NOW` to sample realtime; both selectors
ignore `tv_sec`. A null times pointer sets both to one sample. Until
realtime reaches 1980, asking FAT32 for the current time fails with
EOVERFLOW. See [filesystem capabilities](../../../kernel/src/fs/README.md#metadata-updates).

## Links and nodes

| Number | Raw name | Arguments in x0 through x3, in order |
| --- | --- | --- |
| 55 | SYMLINKAT | target bytes as C string, dirfd, new path |
| 56 | READLINKAT | dirfd, path, output, capacity |
| 57 | MKNODAT | dirfd, path, mode with type, device number |

Include `<unistd.h>` for symlink, symlinkat, readlink and readlinkat.
Include `<sys/stat.h>` for mknod and mknodat, `<sys/sysmacros.h>` for
makedev. Path-only wrappers supply AT_FDCWD. Absolute paths ignore dirfd.
Creation is exclusive and returns zero. Reading returns the copied byte
count, **without** NUL. Errors are negative in the raw ABI and -1 with
errno in C.

Targets may be dangling. An empty target gives ENOENT. A zero output size
or a non-link gives EINVAL; inaccessible user storage gives EFAULT.
O_NOFOLLOW (raw octal 0400000) rejects a final link. Raw ELOOP (40)
translates to Picolibc ELOOP (92). GETDENTS64 uses type 10 for DT_LNK.

Mode type zero or S_IFREG requests a regular file. S_IFCHR and S_IFBLK
take a 32:32 major/minor pair with nonzero major. Other types require a
zero device argument. S_IFIFO and S_IFSOCK are unsupported; unknown
bits, directory/link types and invalid device arguments give EINVAL.
Creation permissions use the caller's umask. A link itself starts at
0777 on testfs. See [per-backend support and lookup rules](../../../kernel/src/fs/README.md#symbolic-links-and-special-nodes).

## Memory mappings

| Number | Raw name | Arguments in x0 through x5, in order |
| --- | --- | --- |
| 58 | MMAP | address hint, length, protections, flags, fd, signed byte offset |
| 59 | MUNMAP | page-aligned address, length |

The raw result is a virtual address or zero respectively, or negative errno.
See the [C interface](../common/README.md#shared-memory) and
[VM layout](../../../kernel/src/memory/README.md#dynamic-mappings).
Only the private OPENAT (with O_NOFOLLOW) and UNLINKAT (flags zero) adapters
use GENRT_AT_SHM (-101) with one relative component. The kernel resolves and
pins the tmpfs root at `/dev/shm`; there is no public shm syscall. Ordinary
negative public dirfds cannot select this base.

## Shared word waits

| Number | Raw name | Arguments from x0 | Success |
| --- | --- | --- | --- |
| 60 | FUTEX_WAIT | word address, expected u32, absolute monotonic timespec pointer or NULL | 0 on notification |
| 61 | FUTEX_WAKE | word address, maximum notification count (u32) | number notified |

Both require four-byte alignment and a readable shared mapping. The value
and count are zero-extended. Negative errno: EINVAL for misalignment,
oversized x1 or invalid timespec, EFAULT for inaccessible deadline or
missing/private mapping, EOVERFLOW for an unrepresentable deadline.
WAIT copies the deadline once. A mismatched initial load returns EAGAIN
even for an expired valid deadline. Timeout returns ETIMEDOUT. No wake
credit survives a call. See [C usage](../common/README.md#shared-word-waits).

## Directory streams and relative operations

**Rebuild all static ELFs and initramfs with the kernel.** The previous raw
numbers 3 and 24 through 26 have no aliases. The C interfaces remain available.

| Number | Raw name | Arguments in x0 through x3, in order |
| --- | --- | --- |
| 8 | GETDENTS64 | fd, buffer, byte count |
| 33 | OPENAT | dirfd, path, flags, mode |
| 34 | MKDIRAT | dirfd, path, mode |
| 35 | UNLINKAT | dirfd, path, flags |
| 36 | FCNTL | fd, command, optional flags |

Use `<fcntl.h>` for openat and fcntl, `<sys/stat.h>` for mkdirat and
`<unistd.h>` for unlinkat. Libc implements open, mkdir, unlink and rmdir
through these calls with AT_FDCWD. Only O_CREAT consumes mode; permission
bits are not enforced. Device opens do enforce registered I/O directions.
The port translates Picolibc flags and signed dirfd,
including raw AT_FDCWD=-100, O_CLOEXEC=02000000 (octal) and AT_REMOVEDIR=0x200.
Raw F_GETFD=1 and F_SETFD=2 operate on FD_CLOEXEC=1 in one slot.
Use [directory streams](../common/README.md#directory-streams) instead of
parsing raw records in applications. See [ADR-0100](../../../memory/decisions/ADR-0100-directory-streams.md).

## Configuration queries

The [libc interfaces](../common/README.md#configuration-queries) translate
public Picolibc selectors. Only runtime queries cross the syscall boundary:

| Number | Raw call | x0 | x1 | x2 |
| --- | --- | --- | --- | --- |
| 46 | SYS_SYSCONF | 1: configured CPUs, 2: online CPUs | unused | unused |
| 47 | SYS_PATHCONF | 0: pathname, 1: descriptor | C string pointer or fd | 1: component bytes, 2: path buffer bytes |

Both return a nonnegative value or negative errno. Unknown raw modes and
selectors return `-EINVAL`. Path buffer bytes include NUL; component bytes
do not. The descriptor form never consumes or changes the file position.
See [ADR-0112](../../../memory/decisions/ADR-0112-configuration-queries.md).

## System identity

| Number | Raw call | x0 | x1 |
| --- | --- | --- | --- |
| 44 | SYS_UNAME | writable pointer to struct utsname | unused |
| 45 | SYS_SETHOSTNAME | pointer to name bytes | byte count, excluding NUL |

Both return zero or negative errno, including `-EFAULT` for invalid user
storage. [sys/utsname.h](../include/sys/utsname.h) defines five consecutive
65-byte arrays: sysname, nodename, release, version and machine. Each has
at most 64 bytes of content, a NUL and zero padding. UNAME validates all
325 destination bytes before writing. See [build identity](../../../tools/xtask/README.md#build-identity).

Any process can set the system-wide nodename under the current single-identity
policy. Supply 1 to `HOST_NAME_MAX` (64) bytes, without a trailing NUL.
Zero length, excessive length and embedded NUL return `-EINVAL`.
Readers see a complete old or new name. Failed updates preserve the old one.
See [ADR-0111](../../../memory/decisions/ADR-0111-system-identity.md).

## File creation mask

`<sys/stat.h>` declares `mode_t umask(mode_t mask)`. Raw `SYS_UMASK=43`
takes the mask in x0, stores only `mask & 0777` and returns the previous
mask in x0. Init starts with `0022`. Fork copies it and exec preserves it.
`umask(0)` clears the mask as well as returning its old value.

The kernel masks OPENAT's x3 for O_CREAT and the permission bits in x2
for MKDIRAT and MKNODAT. With `0022`,
file mode `0666` becomes `0644` and directory mode `0777` becomes `0755`.
Existing files are unaffected. FAT32 does not store Unix permission bits.

## Descriptor readiness

Raw `SYS_POLL=42`: x0 points to a readable and writable array, x1 is an
unsigned LP64 count (0..32, the FD table capacity), x2 is a sign-extended
32-bit timeout in milliseconds. Each 8-byte record contains signed fd
(32 bits at 0), events (16 at 4) and revents (16 at 6), in native byte
order. Negative fds are ignored and cleared. Invalid fds return POLLNVAL
in that entry. Masks are IN=1, OUT=4, ERR=8, HUP=16, NVAL=32. Only IN/OUT
are selectable. Other input bits are ignored; ERR/HUP/NVAL are unconditional.

Zero timeout observes once; positive values use one rounded-up monotonic
deadline; negative values have no deadline. With count zero x0 is ignored
and only the timeout can wake the task. The result counts nonzero entries,
including aliases separately. Raw failures are -EINVAL (count/timeout),
-EFAULT (array), -EOVERFLOW (deadline) or -ENOMEM (source list). The
[libc wrapper](../common/path.c) returns -1 with errno on failure.

Raw OPENAT accepts O_NONBLOCK=04000. FCNTL F_GETFL=3 returns access mode
(0, 1 or 2), O_APPEND=02000 and O_NONBLOCK. F_SETFL=4 replaces the two
status bits, ignoring a valid access mode. Unknown bits and mode 3 fail
with EINVAL; invalid descriptors fail with EBADF. Picolibc flag values
are translated. FD_CLOEXEC is unaffected. Storage I/O stays synchronous.
[Console and UART](#exclusive-uart) support readiness and nonblocking I/O.

## File lifecycle

[ADR-0102](../../../memory/decisions/ADR-0102-file-lifecycle.md) adds four
calls. Arguments are consecutive from x0; the raw result is zero or a
negative errno. Lengths are signed 64-bit byte counts.

| Number | Raw call | Arguments |
| ---: | --- | --- |
| 37 | RENAMEAT | olddirfd, oldpath, newdirfd, newpath |
| 38 | TRUNCATE | path, length |
| 39 | FTRUNCATE | fd, length |
| 40 | SYNC | none |

- `<stdio.h>` exposes renameat and rename. The latter uses AT_FDCWD
  twice. Each absolute path ignores its own dirfd. Replacement preserves
  open descriptions of both files. Moves between mounts fail with EXDEV.
  An open regular file removed by unlink or replacement reports zero
  links through fstat. Its former name can immediately name a new file.
- `<unistd.h>` exposes truncate and ftruncate. New bytes read as zero;
  neither call moves an open position. Negative lengths give EINVAL,
  lengths beyond FAT32's file size give EOVERFLOW, insufficient space
  gives ENOSPC. A non-writable regular fd gives EBADF. Path truncation
  on a read-only mount gives EROFS.
- `void sync(void)` in `<unistd.h>` visits each writable mounted
  instance once. The raw call reports the first error after attempting
  the rest. Libc sets errno on failure and leaves it alone on success.
  Flush stdio first; sync cannot see buffered userspace bytes.

## File synchronization and transfer lengths

`mount(source, target, type, flags, data)` uses `SYS_MOUNT=23` and x0 through
x4 in that order. `<sys/mount.h>` supports VFS partition paths, absolute existing
directories, `vfat`/`fat32`, zero or `MS_RDONLY=1`, and NULL data.
For [tmpfs](../../../docs/storage.md#temporary-storage), x0 and x2 both name
`tmpfs`. The same target and flag rules apply; x4 may also point to a
NUL-terminated `size=<bytes>` option. No disk is claimed. Success returns
zero; failures return direct negative errno. Bad pointers yield `-EFAULT`,
unsupported types `-ENOTSUP`, unsupported flags/data `-EINVAL`, and conflicting
or repeated mounts `-EBUSY`. The namespace is global; all processes may mount
until credentials exist. Existing cwd/FDs stay pinned.

`umount(target)` uses `SYS_UMOUNT=41`, x0 = target path and x1 = NULL.
The utility's `genrt_umount_source(target, source)` passes an expected
canonical source path in x1 so a stale lookup cannot remove a different disk.
Both return zero or direct negative errno. Non-mountpoints give `-EINVAL`;
busy, protected or replaced volumes give `-EBUSY`. Sync failures propagate
without detaching. See [ADR-0107](../../../memory/decisions/ADR-0107-dynamic-unmount.md).
See [ADR-0072](../../../memory/decisions/ADR-0072-runtime-mounts-and-userspace-init.md)
and [ADR-0105](../../../memory/decisions/ADR-0105-block-devices.md).

`dup(int fd)` uses `SYS_DUP=21`; `dup2(int fd, int target)` uses `SYS_DUP2=22`.
Arguments occupy x0/x1 and success returns the new descriptor in x0. All slots,
including 0 through 2, are replaceable. Open/dup select the lowest free slot.
Duplication shares the underlying description and VFS position.
Dup2 validates both numbers before replacement; valid self-duplication is a
no-op. Invalid descriptors return `-EBADF`, and full-table dup returns `-EMFILE`.
The replaced reference is released outside the process lock. See
[ADR-0071](../../../memory/decisions/ADR-0071-unified-descriptors-and-shell-redirection.md).

`fsync(int fd)` in `<unistd.h>` uses `SYS_FSYNC=20`, with fd in x0 and zero or
negative errno in x0 on return. It persists the backend's file and filesystem
metadata, including a block-device flush for FAT32. UART devices return
`-EINVAL`; absent descriptors return `-EBADF`. A VFS file installed at 0, 1, or
2 supports fsync normally. Number 19 remains withdrawn/unknown. Closing or
powering off does not replace fsync. See [ADR-0065](../../../memory/decisions/ADR-0065-fsync-syscall.md).

File read/write accept the requested count up to the signed result domain;
counts above `isize::MAX` fail with `-EINVAL`. There is no fixed 1024-byte
usercopy cap. OFD staging grows fallibly above its 4096-byte baseline, so large
requests can fail with `-ENOMEM`. Partial transfers and EOF remain normal.
Every copied range is validated completely before writing its destination;
failed usercopy does not consume an OFD position.

## Fork placement extension

`sched_setforkaffinity(int cpu)` is a genrt extension using syscall number 11:

```text
x0 = logical CPU index, or -1 to reset
x8 = SYS_SCHED_SETFORKAFFINITY
return = 0 on success, negative errno on error
```

A nonnegative CPU must be registered and scheduler-online. The setting replaces
any earlier value and applies only to the next successfully published child of
the calling process. `-1` restores deterministic default placement; values
below `-1` are invalid. A failed pre-publication `fork()` preserves the setting,
the child does not inherit it, and neither this syscall nor `execve()` changes
the calling process's immutable CPU owner.

The production `/bin/taskset` utility exposes this policy as
`taskset <cpu> <program> [args...]`. It sets placement for its next child,
forks, executes either the supplied path or `/bin/<program>`, waits for that
exact child, and propagates a normal child exit status. This is a launch-only,
single-numeric-CPU interface; it does not implement Linux masks, migration, or
runtime affinity changes.

## Process affinity query

`sched_getaffinity(pid, cpusetsize, mask)` uses syscall number 12 and reports
the process's actual immutable CPU owner:

```text
x0 = 0 for the current process, or a positive generation-bearing PID
x1 = userspace CPU-set storage size in bytes
x2 = writable cpu_set_t pointer
x8 = SYS_SCHED_GETAFFINITY
return = 0 on success, negative errno on error
```

`<genrt/affinity.h>` defines a stable 1024-bit `cpu_set_t`, `CPU_SETSIZE`, `CPU_ZERO`,
`CPU_SET`, `CPU_CLR`, and `CPU_ISSET`. This ABI capacity is independent of the
kernel's configured CPU capacity. `cpusetsize` must be at least
`sizeof(cpu_set_t)`; larger buffers are accepted, but the kernel writes exactly
one `cpu_set_t`. The result contains exactly one bit because process migration
and multi-CPU address spaces are unsupported.

PID `0` selects the caller. A positive PID may identify another live or zombie
process that has not been reaped. Invalid, stale, absent, or negative PIDs fail
with `-ESRCH`; a short mask fails with `-EINVAL`, and an invalid writable range
fails with `-EFAULT`. The API exposes no mutable `sched_setaffinity()` operation.

## System power control

`reboot(int operation)` uses syscall number 13 and accepts `RB_AUTOBOOT` or
`RB_POWER_OFF`. Its public `<sys/reboot.h>` wrapper owns the Linux raw magic
values and passes the four-argument `reboot(magic, magic2, cmd, arg)` ABI
through `syscall.h`.

Successful operations never return. Invalid magic or unsupported commands fail
with `-EINVAL`; a returned architecture rejection is reported as `-ENOTSUP`,
`-EPERM`, or `-EIO`. The ABI exposes no PSCI details. `/bin/reboot` and
`/bin/poweroff` use only this wrapper. The current kernel has no credentials,
so every process may request terminal power control.

## Calendar time

`CLOCK_REALTIME` starts at 1970-01-01 00:00:00 UTC at kernel entry, then
advances with uptime. It is unsynchronized: no RTC, build date, network
time or persistent state is used. Any process under the single-identity
policy can set it, including backward. A change affects every CPU and
process until another update or reboot.

The [raw ABI](include/genrt/raw.h) uses Picolibc values directly:
`CLOCK_REALTIME = 1`, `CLOCK_MONOTONIC = 4`, `TIMER_ABSTIME = 4`.
**Rebuild userspace with the kernel.** The previous raw clock ID 1 meant
monotonic; old binaries can silently read the wrong clock.

| Syscall | Arguments | Clocks |
| --- | --- | --- |
| `clock_gettime` (14) | ID, writable timespec | Both |
| `clock_getres` (15) | ID, optional writable timespec | Both |
| `clock_nanosleep` (16) | ID, flags, request, optional remainder | Monotonic only |
| `clock_settime` (51) | ID, readable timespec | Realtime only |

Setters accept seconds from 0 through `INT64_MAX` and nanoseconds from
0 through 999999999. Invalid fields or clock IDs give `EINVAL`; bad input
addresses give `EFAULT`. Failed calls leave the mapping unchanged. When
elapsed time carries the result beyond signed 64-bit seconds, reads give
`EOVERFLOW` until the clock is set back. See
[ADR-0118](../../../memory/decisions/ADR-0118-realtime-clock.md).

## Monotonic time and sleep

The library reads monotonic time and both clock resolutions directly at
EL0 via CNTPCT/CNTFRQ. Realtime reads, updates and sleeps enter the kernel.
Each runtime CPU enables counter reads, not EL0 timer control.
`CLOCK_MONOTONIC` has an unspecified epoch and all CPUs observe the same
architecture counter domain. `struct timespec`
uses signed 64-bit `time_t`/`long` fields and successful observations are
normalized to `0 <= tv_nsec < 1000000000`.

`clock_nanosleep` accepts relative mode or `TIMER_ABSTIME`. Both forms use the
existing blocking owner-local deadline path and round counter conversion upward.
Absolute timestamps must come from the same monotonic clock. Past and zero
deadlines return immediately. `nanosleep` delegates to relative
`clock_nanosleep`; `sleep` and `usleep` are userspace-only wrappers and add no
kernel syscall.

`clock_nanosleep` returns a positive error number.
`nanosleep`, `clock_gettime` and `clock_getres` return -1 and set errno on
failure. Unsupported clocks, flags and malformed durations give EINVAL;
overflow gives EOVERFLOW. NULL gettime gives EFAULT; NULL getres is valid.
Invalid non-NULL fast outputs can fault in EL0. Raw calls retain kernel
usercopy checks and return negative errors.
The nullable `rem` argument is preserved but not written because genrt has no
userspace signal interruption yet. The [sleep utility](../../README.md#product-programs)
parses seconds and fractional nanoseconds separately in `double` and makes
one relative `nanosleep` call. The C `sleep(unsigned int)` API is unchanged.

See [ADR-0053](../../../memory/decisions/ADR-0053-el0-monotonic-counter-fast-path.md)
for the fast-clock permission and pointer boundary.
