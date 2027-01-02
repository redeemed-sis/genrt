# AArch64 QEMU contracts

The Rust-hosted runner executes declarative cases from `tests/qemu/cases/` and
stores complete evidence below `target/test-results/`.

## Test layers

`wake-profile-contract` is opt-in: ordinary CI excludes it. It runs a diagnostic
kernel and test-only supervisor on four CPUs, covering exact consecutive waits,
full/focused masks, idle/generic/deferred selection, ownership, chunked export,
fault/exit cleanup, heap-pressure ENOMEM and frozen-result preservation. It also
executes the production rtbench in full and focused modes and checks successful
reporting through child exit status, including focused mode with verbose STEP
output. Host tests check default/verbose output, grouped console tables, and
invalid record rejection; no raw UART export or host analyzer is used. Select
it explicitly or use
`--wake-profile` for an instrumented regression matrix; see the
[profiling procedure](../../docs/wake-profiling.md). Ordinary release gates
remain uninstrumented and reject diagnostic kernel markers.

- `kernel-contract`: test-enabled kernel coordinator for timer, sleep,
  deferred-preemption safe points, exact wait registration/completion, mailbox,
  thread lifecycle, CPU0 identity/per-CPU scheduler context, and allocator
  ownership contracts. `device-irq-dispatch` takes the edge SPI of an empty
  DTB-described VirtIO transport (DeviceID zero). The test-only GIC probe
  rejects private/reserved inputs and duplicate ownership, delivers to two
  shared subscribers, then removes one without masking its peer. It pends
  the second IRQ while masked, enables delivery, checks pending and active
  bits after EOI and removes the last owner. No disk
  or UART line is repurposed. Its wait cases cover
  wake-before-block, duplicate completion, both event/timeout orders, late
  timeout isolation, slot reuse, and bounded mailbox loser cleanup. Its
  preemption cases use bounded task/atomic protocols and a test-only timer-IRQ
  counter without asserting scheduling jitter.
  `user-root-idle-retention` joins a sole EL0 probe over three process lifetimes.
  Each runs 32 sleeps with exactly 32 direct idle wakes and two actual TTBR0
  writes (activation and exit detach), grows the heap by 5 MiB across L3
  boundaries, checks the last byte and shrinks before exit. The coordinator
  verifies frame return after reap.
  An SGI and raw clock syscalls must not add FP bank transfers to the 32
  saves and 33 restores expected from sleeping and initial dispatch.
  The same lifecycle checks VM usercopy eligibility against the selected
  context, including kernel execution with a lazily retained root.
  `initial-context-frame` checks the real AArch64 first frame, entry PC,
  stack position, user tag, clean FP bank, padding and enclosing guard words.
