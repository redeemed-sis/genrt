# Automated testing

## Gates

The common setup dispatcher installs the supported host packages and `rustup`
when it is not already available. Rust version and components remain sourced
from `rust-toolchain.toml`. Run the same workflow locally from the repository
root:

```bash
./scripts/setup/install-deps.sh
cargo xtask check
cargo xtask test-aarch64
cargo xtask ci
```

Supported host platforms, package lists, and manual setup are documented in
[`development/setup.md`](development/setup.md).

`check` covers formatting, xtask tests and clippy, userspace compilation,
initramfs verification, AArch64 linking, and the `.boot.text` post-link
invariant. It applies the production marker policy to both the kernel ELF and
the production initramfs; test image builders use a separate test-only entry
point. `ci` adds the default QEMU suite; the kernel's Rust host tests are a
separate command (`cargo test -p kernel --lib --locked`), not part of `check`.

Cases can be listed or selected explicitly:

```bash
cargo xtask test-aarch64 --list
cargo xtask test-aarch64 --case kernel-contract
cargo xtask test-aarch64 --case shell-contract --timeout-secs 30
cargo xtask test-aarch64 --case smp-boot
```

`--list` also shows `wake-profile-contract`. That diagnostic case is opt-in;
listing it does not mean an ordinary CI or release run used instrumentation.

## Fatal recovery

`cargo test -p xtask --locked` exercises the [power and ownership checks](../tests/arch/README.md).
The normal QEMU matrix covers process-local EL0 faults and explicit reboot
and poweroff. Use a separate negative run for a panic, never a successful
test-case expectation:

```bash
cargo xtask test-aarch64 --case kernel-contract
cargo xtask qemu-cmd --arch aarch64 \
  --initramfs tests/qemu/fixtures/initramfs/fixtures/known-content
```

Run the printed command without `-S -s` under a host timeout. The last
kernel build must still be the test-enabled kernel. With the default QEMU
`halt` policy the bogus archive must produce one kernel `ABORT|kernel|PANIC`
protocol record and no reboot. The timeout stops a parked guest; it is not
a passing exit code. For a separate reset check, set the [QEMU policy](../arch/aarch64/platform/panic.toml)
to `reboot` with `timeout_ms = 1000`, rebuild, and repeat with
`-action reboot=shutdown,shutdown=poweroff` replacing the printed action.
Expect the abort followed by a reset request. Restore the policy and rebuild.

