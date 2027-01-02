# Freestanding userspace

genrt userspace consists of statically linked freestanding AArch64 C programs.
They use [Picolibc 1.8.12](c/common/README.md), genrt syscall adapters and
TLSF. There is no dynamic linker, TLS or ELF interpreter.

## Product programs

[programs.toml](c/programs.toml) selects every production executable. The
ten native programs are `/init`, `shell`, `taskset`, `rtbench`, `mount`,
`umount`, `send`, `recv`, `reboot` and `poweroff`. The [sbase port](../docs/sbase.md)
supplies 69 commands in `/bin`, including `cp`, `mv`, `find`, `xargs`, `cal`
and `date`. Both providers use the same runtime and filesystem namespace.

`taskset <cpu> <program> [args...]` launches one new process on a decimal
logical CPU. A program containing `/` is passed to `execve` unchanged;
otherwise `taskset` uses `/bin/<program>`. Unlike Linux `taskset`, this utility
does not accept masks or modify an existing process: it applies the existing
one-shot fork placement policy, and the child's affinity becomes immutable at
publication.

`sleep` takes one decimal duration in seconds, for example `sleep 2`,
`sleep 1.5` or `sleep .025` (25 ms). The range is 0 through 4294967295
seconds. A decimal point must be followed by one to nine digits. Signs,
exponents and unit suffixes are not accepted. Invalid input exits with
status 2; a failed sleep exits with status 1.

Register a production binary and its invocation under `[program.test]` in
the same manifest. Native sources live below `user/c`. For an ordinary
sbase command use its upstream filename, `bin/<name>` and the `storage`
contract. The build generates the supervisor table and expected records;
only new behavior requiring special fixtures needs handwritten guest code.
Run `cargo xtask sbase-check`, `cargo xtask ci` and the release checks.

## Utility storage