- `vfs-contract`: four-CPU `qemu-test-vfs` kernel with normal init-process
  startup and a controlled C supervisor. Test-only mounts exercise generated
  and writable files, mount-root `..`, cwd, bounded transfers, shared fork
  offsets, exec persistence, cleanup, concurrent access, and blocking I/O.
  The path checks exercise both `realpath` destination modes, ordered
  component errors, root traversal, short buffers, user faults and stable cwd.
  The `umask` step checks effective modes through stat, fork isolation,
  failed and successful exec, sbase-style mkdir and read-only rejection.
  `links-and-nodes` exercises Picolibc link traversal, no-follow metadata,
  short reads, exec, mount crossings, replacement, loops and exclusive
  node creation. A matching console number on testfs is not a terminal.
  The `devfs` case uses a character rendezvous and a read-only block fixture.
  The writer requires a reader in the scheduler's Blocked state. Raw and libc
  directory types, stat, shared positions, mutation errors and production
  `ls -l` output cover the two fixtures alongside console and uart0.
  The `tty` command on `pending-control` confirms a console reader has
  committed its wait on another CPU. The parent queries the shared
  description and its duplicate, checks the reader is still blocked,
  then reserves raw UART to wake it with `EBUSY`.
  The diskless `userspace-contract` checks both character nodes without fixtures.
  The `procfs` step checks all four CPUs, shared read positions, retry after
  copyout failure and repeated open/close accounting. Its test-only command
  and binary result verify one accepted write, including refusal of a child
  using an inherited descriptor. `userspace-contract` separately checks
  the five production reports, metadata and namespace protection.
  The `poll` step uses two testfs streams, each with separate RX/TX queues.
  A fork peer signals both without publishing data, then supplies input and
  output capacity. The step checks retries, aliases and independent opens,
  timeout cleanup, partial I/O, EOF, hangup and errors.
  The final `unmount-rollback` step injects a test-only sync failure,
  reads the still-attached filesystem, then removes it successfully.
  Pending reads remain blocked until the controller writes `1` to the fixture's
  `pending-control` file (`0` rearms an idle gate). The scenario waits beyond
  the former 10 ms completion window before release, without requiring peer
  preparation to finish inside that window. The fixture wakes a condition
  queue after unlocking; host step/case deadlines still bound the scenario.
  Deferred mutations verify peer progress and exactly-once effects across
  kernel sleeps. Observe progress through pre-opened descriptors so the peer
  does not need the namespace lease held by a suspended create. Only a
  pre-existing file needs truncation. Backend assertions check IRQ-enabled,
  preemptible task context.
  Writing `stack` to `pending-control` after the workers finish checks at least
  4 KiB of remaining kernel stack space. Watermark logs are diagnostic only.
  Metadata checks retain shared cursors after dup/fork and work at FD capacity.
  Host tests also exercise mount/seek/sync/metadata errors.
  Runtime exec of a copied ELF suspends through controlled Open/Stat/Read
  callbacks, preserving inherited FD offsets and cwd; full FD tables do not
  consume the private executable OFD's storage.
  No test backend or mount fixture is included in production artifacts.
- `user-fault`: test-enabled kernel coordinator that joins a faulting EL0
  process and verifies exact fault classification and frame return with a live heap.
- `storage-contract`: production kernel on four CPUs with two test disks and a
  test-only supervisor. `tmpfs-lifecycle` checks sparse reopen, unlink with
  a live FD, recreation, append, rename, enumeration, mount options, isolated
  quotas, busy mounts, read-only rejection and empty remount. A tmpfs marker
  disappears between boots while FAT data persists.
  `raw-devices` compares a mounted FAT boot sector with
  its physical disk and checks patterned reads from non-FAT slot 3 on disk1,
  capacities, EOF, shared offsets and write rejection. The host compares the
  complete second image after each boot. Other cases check mount paths, multi-cluster
  I/O, independent append/truncate coherence, fsync, shared fork/dup offsets and
  cross-CPU append serialization with unaligned 4109-byte records.
  `fat-scale-enumerate` collects 4352 directory identities on each boot.
  `fat-scale-open` checks lowercase openat, fstat identity and file bytes
  for every entry on the first boot and the endpoints on the second.
  The persisted
  file spans two full 64 KiB batches and a 37-byte tail in a single syscall.
  Metadata checks distinguish the pinned lower directory and separate FAT
  devices. `directory-relative` checks the same batch and stream fixture as
  ramfs, nested openat/mkdirat/unlinkat, mount crossings, read-only errors,
  busy directory removal and unpinned buffered names without changing cwd.
  `temporary-creation` runs mkstemp and mkdtemp on two CPUs with the same
  FAT32 template. Both boots check descriptor I/O, distinct live entries,
  an existing file, read-only rejection and cleanup.
  `uname-cli` captures production `/bin/uname` output, errors and exit
  status after production init reads a CRLF hostname on the first boot
  and starts without the file on the second.
  Configuration queries cover the original directory under a mount,
  FAT32 traversal, an unchanged file offset and an unlinked file description.
  `realpath` rejects the covered cwd and resolves nested FAT roots,
  long names, case variants and 8.3 aliases. Stat of the returned path
  must match the original device and inode.
  `file-lifecycle` exercises unlink with duplicate and inherited descriptors,
  immediate name reuse, moved cwd and directory descriptors, open destination
  replacement during cross-CPU lookup, zero extension and global sync.
  Both boots and the host verify the final eight bytes of LIFE.BIN.
  `file-metadata` covers chmod, chown and utimens through Picolibc, including
  readonly errors, realtime, preservation on rejected changes and a renamed
  file. The second boot verifies META.BIN before checking that a detached FD
  cannot mutate the new file at that name. Host fsck checks both partitions.
  The same case verifies regular mknod and rejects symbolic links and
  device creation on FAT32 without leaving a directory entry.
  The long-listings case runs production /bin/ls on /, /bin, FAT,
  regular files and mixed operands. It checks bounded stdout/stderr captures,
  type, mode, ownership, size and exit status without fixing column spacing.
  [sbase.h](user/sbase.h) runs generated smoke invocations on both FAT boots,
  then groups stream, environment, argument batching, filesystem and clock
  checks. The init input exercises `printenv` through the real shell.
  [sbase_copy.h](user/sbase_copy.h) uses VFS fixtures for link policies,
  copy errors and deep directories across writable filesystems.
  A synced production ELF copy executes from FAT on both boots, while a
  truncated ELF returns into the old process.
  Production mkdir/rm/rmdir run on FAT; the second boot checks persisted
  directories and removals. Concurrent creators must produce just one winner.
  Two separate QEMU processes reuse the same
  two-partition image. Configuration is staged as initramfs `/etc/fstab` and
  applied by the exact production initializer. FAT32 checks cover Picolibc
  FILE positioning, append, buffered errors, exit versus _exit, repeated
  flushes, atexit and static constructors/destructors. It checks runtime mount errors,
  concurrent publication and retained cwd/FDs. The guest syncs redirected
  output and checks it after restart, including the ends of the printf file.
  The second boot uses a different fstab to check a readonly nested mount and
  cross-volume CPU access. Both boots exercise the production mount and
  umount utilities, live versus held procfs reports, busy rejection, a race
  to detach and repeated unmount/remount with persistence. After each boot
  the host compares four text files
  and the binary payload byte-for-byte, records the payload hash and runs
  fsck on both partitions. No user-supplied image is formatted; see
  [storage](../../docs/storage.md). Its dependencies are included by host setup.