For an SMP diagnostic, use the four-CPU `smp-userspace-contract` ELF, DTB
and CPIO. In [GDB](development/debugging.md) stop at `kernel_init_thread`
before the first EL0 launch. Set `thread apply all set $pc=0` and break at
`*exception_entry`. Each CPU must enter on a distinct SP and only one owner
reports the instruction abort. This is a throwaway guest, not a change to
the production kernel. Verify [Pi recovery](../arch/aarch64/platform/raspberrypi-3b-plus/README.md#panic-recovery)
on hardware separately.

### Raspberry Pi 3B+ watchdog recovery

On 2026-12-28 three RAM-only FITs, each with a single injected panic,
returned to U-Boot without manual reset. The Pi policy was `reboot` with
`timeout_ms = 3000`. UART timestamps measure time to the first U-Boot
banner, including firmware startup, not the watchdog countdown alone.

| Start of observation | FIT SHA-256 prefix | Time to banner |
| --- | --- | ---: |
| Ordinary `reboot` command | `fe0cebafe3` | 2.632 s |
| `Starting kernel`, panic after PM publication but before UART setup | `fa3f6d5a1e` | 5.766 s |
| CPU0 fatal diagnostic at `kernel_init_thread` entry | `d123d3edb1` | 5.755 s |
| CPU3 fatal diagnostic at `kernel_secondary_main` entry | `d4a6df1ceb` | 5.756 s |

The early case produced no kernel output. Both later runs reported the
expected hardware CPU, source location and policy. The ordinary FIT then
booted to a working shell with both microSD partitions mounted. The
physical `halt` policy was not tested.

## Test layers

`vfs-contract` uses a four-CPU kernel with the `qemu-test-vfs` feature and a
test-only userspace supervisor. Controlled mountpoint fixtures attach independent
writable/generated backend instances through the common VFS interface. Cases
cover mount-aware traversal and cwd, directory enumeration, bounded partial I/O,
shared fork offsets, exec inheritance, descriptor cleanup, cross-CPU access,
and blocking I/O while another process progresses. Deferred create, open,
truncate, and write stages check exact submission/resumption counts and final
contents across sleeps on the original kernel stack. Runtime backend operations
assert that IRQs and preemption are enabled. Component-limit tests reject
oversized names before mutation and enumerate the largest accepted name.
The test backend and fixtures are absent from production builds. Host tests
cover mount registration, seeking, synchronization, metadata and failures.
The [umask](../memory/decisions/ADR-0110-file-creation-mask.md) host test
checks file and directory modes and preservation across truncation. QEMU
exercises the public wrapper and process inheritance on the writable fixture.
Production userspace and shell cases remain regression checks.

[System identity](../memory/decisions/ADR-0111-system-identity.md) has host
checks for Git metadata, ABI layout, libc error conversion and boot file
parsing. Run `userspace-contract` for the raw and public interfaces,
`smp-userspace-contract` for concurrent hostname updates, and
`storage-contract` for production init and captured `uname` output.

For [account identity](../user/c/common/README.md#account-identity), host
checks compare the stock records with the kernel IDs and exercise the
four libc getters. The `accounts` case in `userspace-contract` reads both
records through Picolibc, checks read-only access and verifies identity
across fork and exec. It distinguishes missing names and IDs from a
database open failure with a full descriptor table.

For [configuration queries](../user/c/common/README.md#configuration-queries),
the native adapter test uses target Picolibc headers and the generated limits
with mock syscall transport. `userspace-contract` checks a one-CPU boot,
descriptor exhaustion, path lengths, errno and short buffers.
`smp-userspace-contract` checks four CPUs and the exact exec budget.
`storage-contract` queries a covered directory and a live FAT32 mount
without changing the position of an open file.

For [canonical paths](../kernel/src/fs/README.md#canonical-paths), kernel
host tests check search permissions, hidden bindings, FAT aliases, the
exact path limit and longer descendants after rename. The native adapter
test checks caller-owned storage, allocation failure and cleanup on error.
Run `vfs-contract` for ordered traversal and usercopy, `userspace-contract`
for descriptor exhaustion and `storage-contract` for nested mounts and
canonical FAT names. The storage guest checks device and inode identity
after a fresh lookup of the returned path.

For [symbolic links and special nodes](../kernel/src/fs/README.md#symbolic-links-and-special-nodes),
host tests retain an old link through replacement and check expansion
bounds. Run `vfs-contract` for the writable fixture and read-only namespace
checks, then `storage-contract` for FAT32 refusal and regular mknod.
Only the fixture stores symbolic links and inert special nodes.

[devfs](../kernel/src/fs/README.md#device-nodes) is covered by three QEMU contracts.
`userspace-contract` boots diskless and checks that `/dev` is a
distinct filesystem containing `console` and `uart0` character nodes.
The `devfs` step of `vfs-contract` exercises
`/dev/test-char` and `/dev/test-block`, including a blocked reader and peer
writer on different CPUs, raw and libc directory types, stat and device
numbers, dup/dup2/fork offsets, rejected mutations and captured `ls -l`.
The `raw-devices` step of `storage-contract` exercises production block nodes.
Host tests cover registration races, session release and staging reuse.

[procfs](../kernel/src/fs/README.md#generated-files) is checked without a
disk or custom providers in `userspace-contract`: enumerate the five files,
check metadata, read in seven-byte fragments, validate memory accounting
and reject namespace mutations. The four-CPU `vfs-contract` adds a copyout
fault and retry across aliases, rewind, binary reads, command validation,
authorization after fork and steady heap usage over repeated opens. Only
this test kernel registers `/proc/test-only`. Host tests exercise withdrawal
and replacement while open, large directory batches, multi-record streaming
and bounded commands that preserve the read cursor.

[Metadata ABI](../memory/decisions/ADR-0099-file-metadata.md) coverage:
`userspace-contract` calls all six public functions and raw operations,
including invalid inputs, advisory checks, UART and redirected descriptors.
`vfs-contract` checks full tables, dup/fork identity and unmodified cursors.
`storage-contract` checks pinned locations across a covering mount, distinct
volume IDs, allocation and truncate, and read-only access. It captures the
production `ls` stdout/stderr in bounded files and checks child status for
plain and long listings, including a FAT mtime seeded in UTC. Host tests use
non-default newc permissions and a preallocated file with zero logical length.

[Directory ABI](../memory/decisions/ADR-0100-directory-streams.md) coverage:
`userspace-contract` and both `storage-contract` boots enumerate the same
A, B and 255-byte name fixture on ramfs and FAT32 respectively. They check
exact fit, incomplete space, copy faults and retries, inode and cookie values,
independent opens, shared cursors, stream ownership, EOF and rewind. The
storage guest creates and removes files via directory FDs across mounts
without changing cwd. The host shell fixture compiles the actual stream adapter
with controlled records, counts refills and allocations, and injects bad
lengths, missing terminators and allocation failures. These counts describe
the fixture, not hardware timings.

Allocation-count host tests measure read/write after open/setup, including
first use, repeated calls, backend errors, zero-length requests, and growth
failure. They check retained open-state and buffer identity and growth only beyond
4096 bytes. These are allocator/lifetime assertions, not timing benchmarks.
The VFS contract now requires a complete 65573-byte transfer in one call,
validates later-page faults without partial output/offset consumption, and
rejects unrepresentable counts. No global 1024-byte usercopy limit remains.

```bash
cargo test -p kernel --lib --locked
cargo xtask test-aarch64 --case vfs-contract
```

`storage-contract` uses production block/FAT code and a four-CPU topology.
Its supervisor, configuration and two disks are test fixtures. The guest
compares mounted and raw views of the first disk and reads a known pattern
from `/dev/disk1p3`, including unaligned multi-batch reads, copyout failure
and EOF. The host verifies that the entire second image remains unchanged.
It checks mount traversal, host-seeded content, create/read/write/append/truncate,
multi-batch I/O, fsync, shared fork/dup offsets and concurrent independent append.
The [temporary creation host test](../tests/user/temporary.c) checks template
validation, exclusive creation flags, requested modes, collision retries,
exhaustion and error propagation. The [QEMU storage case](../tests/qemu/README.md)
exercises both public functions on writable and read-only FAT32.
Four-CPU `smp-userspace-contract` also runs the production initializer and
shell without a disk. `tmpfs-diskless` checks the mount report and concurrent
`mkstemp`/`mkdtemp` creation and cleanup. `tmpfs-lifecycle` in `storage-contract`
checks that tmpfs loses its marker on the same reboot that preserves FAT data.
[Anonymous and named mappings](../tests/qemu/user/shared_memory.h) run on
four CPUs before and after the stock init mounts `/dev/shm`. Two processes
exchange mapped bytes at different addresses and through file I/O. The
test also covers protection faults, fork, exec, unmap, unlink, quota
rollback and final unmount. The [SMP contracts](../tests/qemu/README.md)
exercise address-based waits, including registration races, selective
wakes, peer teardown and an SVC count for uncontended lock/unlock.
[Host tests](../kernel/src/fs/tmpfs/tests.rs) verify quota, rollback, sparse
tails, modes and final-close reclamation.
See [FAT measurements](storage.md#sequential-io-measurements) for the opt-in
Linux host benchmark and standalone board executable. Timing is not a CI gate.
It also copies the production sleep ELF to FAT, syncs it, and executes the
persisted copy on both boots. A truncated ELF must return ENOEXEC while the
existing process remains usable. VFS exec additionally crosses deferred Open,
Stat and Read callbacks, preserves inherited FD/cwd state, and succeeds with
a full process FD table. Host capture tests cover short reads, premature EOF
and cleanup.
It also runs the exact production shell with an FD-backed command file,
checks stdout truncate/append and readback through production utilities, and
checks redirected printf output. Literal Tabs also complete a mounted FAT path
for redirection and a file argument; their exact output files are verified.
The supervisor syncs the resulting files and the second boot reads them
without reissuing the shell script. The guest checks the redirected printf
prefix and suffix; the host checks the full bytes of four other text files.
The runner powers off and reaps QEMU, extracts/checks the persistent payload
with mtools, checks both FAT partitions, then boots the same disk with a
different configuration. Both configurations reside in initramfs `/etc/fstab`, not
on the disk; the exact production initializer mounts them before execing the
shell. Runtime checks cover invalid mount arguments, partition conflicts,
concurrent CPU requests, and pinned cwd/FDs across publication. The second
boot must find the existing payload and configured readonly nested partition.
The `dynamic-mounts` step captures the actual `mount` and `cat /proc/mounts`
output, holds a snapshot across removal, tests nested, cwd, directory and file
pins, and invokes `umount` by source and target. It checks fstab lookup,
`noauto`, repeated `mount -a`, concurrent removals and repeated claim reuse
after a write without fsync. The separate `vfs-contract` injects one failed
final synchronization in a test instance. Host tests inject FAT clean-bit
and device barrier failures, including concurrent access during a paused flush.
For hardware use the separate [Pi DATA procedure](../arch/aarch64/platform/raspberrypi-3b-plus/README.md#clean-data-unmount-check);
QEMU disk checks cannot establish microSD behavior.
It also checks cross-CPU operations on both volumes sharing
the controller. Host checks repeat after that boot. Install `dosfstools`, `mtools` and
GNU `timeout`; logs and checksum are retained under the case artifact directory.
See [storage](storage.md) for commands, budgets and verification limitations.
The backend retains resident FAT and canonical file handles across operations;
host tests separately cover metadata freshness, confirmed partial progress,
FSInfo publication and non-I/O close. FAT-library allocations are permitted;
generic reusable-staging allocation tests remain unchanged.

`kernel-contract` and `user-fault` use kernels compiled with scenario-specific
`qemu-test` features. Their coordinators test CPU0 identity, per-CPU scheduler
context ownership, scheduler/timing/mailbox behavior, and exact user-fault
classification.

`smp-boot` uses a dedicated test kernel and a four-CPU DTB/QEMU topology. CPU0
starts each secondary through PSCI; the coordinator validates unique hardware
identities and bootstrap stacks, stable logical bindings, CPU0-only device
  routing, all registered scheduler contexts online with local idle ownership,
  pinned CPU1/CPU2 barrier workers, timer round-robin of two non-yielding CPU1
  workers, targeted scheduler-IPI preemption of a busy CPU and wake from CPU3
  idle, a controlled single-edge coalescing batch, cross-CPU mailbox/join
  completion, routing isolation, absence of polling quanta, and explicit local
  timer deadlines on every CPU. It does not claim normal device IRQ or
  userspace participation on secondary CPUs.

`userspace-contract` and `shell-contract` use the production kernel with a
test-only initramfs. `/init` is a supervisor that performs
`fork -> execve -> waitpid`; only the supervisor can report terminal success.
Descriptor cases cover dup/dup2, closed/reused stdio, shared offsets, invalid
and exhausted tables, replacement, slot-local FD_CLOEXEC and successful
versus failed exec. Initial stdio uses ordinary terminal opens; raw UART
sessions are private to the acquiring image. The nonce challenge
checks real blocking input independently of the descriptor number.
The exact production initializer also runs against a controlled fstab whose two
mount requests fail without a disk; shell exec and normal child exit must still
succeed. Host initializer tests check individual/all failures, continued entry
processing and the corresponding stderr warnings.
The shell case uses the production shell ELF and test-only helper commands. A
host-generated nonce verifies UART RX, blocking stdin wakeup, argv propagation,
and command execution without depending on prompts or human-readable output.
It also feeds CSI/SS3 arrows, Tab, Backspace, both Alt+Backspace encodings, and
partial/unknown escape sequences through paced UART input. Test helpers assert
argv/cwd for mid-line editing/submission, history/draft cursor restoration,
wrapped edits, duplicate suppression, ring overflow, absolute/relative/parent
paths, argument completion and preserved suffixes. Missing and ambiguous
matches and repeated listing remain covered. A 19-argument command with a
260-byte word tests growth through fork and exec. Host tests additionally
model finite-height 12- and 80-column screens, multi-screen commands, scrolling,
delayed wrapping, stale-tail clearing, and cursor restoration.
Completion-only `/bin` aliases,
a directory, and a text file exist solely in the controlled shell image and
carry explicit test provenance. The product invocation remains the exact
manifest-declared shell; the fixture names do not become production contracts.

`smp-userspace-contract` also uses the production kernel, with a four-CPU DTB
and a dedicated supervisor. It checks one-shot child placement, replacement and
reset, preservation across bounded fork exhaustion, exact self and child
affinity masks, affinity preservation across exec, remote exec, remote fault,
cross-CPU wait/reap, and production `taskset` placement. The single-core
`userspace-contract` checks `/init` on CPU0, invalid affinity arguments,
`taskset` parsing and lifecycle failures, and exact product invocations. It
also verifies normalized monotonic observation and resolution, relative and
absolute sleeps, conversion errors, peer progress, and `/bin/sleep` argument
handling. The SMP suite executes an absolute sleep on CPU2 and checks that
wakeup preserves affinity.

The [child wait](../user/c/common/README.md#waiting-for-children) case
`wait-any` runs four fork/exec batches on CPUs 1 and 2. The first batch
reaps CPU2 by PID, keeping CPU1 uncollected during the sibling check.
Later batches accept either order. The parent must receive each PID
exactly once, including after a failed status write check. The supervisor
also rejects stale PIDs, groups and `WNOHANG`.

For [process termination](../user/c/common/README.md#abnormal-termination),
`cargo xtask check` uses the target wait macros on the host. The
`smp-userspace-contract` supervisor calls `abort()` and `raise(SIGABRT)`
in children on CPUs 0 and 3. It checks status, skipped exit handlers,
repeated slot reuse and rejection of unsupported signals. The single-CPU
suite reopens the exclusive UART after abort and runs the production
`taskset` with an aborting child.

The SMP [userspace heap case](../tests/qemu/user/heap.h) queries the
post-startup break, tests invalid increments, grows by one byte and then multiple pages,
uses heap memory for usercopy and checks shrink/regrowth zeroing. A CPU2
child checks eager copying, independent growth, rejection of a malformed
ELF and reset on successful exec. Separate children must fault on heap
execution and on reading a just-unmapped page. `kernel-contract` crosses
an L3 boundary and `user-fault` terminates with live pages; both compare free
frame counts before spawn and after reap. [Host VM tests](../kernel/src/memory/vm/regions/tests.rs)
exhaust a small frame pool and grow into an occupied page. They check that
rollback preserves data and existing mappings, and that fork copies the
bytes into private frames. Only QEMU exercises the AArch64 page tables here.

The [allocator host test](../tests/user/malloc.c) runs in `cargo xtask check`
with renamed allocation symbols, a mock program break and injected TLSF
pool-registration failure. It checks rollback, alignment, reuse, coalescing,
zero sizes, overflow, resizing and TLSF integrity across multiple pools.
`cargo xtask test-aarch64 --case smp-userspace-contract` checks the actual
CRT, initial 64 KiB reservation, arguments and immediate allocation in main,
OOM preservation, independent fork on CPU2 and fresh state after exec.
The [failure fixture](../tests/qemu/user/heap_failure.c) substitutes `brk`
at link time to require exit 125 before main. A separate
[`exec-arguments` case](../tests/qemu/user/smp_api_supervisor.c) checks
`E2BIG` for one excess byte, then execs with exactly 64 KiB of arguments
and environment. It probes the guard, writes at the bottom of the separate
64 KiB working stack and checks that fork isolates stack and argument writes.

For an additional host check with Clang's address and undefined behavior
sanitizers, run from the repository root:

```bash
cargo xtask check
clang -std=c11 -D_GNU_SOURCE -O2 -g -Wall -Wextra -Werror -ffreestanding -fno-builtin \
  -Itarget/user-support-host/include -Iuser/c/include \
  -fsanitize=address,undefined -fno-sanitize-recover=all \
  -Dmalloc=genrt_malloc -Dfree=genrt_free -Drealloc=genrt_realloc \
  -Dmemalign=genrt_memalign -Dposix_memalign=genrt_posix_memalign \
  -Daligned_alloc=genrt_aligned_alloc \
  -Dcalloc=genrt_calloc -Dbrk=genrt_brk -Dsbrk=genrt_sbrk \
  -Wl,--wrap=tlsf_add_pool user/c/common/malloc.c user/c/third_party/tlsf/tlsf.c \
  tests/user/malloc.c -o target/user-support-host/malloc-sanitized
ASAN_OPTIONS=detect_leaks=1 target/user-support-host/malloc-sanitized
```

LeakSanitizer can detect leaked host allocations, not individual TLSF blocks
inside the emulated heap. The allocator tests check pool integrity separately.

The public monotonic clock reads CNTPCT at EL0, without a syscall. Tests bracket
raw clock observations with fast readings on CPU0 and CPU2, compare resolution,
check normalized monotonic values, and isolate an invalid non-NULL fast-output
pointer in a child. Raw clock syscall tests still require EFAULT for invalid
buffers. Guest build checks require counter instructions and forbid SVC in
the EL0 clock object. Its only allowed external references are `errno` and
the separate `genrt_realtime_read` adapter.

The [calendar clock](../user/c/aarch64/README.md#calendar-time) is tested
without an RTC or the host's current date:

- `cargo test -p kernel --lib --locked` advances a controlled counter across
  two settings and checks second carry, overflow and unchanged timer programming.
  `cargo xtask check` covers Picolibc selectors, microsecond truncation and
  syscall errors in the [host adapter test](../tests/user/time.c).
- `smp-userspace-contract` checks `time`, `gettimeofday` and `clock_gettime`
  after 2038, the UTC year-2000 boundary and invalid updates. CPUs 0 and 1
  acknowledge 128 pairs of forward and backward changes and bound each
  timestamp against elapsed monotonic time.
- `smp-boot` gates the CPU3 setter on CPU0 blocking in `clock_nanosleep`.
  The child verifies it changed wall time before the original absolute
  deadline. The parent verifies it did not wake early and sees the change.

`kernel-contract` runs a sole EL0 probe with 32 sleeps per process lifetime.
Test-only counters require 32 direct idle handoffs and exactly two hardware
TTBR0 writes (initial activation and terminal detach), with full frame return
after each of three reaps. Pure host tests cover fixed expired-buffer transfer,
direct-wake wait consumption, stale tokens, and existing/remote peers. Existing
wait races, RR, preemption, process isolation, and SMP sleeps remain gates.
Publication polling samples time before readiness, so a coordinator preempted
between observations does not reject an already published token or mailbox
waiter using a stale condition. The 250 ms publication deadline is unchanged;
mailbox failures retain worker stage and iteration diagnostics.
Timer-preemption peers wait on a dedicated mailbox until their phase starts;
inactive peers do not add periodic timer wakeups to the publication scenarios.
The deferred-wakeup setup retries at most eight times if the worker's deadline
passes before preemption exclusion is established; deferred-wakeup assertions
run only after a future deadline is observed under that guard.

`syscall-boundaries` exercises raw, unaligned input and output buffers across
mapped page boundaries, rejects readonly and partially out-of-range buffers
before any write, and verifies unknown-syscall child termination without
breaking the parent. Kernel host tests exhaust word alignments and byte tails,
bounded copy sizes, page crossings, and destination guards. Use
`cargo xtask test-aarch64 --profile release` to run contracts with optimized
userspace code; debug uses `-O0`, release uses `-O2`. Both link the same
size-optimized [Picolibc runtime](../user/c/common/README.md).

The `support-library` API case exercises Picolibc string/memory operations,
option parsing, floating-point and 64-bit formatting, and compiler builtins.
Guest checks cover constructors, environment inheritance, fork isolation
and fresh state after exec. The FAT32 scenario checks file-backed stdio,
including `fdopen`, `getline`, positioning, error indicators, repeated
`fflush(NULL)`, exit handlers and destructors, and the `_exit` bypass.
Host checks cover translation of syscall results, errno, flags and clocks,
and strict decimal conversion. Protocol markers stay out of production.
`tests/user/shell_input.c` additionally checks the production editor's
state transitions, cursor/draft positions, allocation failure, line/history bounds, CRLF,
escape resynchronization, completion prefixes/suffixes and capacity edges, plus
deterministic mixed-byte input. The shell host fixture streams more than 100
entries and checks fd cleanup on errors and repeated completion without a
candidate-count cap.
These host tests run in `cargo xtask check` without AArch64 syscall transport.
`tests/user/rtbench.c` executes the actual utility measurement and reporting
with controlled public clock observations, sleep transport, and wrapped output.
It checks exact elapsed
TET/release latency, strict overrun equality, unchanged absolute releases when
multiple periods behind, final sleep and timespec boundaries, all 10001 rows,
workload results, checked sums/horizons, CLI rejection before clock observation,
malformed/backwards timestamps, and syscall/output failures. No production
test conditionals or protocol markers are required.
Host and QEMU CLI checks reject the withdrawn `-C` option, including `-CC`.
The former syscall number 19 follows the unknown-call policy: its child process
is terminated without breaking the parent. Production rtbench execution and
full/focused profiling contracts use POSIX absolute sleep.

[programs.toml](../user/c/programs.toml) declares both production programs
and their basic invocations. xtask generates the argument and stream tables
and the expected protocol records. One shared runner in `storage-contract`
executes all 69 selected sbase programs; grouped VFS, storage and userspace
cases test OS behavior. Shell checks remain interactive, not a script per
command. Run `cargo xtask sbase-check` for the separate 97-command
[compatibility report](sbase.md#compatibility-report).

Production boot logs and release initramfs contents are not test APIs. Reaching
the userspace supervisor proves the boot, scheduler, initramfs, ELF, EL0, and
syscall path. A guest that remains silent until the deadline times out; early
QEMU exit or serial closure fails without waiting for that deadline. Inspect
the case log to distinguish these outcomes.

## VFS object verification

For [issue #47](https://github.com/redeemed-sis/genrt/issues/47), the
[host tests](../kernel/src/fs/fat/tests.rs) race first opens through FAT
aliases after eviction, check common metadata and separate positions, and
verify slot reuse after deletion. A warmed directory batch allocates nothing
for its children. This does not include loading a cold FAT directory.

In four-CPU QEMU, `storage-contract` enumerates 17 directories of 256 files
each. It opens all 4352 files through directory descriptors, compares
`d_ino` against `fstat` and reads the seeded byte. The persistence boot
repeats enumeration and opens both endpoints in every directory. The host
checks both volumes with `fsck.fat -n` after each boot.
`vfs-contract` monitors deferred calls through already open descriptions:
creation publishes an empty file once; only reopening it with `O_TRUNC`
needs a truncate callback.

**Raspberry Pi 3B+: not run for #47.** Earlier board results below predate
the object model. The remaining check on writable DATA is to create a
temporary directory, list it, copy and read back a file, execute a copied
ELF from that directory and remove only the temporary entries.

## Descriptor readiness

- `cargo test -p kernel --lib --locked` covers deduplication, stale wake
  snapshots, shared status flags and readiness during an exclusive transfer.
- `cargo xtask test-aarch64 --case smp-boot`: `direct-waits` exercises
  WaitSet without descriptors, including competing notifications before
  commit, timeout cleanup and mixed single/multiple-source consumers.
- `cargo xtask test-aarch64 --case userspace-contract` exercises the public
  Picolibc interface on the production kernel, including invalid and ignored
  entries. No extra production device is installed.
- `cargo xtask test-aarch64 --case vfs-contract`: the
  [poll scenario](../tests/qemu/user/poll_case.h) uses independently
  controlled testfs streams on two mounts. A remote peer forces spurious
  wakes only after both subscriptions are visible. It also publishes input
  without notifying a blocked task to exercise the final scan on timeout.
  Checks include multiple masks for one target, shared flags through
  fork/dup, atomic append selection,
  bad arrays, repeated timeouts, partial progress and terminal conditions.
  The separate devfs step observes a block device without advancing it.

## Blocking VFS verification

The four-CPU `vfs-contract` checks kernel stack headroom after the deferred
mutation workers finish. The smallest untouched stack prefix across thread
slots must be at least 4096 bytes. The diagnostic watermark for issue #40 was:

| QEMU profile | Stack bytes | Most used | Least unused |
| --- | ---: | ---: | ---: |
| Debug | 65536 | 26728 | 38808 |
| Release | 32768 | 12744 | 20024 |

This samples the test workload, not the FAT32 path or a worst-case bound.
The checkpoint result, not the printed counts, determines pass/fail.

On a physical Raspberry Pi 3B+, the agent RAM-booted the production FIT via
TFTP (SHA-256 `b0a724aa0b2b0e3f73f06d9cd238ea54a4022f705ad7f97c7cc70b31906edb30`).
`recv` wrote the 23736-byte release `echo.elf` to FAT32 under
`/mnt/disk/DATA`. Execution from that partition printed `VFS40_OK`.
The YMODEM download via `send` matched the original byte for byte. The temporary
file was removed; the boot partition was unchanged.

After the transfer, `taskset 3 rtbench -p 7000 -n 5000 -o 300` completed
5000 steps with zero overruns and result 1500000. Release latency averaged
1533 ns (maximum 5552 ns); TET averaged 569 ns (maximum 625 ns).
This was a separate run, not a measurement under concurrent I/O.

## Direct kernel switching

The post-link check rejects kernel SVC instructions. `smp-boot` exercises
thread and timer-IRQ producers, competing condition waiters, timeout and
late completion. A test peer runs during each preempted waitpid. In
`preemptible-waitpid` the first child on CPU1 waits for an exact join.
The second child on CPU2 cannot exit until the parent blocks in `wait()`.
The parent must collect CPU2 first, then CPU1 by PID, then get `ECHILD`.
A separate exact join checks abort. The last `wait(NULL)` enters selection
only after CPU3 publishes its exit. These gates check state, not elapsed
time. A stack sentinel and one handler entry per call check suspension
without replay. See [ADR-0093](../memory/decisions/ADR-0093-direct-kernel-switching.md).

Test-only stack fill scans sampled the following high-water marks (bytes)
after worker joins. The tests require 4096 bytes of remaining margin.
These are samples, not stack bounds. The debug kernel scenario exceeded
the old 32768-byte capacity; release retains that capacity.

| QEMU configuration | Capacity | kernel-contract | smp-boot |
| --- | ---: | ---: | ---: |
| Debug | 65536 | 33928 | 26088 |
| Release | 32768 | 12184 | 12616 |
| Release with wake-profile | 32768 | 12216 | 12616 |

### Raspberry Pi 3B+ comparison for issue 39

Agent-run on the same board, CPU3, release FITs loaded into RAM over TFTP.
Compare five ordinary runs per image and, separately, three instrumented
runs per image. All returned `result=3000000`.

```text
taskset 3 rtbench -p 7000 -n 10000 -o 300
taskset 3 rtbench -p 15000 -n 10000 -o 300 -P
```

| Metric | abcfdd3 | Direct switch |
| --- | ---: | ---: |
| 7 us release average / maximum (ns) | 1499 / 8781 | 1543 / 11385 |
| 7 us overruns / 50000 steps | 5 | 5 |
| 15 us profiled release average / maximum (ns) | 3061 / 11354 | 3088 / 11511 |
| 15 us profiled overruns / 30000 steps | 0 | 0 |

Averages are medians of run averages. Maxima include startup. Each ordinary
run had one overrun. All instrumented cycles were complete idle wakes with
no early returns or losses. Both median averages and both observed
maxima increased. This measures periodic release latency,
not isolated switch cost, a guaranteed 7 us period or worst-case latency.

Measured FIT SHA-256, in ordinary and instrumented pairs:

```text
abcfdd3         b19b02f8a90deca19f70dc8a595c056ae98d27d236a934ce7954c1f9e604ad69
abcfdd3 profile a82c6cdf4184afbbcdbcc2b08fc658e6f8d0f424facd2ba26a2874c8de213f92
direct          0bfe1980cf7989f6c52a80fb61bbf091b9f81e55e87bb2aeea38e37a4e2e5050
direct profile  d8c9f90880d184e87c32f15391ff18de89d73a327cbcc2be2bbcc380636b9240
```

## Device interrupts

The [registry tests](../kernel/src/irq/tests.rs) check separate instances,
shared/exclusive admission, storm containment and teardown during a callback. The
[Pi mocks](../tests/arch/README.md) check real cascade decoding. On QEMU,
`kernel-contract` delivers a [second SPI](../tests/qemu/README.md#test-layers)
through the GIC, independently of console IRQs. `smp-boot` repeats the probe
from CPU1 with delivery on CPU0. The shell and
[YMODEM](../tests/qemu/README.md#binary-uart-interoperability) exercise UART
RX and TX. The `raspi3b` emulator smoke covers PL011, CPU2 echo, CPU3 sleep
and poweroff, not the physical board or mini UART wiring.

This [#37](https://github.com/redeemed-sis/genrt/issues/37) QEMU comparison
used the exclusive registry, before shared handlers and remote control.
For QEMU, run
`cargo xtask run-aarch64 --profile release --cpus 4 --wake-profile` and
repeat `taskset 3 rtbench -p 1000000 -n 1000 -o 300 -P` three times per boot.
QEMU 11.1.4 `virt`, diskless; comparison against `acbf2ee`. Times below are
the median of three run averages (ns), including startup.

| Metric | Before | Registered IRQs |
| --- | ---: | ---: |
| Deadline to timer IRQ entry, signed | 45321 | 43861 |
| Timer IRQ entry to acknowledge | 4435 | 4042 |
| Userspace release latency | 69278 | 66636 |
| Highest release sample across runs | 2382592 | 1433408 |
| Total overruns / 3000 steps | 2 | 1 |

Release averages ranged from 64660 to 79602 ns before and 44122 to 69508 ns
after. The ranges overlap; host scheduling and emulation prevent attributing
the difference to the change. All recorded cycles were complete idle wakes,
not measurements of UART handler cost. This is not a hardware timing bound.

### Raspberry Pi 3B+ comparison for issue 37

Release FITs were loaded into RAM over TFTP with the same initramfs.
On CPU3, run `taskset 3 rtbench -p 7000 -n 10000 -o 300` five times per
ordinary image. On separate `--wake-profile` images, run
`taskset 3 rtbench -p 15000 -n 10000 -o 300 -P` three times each. Times
are in ns; averages are medians of run averages, maxima include startup.

| Metric | acbf2ee | Exclusive registry | Shared-capable registry |
| --- | ---: | ---: | ---: |
| 7 us release average / maximum | 1422 / 9667 | 1443 / 8260 | 1506 / 8209 |
| 7 us overruns / 50000 steps | 5 | 4 | 5 |
| 15 us profiled release average / maximum | 2965 / 25990 | 2910 / 10208 | 3056 / 13385 |
| 15 us profiled overruns / 30000 steps | 3 | 0 | 0 |
| Profiled deadline to IRQ entry, signed average / maximum | 3 / 8229 | 0 / 156 | 0 / 2656 |
| Profiled IRQ entry to acknowledge average / maximum | 258 / 3645 | 260 / 1145 | 311 / 937 |

No profile records were incomplete or lost. The shared-capable build had
one overrun in each 7 us run; summaries do not identify the step. Its median
release averages increased versus the exclusive build. These runs do not
isolate a cause, measure simultaneous shared devices or establish a safe period.

On both ordinary registry builds, YMODEM round-tripped 262161 bytes through DATA
at 115200 baud with matching SHA-256. Text mode resumed and `taskset` ran
`sleep 0.1` on CPU1, CPU2 and CPU3. Transfer and timing runs were separate.
Only the firmware-selected serial port was exercised on this board.

FIT SHA-256:

```text
35599c0da4cf8b4c85a2e6fb30f19816d2284611e185f373864bbabddf0fc0a5  acbf2ee
7000ed3511d3684c508d1f52040614cfa641e5283198b3665b940219bff35f52  registered
2ca49d7da38b0fd42c34289a670e54036e92801d38d2d4e68201f8f34609a649  acbf2ee-profile
936f9ed7b066e3760685a7aa9e03cdfc0ed9ee64e49e6a946cc497f4f766c540  registered-profile
b19b02f8a90deca19f70dc8a595c056ae98d27d236a934ce7954c1f9e604ad69  shared
a82c6cdf4184afbbcdbcc2b08fc658e6f8d0f424facd2ba26a2874c8de213f92  shared-profile
```

## EL0 FP and Advanced SIMD

`cargo xtask ci` checks the kernel disassembly and runs the debug contracts.
Repeat the two relevant QEMU contracts with optimization:

```bash
cargo xtask test-aarch64 --profile release --case kernel-contract
cargo xtask test-aarch64 --profile release --case smp-userspace-contract
```

- `kernel-contract` queues an SGI for a sole EL0 probe. For each of three
  lifetimes it requires at least one lower-EL IRQ, 32 direct idle wakes,
  32 user-bank saves and 33 restores (including initial dispatch). Raw
  clock SVCs, the no-switch IRQ and kernel endpoints add no transfers.
- `smp-userspace-contract` runs FP32, FP64 and NEON arithmetic on CPUs 0-3.
  It compares both halves of all 32 V registers plus FPCR/FPSR across
  local and remote fork, competing CPU0 loops, raw clock reads, sleep,
  waitpid and failed exec. Both CPU0 processes must install their patterns
  before a shared deadline and keep them live until it passes without a
  syscall, requiring preemption. The assembly entry captures initial and
  successful exec state before the C compiler can reuse registers.

For a negative admission check, use the [QEMU debugger](development/debugging.md).
In `fpsimd::init_local` stop immediately after `mrs Xn, ID_AA64PFR0_EL1`.
In the destination register set bits 23:16 to ones (for example,
`set $x8 = $x8 | 0xff0000` if the compiler chose X8). CPU0 must stop before
`kernel_main`. In a separate SMP run skip the first hit and inject on a
secondary; it must publish `kernel_fail_secondary_cpu_startup` and enter
fatal recovery instead of `kernel_secondary_main`. This injects the reported
features, not a CPU model.

### Physical comparison for issue 33

See the [Pi fixture instructions](../tests/arch/fpsimd/README.md) for
the exact builds, test commands, measurement boundaries and controls.
Compare the unmodified baseline, the same source relinked with section GC,
and the FP/AdvSIMD kernel. Keep one scalar benchmark binary across all
three builds. Use ordinary kernels for raw clock SVCs and rtbench, and
separate instrumented kernels for no-switch IRQs and committed handoffs.

On 2026-12-21 the candidate passed `fpcheck` on a physical Raspberry Pi
3B+ (revision `a020d3`, four cores). The shell launched it on CPU0; the
probe checked FP32, FP64, NEON and register ownership across preemption,
blocking, fork to CPUs 0-3, failed exec and successful exec. The
`pi-fpsimd` producer reported both lifecycle PASS and suite DONE/PASS.

The test images were RAM-booted via TFTP from U-Boot 2026.07 with CRC
verification. The board and boot media were unchanged. Toolchain: rustc
1.95.0, Clang/LLD 23.1.7 and mkimage 2026.10, release profile, no
`wake-profile`. The shell waited on CPU0; the measured workload ran on
CPU3. The physical counter ran at 19.2 MHz (52.08 ns per tick).

**Ordinary kernels.** Boot order: before, after, GC, GC, after, before.
Each boot ran three pairs of `latency svc` and
`rtbench -p 15000 -n 10000 -o 300`. The table gives mean / observed
maximum in ns. Deltas compare after with the original baseline. The GC
control also allows a comparison at identical linker flags.

| Metric | Before | GC only | After | Change, mean / max |
| --- | ---: | ---: | ---: | ---: |
| Raw clock SVC | 365.78 / 937.50 | 356.38 / 885.42 | 364.89 / 937.50 | -0.24% / 0.00% |
| Release latency | 1348.83 / 5625 | 1362.83 / 6980 | 1376.67 / 5521 | +2.06% / -1.85% |

Each cell covers 60,000 observations. Release means average the six
integer SUMMARY means. The empty counter pair averaged 13.3-13.4 ns, not
subtracted. Clock SVC p50/p95/p99 in ticks (median of run percentiles)
were 7/8/8 before, 7/7/7 for GC and 7/7/7.5 after. At identical linker
flags the candidate added 2.39% to mean SVC time and 1.02% to mean
release latency relative to GC alone.

Disassembly showed a call to `context::syscall_request` in the candidate
where the baseline inlined argument extraction. As a separate control,
forcing `#[inline(always)]` on that function in the disposable candidate
and repeating three pairs gave a 366.74 ns mean SVC and 1460.33 ns mean
release latency. It did not recover the GC-only timing. The production
code keeps the compiler's choice; these builds also differ in code layout.

An additional `-v` run on each first boot retained all 10,000 STEP rows.
Percentiles use nearest rank. All 21 main comparison runs returned
3000000 with zero overruns.

| Release (ns) | Mean | p50 | p95 | p99 | Max | Max for STEP 2..9999 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Before | 1324.75 | 1302 | 1354 | 1354 | 5364 | 1562 |
| GC only | 1369.47 | 1354 | 1407 | 1407 | 5000 | 1511 |
| After | 1390.75 | 1407 | 1407 | 1407 | 5677 | 1615 |

All three trace maxima occurred at STEP 1, the first scheduled wakeup.
The traced mean rose 4.98% and maximum rose 5.84%. Only one sample per
trace exceeded 2 us. These observations are not worst-case bounds.

**Instrumented kernels.** Boot order: before, after, GC. Each reported
1,200,126,000 Hz for ARM at boot; frequency and temperature were not
monitored continuously. Three repetitions of `latency irq`, `latency idle`
and `latency rr` per image gave 30,000 self-IPIs, 30,000 block/resume
pairs and 897 preemptive user switches. A preliminary unpaced run counted
9,999 IRQs for 10,000 requests. A mailbox bit cannot count repeated posts;
the final series spaced requests in EL0 and required exact counts.

Mean / maximum in ns from ordered counter probes, including startup.
The IRQ interval covers lower-EL entry after x0/x1 preservation through
dispatch, not delivery or ERET. Switches cover saving the frame, restoring
the selected frame and activating its address space, not task selection.

| Interval | Before | GC only | After | Change, mean / max |
| --- | ---: | ---: | ---: | ---: |
| IRQ, no switch | 346.58 / 885.42 | 346.07 / 1041.67 | 333.42 / 989.58 | -3.80% / +11.76% |
| User to idle | 201.49 / 625 | 208.13 / 833.33 | 248.23 / 989.58 | +23.20% / +58.33% |
| Idle to user | 197.45 / 312.50 | 209.65 / 364.58 | 277.43 / 468.75 | +40.51% / +50.00% |
| User to user | 627.44 / 1197.92 | 645.67 / 1041.67 | 770.80 / 1197.92 | +22.85% / 0.00% |

| Median of run p50/p95/p99 (ticks) | Before | GC only | After |
| --- | ---: | ---: | ---: |
| IRQ, no switch | 7/7/7 | 7/7/7 | 6/7/7 |
| User to idle | 4/4/4 | 4/4/5 | 5/5/5 |
| Idle to user | 4/4/4 | 4/5/5 | 5/6/6 |
| User to user | 12/12/13 | 12/13/14 | 15/16/16 |

The no-switch IRQ maximum increased by two ticks. Per-run maxima were
17/16/12 ticks before and 19/10/11 after, with unchanged p99. The GC
control reached 20 ticks without any FP support. The linked IRQ vector
and normal dispatcher entry have the same instruction sequence apart
from addresses. These samples do not isolate the cause of the rare peak.

Real switches now transfer 528 bytes per user endpoint. With identical
linker flags, mean handoff time increased by 40 ns for save only, 68 ns
for restore only and 125 ns for both. These are differences between
instrumented kernels, not isolated instruction costs. Do not add them to
ordinary rtbench release latency: submission precedes the deadline.

Finally the stock candidate FIT, with its own production userspace and
no fixtures, booted to the shell. One run of the same CPU3 rtbench command
gave 1370 ns mean and 5573 ns maximum release latency with no overruns.
This smoke check is separate from the matched scalar comparisons.

## FAT32 mutation validation

Host FAT tests exercise detached handles, short aliases, inode reuse
protection, long paths after directory moves, failed mutations, storage
reclamation, zero extension and sync errors across mounted instances.

The four-CPU `storage-contract` checks directory creation races, mountpoint
protection and persisted namespace changes. Its `file-lifecycle` case uses
production libc calls to unlink open files, reuse names, move cwd, replace
a destination during cross-CPU opens, truncate, check zero fill and sync.
A second QEMU boot checks the resulting names and bytes. The host extracts
`LIFE.BIN` with mcopy and checks both partitions with `fsck.fat -n`.

The `file-metadata` case sets realtime, changes a renamed file via both a
dirfd and the original FD, and exercises unsupported changes and read-only
mounts. The second boot checks its bytes, mode, owner, UTC access date and
rounded mtime before reusing the name and modifying the detached inode.
The host FAT test compares raw entry bytes, including unrelated attributes.
The `vfs-contract` creation-mask case checks that chmod ignores umask and
that a nanosecond-capable backend can retain both times independently.

Physical Pi verification of [these lifecycle changes](storage.md#file-lifetime-and-recovery)
is pending. Repeat with temporary files on writable DATA, sync, reboot,
check persisted contents and inspect the unmounted partition with fsck.
Earlier board runs below are not evidence for these operations.

## Binary UART transfer

For binary UART verification (including length and SHA-256), see the
[transfer guide](uart-transfer.md). `cargo xtask check` compiles the production
C packet handlers with short-I/O adapters, pairs them with real lrzsz peers,
and exercises corruption, retransmission, cancellation and storage errors.
The userspace QEMU contract checks raw descriptor ownership and lifecycle.

### Terminal identification

For [#53](https://github.com/redeemed-sis/genrt/issues/53), run
`cargo test -p kernel --lib --locked` and `cargo xtask ci`. Host tests pin
the original description across slot replacement and check the boundary
where raw bytes and the first CR of a text newline fill one IRQ batch.
They also split a newline at the FIFO boundary and enqueue stderr output
before stdout's LF drains, checking that both opens share one TTY cursor.
The [QEMU contracts](../tests/qemu/README.md) check the three libc queries
on inherited, redirected, closed and reused descriptors, including while
a reader sleeps or the raw endpoint owns the line. The separate
[wire harness](../tests/qemu/README.md#binary-uart-interoperability)
checks one command echo and one redirected line, both with exactly one
CRLF, then transfers binary files and checks recovery. The userspace and
VFS cases passed in debug and release. The release wire run matched
downloads and offline FAT contents through 262,161 bytes.

### Terminal identification on Raspberry Pi 3B+

The hardware results below describe the images tested at the time. For a
read-only file on current images, use `/etc/hostname` instead of the former
`/etc/banner`. The [UART demo](demo.md) shows the current shell.

On 2026-12-30 the physical board booted the production FIT from RAM via
TFTP before and after the TTY became the transport client. The final FIT
had SHA-256 `d784d6be918cf580f8701aaadba1b9bedd001fe0f440ec2c72ef55164419f642`.
U-Boot verified all three components. UART capture at 115200 8N1 showed
`echo TTY53 > /dev/console` once and `TTY53` once, each ending in CRLF.

An external probe linked against the release userspace libraries made a
[YMODEM round trip](uart-transfer.md) through writable DATA using `recv`
and `send`. All 31,848 bytes matched (SHA-256
`c54451fccba2d3820fc839f4efeebcdae650048d9bc95cf0b91e1403822cece1`).
Running it with `taskset 3` verified:

- All three queries identified stdio, an independent open and a duplicate.
  Replacing stdout with `/etc/banner` via `dup2` gave `ENOTTY`; restoring
  the duplicate restored the name. A closed FD gave `EBADF` and a short
  name buffer gave `ERANGE`.
- During exclusive raw ownership, the raw FD gave `ENOTTY` while the console
  retained its name, lost write readiness and returned `EAGAIN` on a
  nonblocking read. Raw output stayed ready. A second raw open gave `EBUSY`.
- Last close restored console readiness. `echo after53 > /dev/console`
  succeeded, the temporary ELF was removed and the shell remained usable.
  The boot partition was not modified.

### Devfs UART verification

- Host: both directions passed with real lrzsz peers from 0 to 262,145
  bytes. Tests also rejected a regular file as the transport without
  modifying it, and refused readiness arriving after the acquisition deadline.
- QEMU: debug CI and release userspace and VFS contracts passed. The
  [release wire test](../tests/qemu/README.md#binary-uart-interoperability)
  verified terminal redirection, `send /etc/banner`, binary uploads to DATA
  and downloads through 262,161 bytes, offline FAT32 hashes, cancellation,
  timeout, shell recovery and execution of an uploaded ELF.

### Devfs UART on Raspberry Pi 3B+

On 2026-12-27 the physical board booted the release FIT from RAM via TFTP
(SHA-256 `fe0cebafe3f9e2f9269b1cc9396e5076b6ef0c3812cf5aba37176e467bdc4b14`).
With picocom and lrzsz at 115200 8N1, 98,305 bytes (384 repetitions of
0..255 and a final 0x1a) round-tripped through writable DATA byte for byte.
`send /etc/banner` also matched. Cancelling before the first header created
no file; the shell resumed and redirected output to `/dev/console`.

A CPU3 probe verified distinct character device IDs, exclusive ownership
across dup, ESPIPE on seek, EAGAIN on empty input, a silent 10 ms poll
timeout and terminal readiness after last close. After 20 ms of quiet it
wrote 0, 1, 16 or 64 text bytes, then timed nonblocking raw open through
the first POLLOUT. Means over ten samples each were 19, 6020, 6701 and
10910 us respectively. All nonempty cases required a wait, consistent
with the 6 ms idle recheck. This measures acquisition, not per-write cost.

[CPU3 load test](../tests/arch/README.md#physical-pi-cpu3-latency-during-a-uart-upload):
`rtbench -p 15000 -n 10000 -o 300`, one run per condition.

| Condition | Release avg / max (ns) | TET avg / max (ns) | Overruns |
| --- | ---: | ---: | ---: |
| Before upload | 1466 / 8802 | 576 / 625 | 0 |
| During upload | 1489 / 2761 | 585 / 625 | 0 |
| After upload | 1503 / 6666 | 588 / 625 | 0 |

At 7 us without concurrent transfer, five CPU3 runs of 10,000 steps
(`-o 300`) each recorded one overrun. Separate verbose runs of 1,000
and 10,000 steps each missed only STEP 1, by 1104 and 6260 ns respectively.
In the longer trace the maximum release latency was 12635 ns overall and
1844 ns over STEP 3..9999. Both summaries matched the downloaded STEP rows.
The first miss counts; these results do not establish a safe 7 us period.

### Earlier hardware results

On a physical Pi 3B+ (115200 8N1, no flow control, SDHOST and writable DATA),
a RAM-loaded production FIT received 65,537 bytes containing every byte value
and a trailing 0x1a. Download returned the same length and SHA-256:
`2d0ea42fe497358b023e77d858261d2b65631352c8915988824fa9c7b0add832`.
The observed rates were 8,991 B/s to the board and 9,392 B/s from it,
including the host helper handshake but not interactive setup. The read-only
`/etc/banner` also matched the host source (16 bytes).

A 9,168-byte static genrt ELF uploaded through the running shell subsequently
executed from DATA. Both the binary payload and ELF were downloaded again
after reboot and matched the original hashes. CAN cancellation and a silent
peer (36.02 s, `ETIMEDOUT`) returned control to the shell. These observations
were made on development FITs before the final ACK-linger and RX-error changes;
the boot partition was not rewritten. Throughput is not a timing guarantee.

The pre-TX-IRQ release-profile FIT was also booted from RAM (SHA-256
`501f42e222fb50b80ab99c6cd4de40020b2f8bdebb93ce8f0b07df0fc69e849d`).
The shell executed the newly uploaded [latency fixture](../tests/arch/README.md#physical-pi-cpu3-latency-during-a-uart-upload)
from DATA. It ran `rtbench -p 15000 -n 10000 -o 300` on CPU3 during
the payload of a 65,537-byte upload, with its output redirected to DATA.
Download matched the SHA-256 above; the initramfs banner matched separately.
Host helper wall times were 10.20 s upload (6,426 B/s, including a 3 s
handshake retry) and 6.98 s download (9,390 B/s). These exclude the
receiver's final ACK retry window after the host sender exits.

On that FIT the receiver rejected a bad CRC, accepted the corrected packet
twice and ACKed the repeated final block 3.2 s after its first ACK. Readback
contained exactly one 128-byte payload. A separate raw endpoint check sent
4,096 bytes while its owner slept: the next read returned `EIO`, the owner
could still transmit two CAN bytes, and the descriptor closed successfully.
This tests RX loss reporting, not which hardware or software buffer filled
first. A file from an earlier boot was also read back with its original hash.

| CPU3 run (10,000 steps) | Release avg / max (ns) | TET avg / max (ns) | Overruns |
| --- | ---: | ---: | ---: |
| Previous image, idle | 1161 / 4479 | 506 / 521 | 0 |
| Pre-TX-IRQ, before upload | 1302 / 5209 | 566 / 625 | 0 |
| Pre-TX-IRQ, during upload | 1287 / 2656 | 563 / 625 | 0 |
| Pre-TX-IRQ, after upload | 1291 / 4583 | 563 / 625 | 0 |
| Shared IRQ transport, before upload | 1361 / 4583 | 567 / 625 | 0 |
| Shared IRQ transport, during upload | 1362 / 2500 | 567 / 625 | 0 |
| Shared IRQ transport, after upload | 1367 / 5677 | 567 / 625 | 0 |

With the [shared UART transport](uart-transfer.md#what-switches-on-the-board),
the RAM-loaded FIT (SHA-256
`6898fb3ef00beff142505c59c2ea69c8257651bedf83c5aaf3957a6e8091a312`)
ran the same CPU3 workload. The uploaded fixture started immediately at
the next prompt. The 65,537-byte payload and banner matched byte for byte.
Helper times were 10.84 s up (6,045 B/s including the handshake retry)
and 6.84 s down (9,584 B/s). The 4,096-byte overflow check again returned
`EIO`, sent both CAN bytes and closed. After the one-second fixture sleep
and 12-second recovery, the shell accepted a command without further delay.
The after-upload control was repeated to synchronize on the complete summary.
No second reboot was used to test persistence on this FIT.

These are individual observations, not latency bounds or evidence of an
improvement in throughput or scheduler latency across images.

## rtbench validation

Run the host/build gate and virtual-board contracts from the repository root:

```bash
cargo xtask check
cargo xtask test-aarch64 --case userspace-contract
cargo xtask test-aarch64 --case smp-userspace-contract
cargo xtask ci
```

The exact product invocation uses `rtbench -p 1000000 -n 3 -o 0`; the userspace
supervisor also waits for positive-workload, malformed-CLI, and arithmetic
failure exits. The SMP supervisor waits for `taskset 1 rtbench` and a separate
CPU1-pinned production exec whose immutable child affinity it can query.
Assertions use GTRT records and child exits, not report prose or a jitter bound.
QEMU runs 10001 steps without verbose output and checks a separate invocation
with a 62000-digit zero-padded numeric argument. The host
test checks all 10001 rows and the separate profile session capacity limit.

### Raspberry Pi procedure (user-performed)

QEMU contracts or a Pi emulator smoke run do not establish real-Pi timing
behavior. The user-reported hardware results are recorded separately below.
Use the [Pi runtime build/boot procedure](../arch/aarch64/platform/raspberrypi-3b-plus/README.md)
to boot the production kernel and initramfs on the user's Raspberry Pi 3B+.
Confirm logical CPU1 is online before the pinned run. At the production shell:

```text
rtbench -p 1000000 -n 100 -o 50000 -v
taskset 1 rtbench -p 1000000 -n 100 -o 50000 -v
```

Retain each UART transcript with the build identity, board/firmware setup,
clock resolution, and competing workload. With `-v`, expect 100 zero-based STEP
rows, then a summary with `result=5000000`; report output begins only after sampling
and the final non-overrun sleep. Compare release latency, elapsed TET, and
overrun distributions across repeated runs and CPU placement. Record observed
values, not a fabricated expected latency or hardware performance guarantee.
Payload operation counts do not guarantee a duration, and TET includes
preemption. Physical-board measurements remain the user's responsibility.

### Raspberry Pi hardware result (user-reported)

After raising the configured ARM CPU frequency, the user supplied ten runs on
a physical Raspberry Pi 3B+, CPU3, using a build **without `wake-profile`**:

```text
taskset 3 rtbench -o 300 -n 10000 -p 6000
```

Every run completed 10000 steps with 300 payload additions per step and
`result=3000000`. All time values below are nanoseconds; run order matches the
supplied summaries.

| Run | Release average | Release maximum | TET average | TET maximum | Overruns | Overrun maximum |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1319 | 4312 | 570 | 625 | 0 | 0 |
| 2 | 1323 | 4781 | 573 | 573 | 0 | 0 |
| 3 | 1320 | 4469 | 569 | 625 | 0 | 0 |
| 4 | 1323 | 5614 | 572 | 573 | 1 | 187 |
| 5 | 1322 | 4885 | 557 | 573 | 0 | 0 |
| 6 | 1320 | 4729 | 571 | 573 | 0 | 0 |
| 7 | 1323 | 4885 | 572 | 625 | 0 | 0 |
| 8 | 1323 | 4729 | 559 | 573 | 0 | 0 |
| 9 | 1323 | 4834 | 559 | 573 | 0 | 0 |
| 10 | 1319 | 4572 | 569 | 625 | 0 | 0 |

Across 100000 measured steps, release averages range from 1319 to 1323 ns,
the largest release latency is 5614 ns, and one payload end exceeds the next
release by 187 ns. Every summary reports `overrun_avg_ns=0` because averages
use integer division, including the run with one overrun.

These summaries measure release latency and payload TET, not sleep submission
or complete round-trip cost. They do not count blocking versus early-return
sleeps, so neither a full timer wakeup on every step nor a round-trip maximum
below 5 or 6 us is established. The separate
[15000 ns full-profile result](wake-profiling.md#higher-cpu-frequency-user-reported)
uses a different period and instrumentation; it is not a matched overhead
comparison with these runs.

These are user-reported physical-board observations, not agent-executed runs,
QEMU timing measurements, or worst-case guarantees. The runtime ARM CPU rate,
exact FIT/build identity, firmware version, and competing workload were not
measured or supplied with the summaries.

### Picolibc release comparison (issue 44)

Release builds for the Pi 3B+, without wake profiling. Loaded pages are
the 4 KiB pages covered by ELF `PT_LOAD` segments, not total process RSS.
Both builds also provision a 64 KiB initial TLSF heap and a separate
64 KiB working stack. Page tables and argument storage are not counted.

| Program | ELF bytes before / after | Loaded pages before / after |
| --- | ---: | ---: |
| init | 27864 / 39744 | 6 / 8 |
| shell | 32616 / 41944 | 8 / 9 |
| sleep | 23744 / 30136 | 5 / 6 |
| rtbench | 33120 / 43128 | 8 / 9 |

The initramfs grew from 416396 to 792640 bytes, including 241837 bytes
for the newly shipped Picolibc license notices.

Physical board baseline via U-Boot TFTP RAM boot, four CPUs, FIT SHA-256
`e7425a0cf039deda87793d7a5fbf061a1a8816c51ed0b446a956faa55dfd19c1`.
Five consecutive `taskset 3 rtbench -p 7000 -n 10000 -o 300` runs each
returned `result=3000000`. All times are in nanoseconds.

| Build / run | Release avg / max | TET avg / max | Overruns | Overrun max |
| --- | ---: | ---: | ---: | ---: |
| Before 1 | 1475 / 6177 | 569 / 625 | 0 | 0 |
| Before 2 | 1477 / 7375 | 568 / 625 | 1 | 948 |
| Before 3 | 1476 / 6437 | 568 / 625 | 1 | 10 |
| Before 4 | 1476 / 5656 | 569 / 625 | 0 | 0 |
| Before 5 | 1509 / 5709 | 564 / 625 | 0 | 0 |

Post-migration Pi timings and the paired process startup comparison are
pending. QEMU functional results do not establish hardware latency.

## Raspberry Pi DMA verification

Agent-executed on a physical Raspberry Pi 3B+ via UART and TFTP RAM boot,
using the [DMA exercise](../arch/aarch64/platform/raspberrypi-3b-plus/README.md#dma-exercise)
without wake profiling. Diagnostic FIT SHA-256:
`0522087ca9ababb9ef52e50c583ea7817c655097fb414580155d7c3416e6fb5c`.

Firmware allowed `0x7ff5`; the board intersection was `0x7f35`. All 11
registered channels (Normal 0, 2, 4, 5 and Lite 8..14) completed the
following IRQ-driven memory copies twice with different byte patterns:

| Bytes | Source / destination layout | Normal / Lite descriptors |
| ---: | --- | ---: |
| 4 | Contiguous | 1 / 1 |
| 65536 | Contiguous | 1 / 2 |
| 65536 | 4100 + 61436 / 16384 + 49152, separate buffers | 3 / 3 |

All channels returned `Cancelled` on a separate 64 KiB submission and
then reused that preparation successfully. Channels 11..14 sharing
`<1 27>` were submitted before waiting for any of the four; all data
matched. Each blocking wait had a 500 ms timeout. Host models, not
physical faults, cover stuck cancellation and both paced FIFO directions.
SDHOST and UART did not use DMA.

On the same boot, run each command five times before and five times during
the CPU0 load task (849 sequential 64 KiB channel-0 copies in the 10 s
window, final integrity check passed):

```text
taskset 3 rtbench -p 7000 -n 10000 -o 300
taskset 3 rtbench -p 15000 -n 10000 -o 300
```

| Period (ns) | DMA | Release avg / max (ns) | TET avg / max (ns) | Overruns / 50000 | Max overrun (ns) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 7000 | Idle | 1521.8 / 11593 | 567.2 / 625 | 2 | 5166 |
| 7000 | Active | 1522.8 / 7584 | 566.8 / 625 | 4 | 1157 |
| 15000 | Idle | 1501.0 / 8281 | 566.8 / 625 | 0 | 0 |
| 15000 | Active | 1501.6 / 8958 | 566.4 / 625 | 0 | 0 |

Each row averages five truncated SUMMARY means and reports the largest
observed maxima and summed overruns. Every run returned `result=3000000`.
The 7 us period missed deadlines even at idle. This comparison does not
establish a worst-case bound or attribute individual outliers to DMA.

## Raspberry Pi SDHOST verification

The [physical read-only record](../arch/aarch64/platform/raspberrypi-3b-plus/README.md#physical-read-only-verification)
documents agent-executed SDHC discovery, FAT32 traversal, complete-file CRC32
comparison with U-Boot, and unchanged boot-partition/MBR CRCs after reset.
The final kernel also completed a 10000-step CPU3 rtbench control at 15000 ns
without overruns. This is not a latency bound under concurrent SD traffic.

The [DATA write run](../arch/aarch64/platform/raspberrypi-3b-plus/README.md#physical-data-write-and-reboot-readback)
also verified a redirected file in the guest after reboot. It did not test
explicit fsync, host-side DATA checksums, write faults or power loss.
Host tests cover native single/multiblock I/O, sync and bounded failures,
including delayed read CRC errors. QEMU persistence tests exercise virtio,
not the Pi controller.

The [Pi FAT comparison](storage.md#physical-board-results) covers the same
SDHC card before and after batching, readback after reboot, sequential
growth, overwrite, read and CPU3 periodic timing under CPU0 storage traffic.

## Sleep/wakeup phase profiling

The optional `wake-profile` build records exact absolute-sleep cycles without
heap allocation or UART output during collection. It has separate artifacts
and an opt-in functional contract; canonical production builds and releases
exclude instrumentation. See the [profiling procedure](wake-profiling.md) for
session ownership, in-process console reports, and matched hardware runs.
The ordinary-build summaries above do not measure profiling overhead.

## Guest protocol

Machine records start with ASCII Record Separator (`0x1e`):

```text
<RS>GTRT/1|producer|000001|READY|suite
<RS>GTRT/1|producer|000002|CASE_START|case
<RS>GTRT/1|producer|000003|PASS|case
<RS>GTRT/1|producer|000004|DONE|suite|PASS
```

Supported events are `READY`, `CASE_START`, `PASS`, `TERMINAL`, `FAIL`, `DONE`,
and `ABORT`. Sequence numbers are validated independently per producer. Only
the configured supervisor may emit `READY`, `TERMINAL`, and the single terminal
`DONE PASS`.
Malformed records, sequence gaps, unknown versions, `FAIL`, and `ABORT` fail a
case immediately. A case must start before its `PASS` or `TERMINAL` record;
duplicate or out-of-order transitions fail. Ordinary UART lines are ignored
by protocol evaluation.

TOML steps send input, expect structured records, or issue a nonce challenge.
Every case automatically waits for supervisor `READY` before its steps.
Ordinary cases then require terminal `DONE PASS`. Terminal power cases require
an operation-specific `TERMINAL` record plus natural QEMU poweroff or a fresh
supervisor epoch after reset; the intent record alone never declares success.

Inside test kernels, new cases use the declarative
`kernel::test_support::scenario` runner. A suite macro maps stable protocol IDs
to ordinary rustdoc-documented scenario functions and generates the coordinator
thread. Returning `Ok(())` emits `PASS`; returning a stable error reason emits
`FAIL`. Scenario code therefore does not emit lifecycle records or manually
invoke each case. `smp-boot` uses this pattern now; existing coordinators remain
on their current form until separately migrated.

## Runner behavior

QEMU uses `-display none -monitor none -nic none -serial stdio`. Serial and
stderr are drained concurrently; the parser receives serial chunks through a
bounded channel and handles records split across reads. Step and case deadlines
plus an aggregate QEMU-runtime budget are enforced, and QEMU is always
terminated and reaped. Compilation and image preparation are intentionally
outside this runtime budget and remain governed by the outer CI job timeout.
Setup failures abort the command directly and may occur before a per-case
`result.json` exists; hosted CI still preserves command output for that class
of infrastructure failure.

Each case writes `serial.log`, `qemu-stderr.log`, and `result.json` below
`target/test-results/<case>/`; the suite writes `summary.json`. Failure output
includes the serial tail and full log path.

Test protocol implementations carry the retained
`GENRT_TEST_ARTIFACT_V1` payload. Test userspace keeps it in a dedicated
`.genrt.test_marker` ELF section; the test kernel linker folds the test-only
input section into high-linked rodata so production ELF metadata does not name
the section. Production verification rejects marker payloads/metadata and
protocol code, and also enforces provenance. Test files normally live below the
reserved `/.__genrt_test__/` namespace; shell completion also needs explicitly
marked `/bin` fixtures in its test image. All carry fixture/supervisor provenance
in generated manifests; ordinary names such as `/test` and `/fixtures` remain
available to products.