Programs use the [process heap](c/common/README.md#dynamic-allocation) for
variable-size data and large scratch space. Recursive copies reuse one
heap workspace across directory levels. `taskset` allocates a path only
when prefixing a bare command with `/bin/`. `send` and `recv` prepare one
packet before opening the raw UART. The initializer frees its bounded
fstab workspace before exec.

## File listings

Use `ls` for sorted names, `ls -a` for hidden entries, `ls -l` for
type, mode, link count, owner, group, size, modification time and name,
or `ls -n` for numeric IDs. Long listings show device numbers for device
nodes and the stored link target for symbolic links. A failed operand can
terminate the command before later operands. Do not parse column spacing
or rely on the previous numeric timestamp layout.
See [metadata policies](../kernel/src/fs/README.md#metadata-and-access).

## System identity

`uname` or `uname -s` prints `genrt`. Use `-n` for the hostname, `-r` for
the release, `-v` for the source revision and `-m` for the architecture.
Combine flags or use `uname -a` for all five fields in that order.

Before mounting filesystems, `/init` reads the optional
[etc/hostname](initramfs/etc/hostname) from the initramfs. Supply one name
(1 to 64 bytes, no NUL, CR or LF), optionally followed by LF or CRLF.
Missing input keeps the kernel default `genrt`. Invalid or unreadable input
prints a warning to stderr and startup continues. Runtime changes via
[sethostname](c/aarch64/README.md#system-identity) never modify the file.

## Interactive shell

`/init` is a separate initializer. It reads and validates the complete
`/etc/fstab` (at most 16 KiB and 16 entries), mounts automatic entries in order,
then execs `/bin/shell` without changing process identity. Missing or empty
configuration starts the shell without disk mounts. A failed mount prints a
warning to stderr and does not skip later entries or shell startup, even if all
mounts fail. Malformed or unreadable configuration still stops initialization;
no fallback disk is selected. See [storage](../docs/storage.md#boot-mount-configuration).

The shell displays the [genrt wordmark](../docs/assets/genrt.svg) in plain
ASCII at startup only when both stdin and stdout are terminals. The banner
includes the system release and architecture from `uname`. The prompt
shows the current login, hostname and directory (e.g. `root@genrt:/#`).
It is computed once per command, replaces non-printable or non-ASCII
bytes with `?`, and falls back to `#` when too long for the terminal.
See the [Raspberry Pi recording](../docs/demo.md).

`mount` lists the live `/proc/mounts` snapshot. `mount -a` and one-operand
`mount` use the same [table parser](c/mount_table.h) as `/init`. `umount`
accepts a target or a unique live source, including manual mounts.
See [examples](../docs/storage.md#managing-mounts).

External commands support stdout redirection. With the default DATA mount:

```text
echo first > /mnt/disk/DATA/output.txt
echo second >> /mnt/disk/DATA/output.txt
cat /mnt/disk/DATA/output.txt
```

`>` creates or truncates; `>>` creates or appends. The child opens the target
and uses dup2 before exec, so the parent retains UART input/output. Redirection
of builtins, malformed syntax, and opening failures produce explicit errors.
Only one stdout destination is supported; there are no pipelines, quoting,
input redirection, or stderr redirection. The target must be on a writable
mount; the initramfs root remains readonly. See [storage](../docs/storage.md).

The shell keeps the last 16 submitted non-empty commands in a fixed ring.
Whitespace-only and consecutively identical lines are not added; overflow
discards the oldest entry. Up/Down (CSI or SS3 arrows) recall commands into an
independent editing buffer. Down past the newest entry restores the draft
saved by the first Up, including its cursor and line-overflow state. Editing a
recalled command never modifies the stored entry. History is process-private
and is not persisted; no history files are created.

Left/Right (CSI or SS3 arrows) move a byte-oriented cursor within the line.
Printable bytes insert at the cursor; Backspace deletes immediately before it
without changing the suffix. Alt+Backspace (`ESC DEL` or `ESC BS`) skips
preceding spaces, tabs, `/` and `>`, then deletes the preceding word or path
component. Enter submits the whole line regardless of cursor position. History
recall places the cursor at the end; Down restores the saved draft position.

For a bare first command token without `/`, Tab candidates remain `cd`, `exit`,
and regular ELF `ET_EXEC` entries under `/bin`. The directory ABI has no mode
field; completion checks ELF identification/type, while `execve` still validates
the complete image. Built-ins take precedence over same-named files. Candidate
names must be printable ASCII without unsupported shell separators or quoting;
names obey the VFS component limit (255 bytes). Explicit command paths are
passed intact, up to 4096 bytes.

Other tokens use filesystem completion, including command paths, arguments and
stdout redirection destinations. Absolute and relative paths, `./`, `../`, and
mounted filesystems use `opendir()` and `readdir()` without per-name `stat()`.
Completion preserves the directory prefix and text after the cursor. Inside
a component, candidates must match both the typed prefix and existing suffix;
only missing bytes between them are inserted. A unique directory gets `/`;
a unique file gets a space only at line end when there is room. Multiple
matches extend the longest common prefix; otherwise candidates are displayed
and the input/cursor is restored. No match leaves the line unchanged. There
is no PATH lookup, quoting, scripting, or UTF-8 grapheme-aware editing.

The line and argument vector grow as needed. The editor accepts up to 64 KiB
of input. Only `execve` checks the [argument block](c/aarch64/README.md#execve-initial-stack)
size, including pointer tables. It does not consume the 64 KiB working stack.
A redirect opens before exec, so `>` may already have truncated the file if
exec fails, including when the argument list is too long.
If the line or argument vector cannot grow, the command is rejected without
opening a redirect or executing a partial line. History entries and the draft
are independent heap copies. If a history save fails, the ring stays intact.

ANSI redraw keeps the cursor within a visible window of a multi-screen command.
An initial nonblocking cursor-position report discovers the terminal geometry;
headless or nonresponding terminals use 80 columns by 24 rows. Reports arriving
after editing starts are ignored. Listings and Enter move to the line's end.
Unknown CSI/SS3 sequences are discarded through their final byte; unsupported
OSC/DCS strings are discarded through BEL or ST. Newline, backspace, and Tab
resynchronize partial sequences without copying control payloads into commands.
CRLF submits once. The shell echoes input and emits LF for line breaks.
Only the [TTY](../kernel/src/tty.rs) expands LF to CRLF on console output;
raw UART transfers bypass that conversion.

Each completion scan owns one buffered directory stream, separate from file reads.
Completion streams the selected directory, so work
is linear in its entries without a candidate-count truncation.
At most one directory fd and one candidate-file fd are open during a scan.
The shell-private [input helpers](c/shell_input.h) are shared only with host
tests, not exposed as support-library API. `shell-contract` exercises the exact
production shell using controlled test commands, not prompt assertions.

## Periodic timing benchmark

Optional `-P` (full) or `-F start:end` (focused) collects diagnostic sleep phases
only on a `wake-profile` kernel. `-n` sets both the step count and profile record
capacity; no separate capacity option is needed. The normal invocation remains
unchanged. Profiling adds a return sample per requested step and limits
`-n` to 26213 records under the kernel session budget. After
STOP, rtbench prints per-path phase interval counts, averages, and maxima in
nanoseconds directly in the console. Numbered sections separate submission,
waiting, IRQ handling, resume selection, and EL0 return; overlapping totals and
deadline references are listed separately. No raw export or host analyzer is
needed.
See the [profiling guide](../docs/wake-profiling.md) for isolated builds, phase
IDs, report interpretation, and overhead runs.

`rtbench -p period_ns -n steps -o operations` measures periodic userspace work
through the existing `CLOCK_MONOTONIC` API. All three options are required,
exactly once. Period is a nonzero decimal u64; steps are a nonzero decimal u32;
operations are decimal 0..4294967295. Signs, whitespace, suffixes, overflow,
unknown options, and extra operands are rejected before observing the clock.
The shared `getopt` parser accepts attached or separate short-option arguments.

The initial observation defines `R[0]`. Each sample observes start `S`, executes
the payload, and observes end `E`. Releases advance only by
`R[i+1] = R[i] + period`, including after overruns; no periods are skipped and
the origin is never reset. Release latency is `S - R[i]`; elapsed task execution
time (TET) is `E - S`, including preemption and clock-call overhead, not CPU
accounting time. An overrun occurs strictly when `E > R[i+1]`, with duration
`E - R[i+1]`. Equality is not an overrun. Every non-overrun iteration sleeps
using `TIMER_ABSTIME` until `R[i+1]`, including the final iteration.

There are exactly `steps` samples, at releases `R[0]` through `R[steps-1]`.
The final sleep targets `R[steps]`; it is not an additional sample. Both
`period * steps` and the initial absolute horizon `R[0] + period * steps` are
checked before payload execution. Timespec normalization, conversion,
monotonic ordering, and release arithmetic are checked as well.

Before the first observation or profile START, `rtbench` allocates 24 bytes per
step, another 24 per step only for profiling, and a 4224-byte batch buffer
only for `-v`. Allocation failure stops the run before timing begins.
There is no heap allocation, large stack array, or normal output during the
measurement loop or its final sleep. Each step executes exactly `operations`
unsigned integer additions, with an empty register compiler barrier after
each add to prevent elimination. Loop control is not payload work. Zero is
accepted; there are no payload multipliers, floating-point, or SIMD operations.
The accumulator starts at zero, carries across steps, and is consumed in the
report as `result = steps * operations`.

After measurement, checked sums are accumulated. By default only the final
`SUMMARY` and any enabled phase profile are printed. Add `-v` for verbose
output: each zero-based `STEP` row then reports `release_latency_ns`, `tet_ns`,
and `overrun_ns` before the summary. After sampling, verbose rows are written
in 4 KiB batches plus a final remainder, so a redirected report does not
extend a disk file once per row. Verbosity does not change measurement,
statistics, or profiling. `SUMMARY` reports configuration,
`release_latency_avg_ns`,
`release_latency_max_ns`, `tet_avg_ns`, `tet_max_ns`, `overrun_avg_ns`,
`overrun_max_ns`, `overruns`, and `result`. Averages are integer-truncated
over all requested samples, including zero overruns. Output is diagnostic,
not a machine test protocol. Exit status is 0 for success, 2 for CLI errors,
and 1 for runtime, timestamp, arithmetic, statistics, or output failure
(including failure to print a CLI diagnostic). Failed runs need not emit a
complete report; an output failure can leave a printed prefix.

For a production shell session:

```text
rtbench -p 1000000 -n 100 -o 50000
taskset 1 rtbench -p 1000000 -n 100 -o 50000
```

The second command requires logical CPU1 online and uses `taskset`'s immutable
child placement. Period is 1 ms; workload counts are not a duration guarantee.
QEMU contracts establish functionality, not hardware latency or a worst-case
execution bound. See the [validation procedure](../docs/testing.md#rtbench-validation)
for host, virtual-board, and user-performed Raspberry Pi checks.

## Build and startup

The common linker script creates ELF64 little-endian AArch64 `ET_EXEC` images
with static `PT_LOAD` segments. [CRT0](c/aarch64/crt0.S) initializes a
[64 KiB process heap](c/common/README.md#dynamic-allocation), reads the
kernel-built stack, initializes `environ`, runs constructors and calls
`main(argc, argv)`. Normal return runs exit handlers, destructors and stream
flushing. [Explicit abort](c/common/README.md#abnormal-termination)
skips that cleanup and reports `SIGABRT` to the parent. Heap initialization
failure exits with status 125 before main.
Native FP/SIMD, floating-point formatting and 64-bit integer conversions
are available. See the [startup ABI](c/aarch64/README.md),
[runtime and buffering](c/common/README.md) and
[ADR-0098](../memory/decisions/ADR-0098-picolibc.md).

## Initramfs

`user/initramfs/` contains `/etc/{fstab,group,hostname,passwd}` and third-party
notices in `/usr/share/licenses/`. `xtask` stages registered ELF
programs and this data into a deterministic readonly `newc` archive. `/init` is
the system initializer by default; the shell resides at `/bin/shell`.
The kernel mounts [devfs](../kernel/src/fs/README.md#device-nodes) at `/dev`
before `/init`. Disk and partition paths support read-only raw access, seek
and byte-capacity queries through `stat` or `fstat`.
`user/initramfs/etc/fstab` requests [tmpfs](../docs/storage.md#temporary-storage)
at `/tmp` and `/dev/shm` first, then `/dev/disk0p1` read-only at `/mnt/disk`
and `/dev/disk0p2` read-write at `/mnt/disk/DATA`. Diskless boot continues
with warnings; keep just the two tmpfs rows to omit disk requests.
The kernel parses the archive and loads ELF segments; QEMU
does not set the userspace PC.

## ABI boundaries

- Syscall number in `x8`, arguments in `x0..x5`, return in `x0`.
- Raw errors are negative. Standard C/POSIX wrappers use libc errno conventions.
- `<unistd.h>` exposes `dup` and `dup2`. All 32 slots, including
  0, 1, and 2, can be closed, reused, and replaced. Open/dup use the lowest free
  number; duplication shares the underlying VFS description and position.
- Pathnames, argv/envp, I/O, and directory buffers are bounded.
- [`realpath`](c/common/README.md#canonical-paths) resolves existing paths
  across mounts into a caller buffer or a string owned by the caller.
- [Account identity](c/common/README.md#account-identity) is fixed at UID
  and GID zero. Picolibc resolves names through `/etc/passwd` and `/etc/group`.
- [Configuration queries](c/common/README.md#configuration-queries) expose
  execution, descriptor, CPU and filesystem limits through `<unistd.h>`.
- Use `malloc`, `calloc`, `realloc` and `free` from `<stdlib.h>`.
  The allocator owns the [program break](c/aarch64/README.md#process-heap);
  applications may query it but must not move it.
- `fork` eagerly copies process memory. `execve` captures a static AArch64 ELF
  from a regular VFS file (including FAT32) before replacing the process image.
- [Runtime UART file transfer](../docs/uart-transfer.md) uses `send [-d DEVICE] FILE`
  and `recv [-d DEVICE] NEW_FILE`. The default `/dev/uart0` session is
  image-private. `/dev/console` opens are ordinary inheritable descriptors.
- Ordinary forked descriptors share open file descriptions and positions; independent
  opens have independent positions. Exec preserves cwd and unmarked ordinary
  descriptors. Use `O_CLOEXEC` or `fcntl(fd, F_SETFD, FD_CLOEXEC)` to opt out.
  Rebuild old programs with the [matching ABI](c/aarch64/README.md#directory-streams-and-relative-operations). The production VFS root remains readonly.
- [Descriptor readiness](c/common/README.md#descriptor-readiness) uses
  `<poll.h>`. F_GETFL and F_SETFL expose shared file status. O_NONBLOCK
  enables short UART transfers or EAGAIN; storage stays synchronous.
- Writable FAT32 mounts on QEMU and Pi support ordinary file I/O and
  `fsync(fd)` through `<unistd.h>`. File requests are not capped at 1024 bytes;
  short results still require the usual retry loop. See [storage](../docs/storage.md).
- `<sys/mount.h>` exposes the Linux-shaped genrt subset: partition paths,
  `vfat`/`fat32` with NULL data, or source and type `tmpfs` with optional
  `size=<bytes>` data. Targets are existing absolute directories; flags are
  zero or `MS_RDONLY`.
  Both `mount` and `umount(target)` return direct negative errno, not libc
  `errno`. Mount changes are global; there is no privilege enforcement.
- `<genrt/affinity.h>` exposes fixed CPU sets and immutable process-affinity queries.
- `<sys/reboot.h>` exposes Linux-compatible restart and power-off operations;
  the wrapper hides raw reboot magic values.
- `<time.h>` and `<unistd.h>` expose monotonic observation at EL0, relative
  and absolute monotonic sleeps, and `sleep`/`usleep` wrappers. The separate
  [calendar clock](c/aarch64/README.md#calendar-time) supports `clock_settime`,
  `time` and `gettimeofday` (`<sys/time.h>`). It starts at the Unix epoch
  on every boot and is not synchronized to an RTC.
- Shell line editing and command policy are userspace responsibilities.

Do not assume unimplemented OS services or raw flat-binary loading paths. Syscall changes
require an ADR, synchronized kernel/header updates, and exact contract coverage.