- `smp-boot`: four-CPU test kernel that validates PSCI secondary high-half
  entry, unique logical/hardware/stack ownership, architecture-owned per-CPU
  exception/GICC/PPI/SGI setup, CPU0-only device routing, online secondary
  scheduler contexts, pinned kernel workers, timer round-robin, targeted busy
  preemption and idle wakeup, scheduler-IPI routing isolation, a controlled
  single-edge coalescing batch, cross-CPU mailbox/join completion, and explicit
  local timer deadlines without a polling quantum. `remote-device-irq` runs
  the shared SPI probe from CPU1, verifies both callbacks on CPU0 and
  compares the test SPI priority with the console's. `direct-waits` checks
  competing consumers, timed waits, stale signals and cross-CPU thread/IRQ
  notification. It also mixes single-queue and wait-any tasks, checks an
  early two-source race and verifies both queues after timeout.
  `keyed-waits` injects a wake between the optimistic load and registration,
  then verifies that a limited wake skips another key and leaves remaining
  waiters blocked even when every word is unchanged.
  `dma-lifecycle` uses test-only device status and an actual
  CPU0 timer IRQ to complete a blocked CPU1 transfer. A second wait combines
  a peripheral fault and DMA completion: cancel on the independent fault,
  then reuse the same channel for a longer transfer. It checks frame return,
  timeout, recovered failure, reuse and retention on an uncertain drop.
  This tests [DMA ownership](../../kernel/src/dma/README.md), not Pi hardware.
  `preemptible-waitpid` verifies an IRQ switch inside each wait and one
  entry per call. CPU2 exits only after the parent blocks in `wait`;
  CPU1 stays alive until an exact join. The fixture also exercises
  `ECHILD`, a remote abort and `wait(NULL)` on an already published exit.
  Before forking, the [probe](user/wakeup_probe.c) performs 1024 uncontended
  lock/unlock pairs. The SMP test kernel counts all SVC entries between
  the first mmap and munmap and requires zero. A CPU3 child reuses the
  parent's virtual address for another store. It cannot issue wake until
  the parent blocks; its notification must miss and only the deadline
  may complete the wait. CPU3 also changes realtime after CPU0 blocks in an absolute monotonic
  sleep but before its deadline. CPU0 checks the deadline on return.
  Both this and `kernel-contract`
  sample prefilled stack margins; the pass threshold is 4 KiB remaining.
- `userspace-contract`: production kernel plus test supervisor, exact
  production-program invocations, and production `taskset` argument, failure,
  status propagation, child-reaping, monotonic time, relative/absolute sleep,
  production `/bin/sleep` (including a fractional duration lower bound and
  malformed operands), Picolibc formatting, compiler builtins, errno and parsing, and exact
  production `/bin/rtbench` execution plus positive-workload and invalid-CLI
  wait/exit contracts, including verbose output and duplicate verbosity rejection.
  `system-identity` checks all five raw and public uname fields, invalid
  pointers, length limits and failed hostname updates. The procfs test
  compares the complete version line with the xtask build identity.
  `accounts` checks the four process IDs, `getlogin` across fork and exec,
  read-only file ownership, and passwd/group lookups by name and number.
  It repeats lookups beyond `OPEN_MAX`, checks unknown records and then
  exhausts the descriptor table to force a real database open failure.
  `configuration` checks one configured and online CPU, target constants,
  path lengths, invalid queries and `confstr`. The descriptor case fills
  the table to `_SC_OPEN_MAX` and still queries the root directory by path.
  The exact production initializer executes two failing mount requests in a
  controlled diskless image and must still exec the shell and exit successfully.
  API checks include raw and Picolibc metadata, access and UART descriptors.
  Descriptor cases exercise dup/dup2, replacement/reuse of stdio, shared offsets,
  exhaustion, invalid descriptors, and independent FD_CLOEXEC bits across
  fork, failed exec and successful image replacement. `directory-streams`
  checks exact-fit and partial batches, copyout retry, 255-byte names,
  read-ahead, rewind, ownership, raw and public directory-relative calls.
  The descriptor cases check `isatty`, `ttyname` and `ttyname_r` across
  dup, dup2, fork, exec, redirection, closed/reused slots and a full FD
  table. `realpath` also runs with every descriptor occupied.
  `raw-descriptors` verifies terminal identity before, during and
  after raw ownership, exact and short buffers, terminal redirection,
  exclusive raw acquisition, readiness, silent poll timeout, EAGAIN, shared
  alias lifetime and cleanup on fork, exec, exit, abort or fault.
  The registered rtbench invocation uses three 1 ms steps with zero payload
  operations and POSIX absolute sleep. CLI scenarios reject the withdrawn
  `-C` option. Large sample-capacity tests stay on host.
  The `syscall-boundaries` case covers unaligned copies across mapped pages,
  readonly/out-of-range destinations, no partial write at the stack boundary,
  and isolated child termination for unknown syscalls, including the withdrawn
  counter-sleep number 19, pathname numbers 3 and 24 through 26, and raw
  UART open number 28.
  Clock tests bracket raw syscall observations with fast EL0 reads, compare
  exact resolution, isolate a bad fast-output pointer, and retain raw EFAULT
  checks. Concurrent processes keep independent writable data across sleeps.
  Single-page reads cover read-only input, every alignment, and an unmapped
  user address.
- `smp-userspace-contract`: four-CPU production kernel plus a test supervisor
  covering one-shot fork placement, exact affinity masks, affinity preservation
  across exec, remote process lifecycle, production `taskset` placement,
  concurrent hostname snapshots while CPU1 alternates short and full names,
  owner-local absolute sleep on a secondary CPU, and a short production
  `taskset 1 rtbench` run. `tmpfs-diskless` runs the real initializer with
  stock fstab and the production shell, checks `mount` output in `/tmp`, then
  verifies [concurrent temporary creation and cleanup](user/temporary_files.h).
  [Shared memory](user/shared_memory.h) checks private vs shared fork,
  faults and unmapping before init, then independently opened mappings at
  different addresses, exec, unlink, quota and unmount after init.
  `address-waits` verifies mismatch, timeout, invalid addresses and unmap.
  `named-memory` exchanges 64 rounds of
  notifications at different bases using bounded [shared-word waits](../../user/c/common/README.md#shared-word-waits).
  `wait-any` checks concurrent fork/exec batches,
  foreign and stale PIDs, status-pointer retry and unsupported selectors.
  [`realtime-clock`](user/realtime.h) verifies the boot epoch, calendar
  formatting, rejected updates and two-way time changes across CPUs 0 and 1.
  `abnormal-termination` checks repeated local and
  remote aborts with closed output, skipped exit handlers, unsupported
  signals, invalid status storage, single reaping and ordinary exit 134.
  `exec-arguments` compares the four-CPU topology
  and argument budget with `sysconf`. A separate CPU1-pinned rtbench child lets the
  supervisor assert its immutable affinity before wait/reap without adding
  any probe code to the production utility. `fpsimd-lifecycle` exercises
  FP32/FP64 and NEON on all four CPUs. Its [assembly probe](user/fpsimd.s)
  captures state before C at entry and surrounds raw syscalls and competing
  CPU0 work with patterns spanning every V register, FPCR and FPSR.
  [`userspace-heap`](user/heap.h) checks `brk`/`sbrk`, zeroing and protection,
  eager fork to CPU2 and failed/successful exec.
  `userspace-allocator` checks the 64 KiB startup reservation, aligned TLSF
  allocation, fragmentation, growth, OOM rollback and independent pools on
  CPU0 and CPU2. A [test-only ELF](user/heap_failure.c) rejects the initial
  extension and must exit with status 125 without running main.
  [`exec-arguments`](user/smp_api_supervisor.c) tests a joint argv/envp block
  at the exact limit and one byte over, access at the bottom of the full
  working stack, the guard below it and independent fork copies.
- `shell-contract`: production kernel and shell plus test-only helpers and a
  host nonce challenge for UART input and command behavior. Arrow/Tab input
  exercises the 16-entry history ring, editing and draft restoration,
  duplicate suppression, ring overflow, and escape recovery. A 19-argument
  command with a 260-byte word checks line and argv growth. CSI/SS3 Left/Right,
  insertion/Backspace, both Alt+Backspace encodings, saved draft cursor, wrapped
  edits, and absolute/relative/argument path completion are checked by probe
  argv/cwd, including mid-line suffixes and repeated candidate listing.
- `poweroff-contract`: executes production `/bin/poweroff`, arms
  `TERMINAL ... POWER_OFF`, and accepts only natural successful QEMU shutdown.
- `reboot-contract`: executes production `/bin/reboot`, arms
  `TERMINAL ... RESTART`, and requires a fresh sequence-one supervisor `READY`
  epoch in the same QEMU process.
- `smp-reboot-contract`: repeats restart after production `/bin/taskset` places
  the rebooting process on CPU1.

Kernel contracts use scenario-specific Cargo features. System contracts use the
byte-identical production kernel with a controlled test initramfs.
The VFS case uses testfs fixtures. The production kernel includes tmpfs
and FAT32, never testfs.

## Machine protocol

Records begin with ASCII RS (`0x1e`):

```text
<RS>GTRT/1|producer|000001|READY|suite
<RS>GTRT/1|producer|000002|CASE_START|case
<RS>GTRT/1|producer|000003|PASS|case
<RS>GTRT/1|producer|000004|DONE|suite|PASS
```

Sequence numbers are independent per producer. Only the configured supervisor
may announce readiness and terminal success. Malformed records, unknown
versions, gaps, duplicates, `FAIL`, or `ABORT` fail the case. Human UART output
is retained but never evaluated as an assertion.

Terminal power cases add `TERMINAL|case|RESTART` or `POWER_OFF` after
`CASE_START`. This record only arms the expected host lifecycle transition.
QEMU runs those cases with reset and shutdown as distinct actions, so a reset
cannot satisfy poweroff and an exit cannot satisfy reboot.

## Cases, fixtures, and programs

Case TOML declares suite/supervisor, CPU count, expected structured events,
bounded host actions, and timeout. CPU count defaults to one and cannot exceed
the kernel's fixed topology capacity. [programs.toml](../../user/c/programs.toml)
supplies the provider, install path, argv, input and expected outcome.
xtask expands the corresponding case records and generates the supervisor
tables from the same entries. The storage supervisor passes literal arguments
directly, including `;` for `find` and quoted stdin for `xargs`.

Filesystem tests use `tests/qemu/fixtures/initramfs/`, not mutable production
sample contents. The userspace contract also stages the stock `/etc/passwd`
and `/etc/group` from `user/initramfs` so Picolibc reads the shipped records.
Test helpers and supervisors live in `tests/qemu/user/`, carry
test markers/provenance, and are rejected by production artifact policy.
The shell image additionally installs marked probe aliases under `/bin` for
unique/common-prefix/list completion, plus directory/text decoys and a
same-named builtin collision. No production sample names or directory listing
text are assertions: probe argv/cwd records prove the editing outcome.
Repeated Tab scanning also checks that completion does not exhaust the FD table.
The storage shell script includes literal Tab bytes to complete a mounted FAT
directory in a redirection and a filename argument. Guest fsync, readback
after restart, and host extraction check both resulting files.

## Adding or changing a case

1. Select production kernel versus a scenario-specific test feature.
2. Define stable protocol case IDs and controlled fixtures.
3. Add negative coverage for malformed status, unexpected exit, timeout, or
   trust-boundary behavior where applicable.
4. Keep each action bounded and avoid assertions on prompts or logs.
5. Run the targeted case and inspect its `serial.log`, `qemu-stderr.log`, and
   `result.json`.
6. Run `cargo xtask ci` for cross-cutting protocol or artifact changes.

Test-kernel suites declare their ordered cases through the reusable
`kernel::test_support::scenario` layer. Each scenario is an ordinary
rustdoc-documented `fn() -> ScenarioResult`; returning `Ok(())` reports `PASS`,
while a stable `Err(reason)` reports `FAIL`. The suite macro owns the coordinator
thread and all `READY`, `CASE_START`, `PASS`, and `DONE` records. New kernel
scenarios must use this pattern. `smp-boot` is the first converted suite;
migration of the older coordinators is intentionally separate work.

The runner uses bounded UART channels and failure tails, applies step/case/suite
deadlines, drains output to EOF, reparses the complete serial log, and always
terminates and reaps QEMU. Host input is delivered with fixed per-byte pacing so
a pipe cannot overrun the emulated PL011 RX FIFO when QEMU runs more slowly than
the host writer. This transport pacing is bounded by the existing step and case
deadlines; prompts and echoed input remain outside the assertion contract.

See [`docs/testing.md`](../../docs/testing.md) and ADR-0025 for gate and release
integration.

rtbench report text is retained only for diagnosis. GTRT supervisor records
and validated child exits decide QEMU pass/fail; no jitter threshold or UART
report parsing establishes performance. Controlled host tests execute the
actual measurement loop to verify exact rows, sums, releases, and sleep targets.

## Binary UART interoperability

The opt-in [YMODEM harness](ymodem.py) exercises production utilities against
real lrzsz peers through QEMU UART. It runs `ls /dev`, verifies one echo and
one result with exact CRLF framing for `echo hello > /dev/console`, and
checks hashes on download and directly
on the offline FAT volume after guest poweroff. It also checks no-clobber,
readonly refusal, timeout, cancellation, retransmission and execution of a
transferred ELF. This is separate from the GTRT contract for descriptor
ownership. Install Python 3.11+, cpio, lrzsz and the normal storage tools.
From the repository root, using fresh paths:

```sh
cargo xtask disk-create --output target/uart-dtb.raw --size-mib 128
cargo xtask build-initramfs --profile release
cargo xtask build-aarch64 --profile release --cpus 4 --disk target/uart-dtb.raw
python3 tests/qemu/ymodem.py --profile release --output-dir target/uart-evidence
```
