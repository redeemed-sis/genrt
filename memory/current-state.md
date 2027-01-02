# Current state

This document is a concise factual snapshot of genrt. Source code, tests, and
accepted ADRs remain authoritative when details differ.

## Active platforms

- Architecture: AArch64.
- Rust target: `aarch64-unknown-none-softfloat`.
- Automated: QEMU `virt` with GICv2, one CPU by default and up to four.
- Hardware: experimental Raspberry Pi 3B+ (four cores, BCM2837 interrupts).
- Execution model: CPU0-owned global initialization and device IRQs plus
  bounded high-half bring-up of every registered CPU into an active scheduler
  context. Independent userspace processes may have any online CPU as owner.
- Kernel image: low physical load with a high-half virtual runtime mapping.

## Hardware bring-up

- A 64-bit FIT-capable U-Boot loads the Pi image from UART, TFTP or the
  microSD boot partition at `0x01000000` and uses `bootm`; the linked kernel
  base is `0x02000000`. The opt-in [TFTP workflow](../arch/aarch64/platform/raspberrypi-3b-plus/README.md#development-boot-over-tftp)
  uses U-Boot's USB LAN78xx driver and falls back to the on-card FIT.
  Networking ends at handoff; genrt does not need an Ethernet stack.
  `cargo xtask build-raspberrypi-3b-plus` includes production initramfs in
  the FIT. Reported RAM ends at 0x3b400000, with upper U-Boot reservations
  starting at 0x39f39000.
  The allocator is capped below 128 MiB and the first MiB is firmware-reserved.
- Pi FIT components use CRC32 to avoid requiring SHA-256 in the installed
  loader; host verification checks both component bytes and CRC32 values.
  Release SHA-256 checks remain unchanged.
- The BCM2837 boot mapper takes its peripheral window from DTB `soc/ranges`
  and its ARM-local IRQ window from the root controller's `reg`. Early runtime
  bootstrap resolves the GPU cascade and publishes both controller bases and
  the selected domain phandle once. Late SDHOST and DMA discovery reuse that domain;
  IRQ/IPI paths use immutable resources without parsing DTB or allocating.
  `PlatformInfo.device_mmio` carries the mapping window, not serial resources.
  UART bootstrap resolves concrete DTB registers separately on both platforms;
  SDHOST and IRQ discovery do not depend on a UART configuration field.
  The runtime UART resolves GPIO, PL011, AUX and mini-UART `reg` addresses
  through that window, then adopts enabled GPIO14/15 ALT0 PL011 or ALT5 mini
  UART without changing firmware clocks, baud divisors, or pinmux.
  The Pi runtime's shared entry drops EL2 to EL1, initializes CPU0 GPU IRQ
  routing and per-CPU ARM-local timers/mailbox IPIs,
  and starts CPU1..3 through DTB-validated spin-table words at e0/e8/f0.
  Each CPU enters the existing scheduler. Pi reset/halt uses the PM watchdog
  and firmware halt flag, not PSCI; halt does not remove board power.
  The kernel consumes the relocated /chosen initramfs extent. Executable page
  publication performs Pi cache maintenance before local or remote execution.
  Mock-MMIO tests cover both UARTs, per-CPU IRQ/mailbox routing and PM writes.
  BCM2837 emulation reached /init, ran taskset on CPU2/3, slept and powered off.
  The operator also supplied physical CPU1/CPU3 userspace benchmark results;
  physical cold boot, reset and halt are not automated release checks.
  See [Pi procedure](../arch/aarch64/platform/raspberrypi-3b-plus/README.md) and
  [ADR-0051](decisions/ADR-0051-raspberrypi-runtime-spin-table-and-power.md).

## Boot and platform

- Kernel log records use elapsed seconds and microseconds since the boot
  time marker. The default level reports milestones; debug adds addresses,
  stack usage and platform diagnostics. See [boot logs](../kernel/README.md#boot-log).

- A low-linked `.boot.*` trampoline parses the QEMU-provided DTB, constructs
  bootstrap translation tables, enables the MMU, and enters high-linked Rust.
- On QEMU the runtime DTB supplies the enabled CPU count, hardware affinity
  targets, and PSCI HVC CPU_ON metadata. CPU0 starts secondaries sequentially only after
  runtime TTBR1 is active and publishes that root with Release ordering.
- Four fixed linker-owned 32 KiB bootstrap-stack slots bound the current QEMU
  topology. Every secondary enters low `secondary_start` through PSCI, enables
  the MMU with boot TTBR0 plus runtime TTBR1, enters high Rust, clears its local
  TTBR0, installs VBAR, and initializes local GICC/timer PPI/physical timer
  state. It then enters one generic secondary function that binds logical
  identity, initializes idle/current scheduler state, and enters that idle
  thread through its saved frame. CPU0 likewise performs its local architecture
  setup before `kernel_main`; generic code never invokes either CPU's interrupt
  setup or chooses DAIF.
- `.boot.text`, `.boot.rodata`, and `.boot.bss` are autonomous before MMU
  enable. `xtask` checks the linked image for relocations, runtime thunks,
  high-VA operands, and branches outside `.boot.*`.
- TTBR1 owns kernel high-half RAM and MMIO mappings. Temporary TTBR0 identity
  mappings are removed after allocator-owned runtime kernel tables are active.
- PL011, GICv2, timer, RAM, and reserved loader ranges come from the controlled
  QEMU protocol and DTB, with an AArch64 QEMU emergency fallback for early
  diagnostics.

## Memory

- The physical frame allocator is generic kernel code and returns physical
  frame ranges.
- [PageStore](../kernel/src/memory/README.md#shared-page-storage) owns sparse
  shared backing with a caller-provided byte budget, atomic append and
  splittable range pins. Shared anonymous and tmpfs mappings use the
  same backing model. See [ADR-0122](decisions/ADR-0122-page-store.md)
  and [ADR-0124](decisions/ADR-0124-user-mappings.md).
- A fixed 16 MiB bootstrap heap is allocated from physical frames and exposed
  through the high direct map.
- Heap allocation is permitted during bootstrap and thread context. The heap and
  runtime physical frame allocator use Acquire/Release `SpinLock`; it owns
  nested preemption exclusion, is forbidden in IRQ paths, and releases before a
  possible scheduler checkpoint.
- Boot-discovered physical regions and the heap range are immutable after
  initialization. Runtime free-list state is separately locked and does not
  expose references outside its guard.
- Scheduler and timed-event containers allocate and reserve capacity before
  entering IRQ-sensitive operation.
- [AArch64 boot code](../arch/aarch64/src/boot.rs) reads linker bounds and
  measures CPU0 stack usage. [Generic VM](../kernel/src/memory/vm.rs) calls
  the [MMU hooks](../arch/aarch64/src/mmu/abi.rs) directly.
- Runtime TTBR1 APIs map, unmap, protect, and translate kernel regions after
  the boot tables have been replaced. The generic VM layer serializes writers;
  AArch64 reads live TTBR roots from registers, performs break-before-make and
  inner-shareable TLBI, and defers table-frame reclaim until invalidation
  completes.
- User address spaces are mapped through an unpublished
  `StagedUserAddressSpace`, then published as a process-owned
  `OwnedUserAddressSpace` with one immutable logical CPU owner. ELF segments
  and thread-owned user stacks use 4 KiB mappings with user-specific
  permissions. Initial spawn and exec reserve 64 KiB of working stack
  below SP and 1 to 16 extra pages for argc, argv, envp and their strings
  above it. The same owner covers both regions and fork copies them together.
  See [ADR-0090](decisions/ADR-0090-exec-argument-pages.md).
- The process heap and dynamic mappings share one gap. The heap starts
  after the highest mapped ELF segment and grows on request, subject to the
  lowest mapping, stack guard and available frames. Heap pages are writable and NX.
  Live mapping changes perform local TLB maintenance.
  See [ADR-0086](decisions/ADR-0086-process-heap-and-brk.md) and
  [ADR-0087](decisions/ADR-0087-process-heap-growth.md).
- A published TTBR0 root activates only on its owner CPU.
  Per-CPU active-root tracking prevents destruction before detach. Reusing the
  same installed root avoids a register write and local invalidation. Permanent
  high-half idle retains it without accessing user pointers; ordinary kernel
  threads clear it. User exit detaches before reap can reclaim its frames.
  Changing roots still invalidates locally; shared runtime TTBR1 mutation
  retains inner-shareable broadcast invalidation.
- `copy_from_user` and `copy_to_user` validate the active user address space;
  fault recovery during the actual copy is not implemented yet.
  Private fixed-size buffers use validated word copies with byte edges;
  shared transfers use relaxed byte atomics, including C-string scans. Successful SVC dispatch avoids diagnostic
  frame copies and FAR reads, without changing the full exception-frame ABI.

## Scheduling and time

- Latest user-reported Pi CPU3 results after raising configured CPU frequency:
  full profiling at a 15000 ns period reports release average/maximum
  2894/9219 ns, TET 573/625 ns, 10000 complete idle cycles, no early/lost/
  incomplete cycles, no overruns, and result 3000000. Sequential interval means
  estimate 5.64 us of submission plus IRQ-to-EL0, not a paired maximum.
  Ten ordinary-build runs without `wake-profile` at a 6000 ns period report
  release averages 1319..1323 ns and overall maximum 5614 ns, with one 187 ns
  overrun across 100000 measured steps. Runtime ARM rate and deployed FIT
  identities were not supplied; different periods/builds do not quantify
  profiler overhead or prove the round-trip maximum target. See the
  [full profile](../docs/wake-profiling.md#higher-cpu-frequency-user-reported)
  and [ordinary-build summaries](../docs/testing.md#raspberry-pi-hardware-result-user-reported).
- Committed Raspberry Pi 3B+ hardware reference (reported 2026-10-16): CPU3,
  `taskset 3 rtbench -p 15000 -n 10000 -o 300 -P`, full profiling at
  19200000 Hz. Release latency averages 6169 ns, maximum 12917 ns; TET averages
  1134 ns, maximum 1198 ns. All 10000 cycles are complete, with 9999 idle wakes,
  one early return, no lost/incomplete records, no overruns, and result 3000000.
  Idle deadline-to-IRQ averages 52 ns and deadline-to-first-EL0 averages
  6065 ns. Sequential idle interval means estimate 12262 ns of work excluding
  suspension, not an observed maximum or an uninstrumented baseline. This
  user-reported result follows ADR-0058, not controlled per-change attribution.
  See the [recorded reference](../docs/wake-profiling.md#recorded-pi-reference-user-reported)
  and [active measurement target](../docs/roadmap/hardening.md#high-value-architecture-work).
- The uncommitted CPU-local scheduler/profiler, usercopy-cache, and timer
  optimization experiment was reverted. Its final user-reported release
  average/maximum was 6063/14271 ns with one 417 ns overrun; estimated idle-path
  work was 12538 ns, compared with 12262 ns for the committed reference.
  Preserve the [experimental measurements](../docs/wake-profiling.md#follow-up-pi-results-user-reported)
  as historical evidence, not current-runtime behavior or a measured speedup.
  The target remains an observed maximum below 5000 ns for submission plus
  IRQ-to-EL0 excluding intentional waiting; release latency is not that metric.
- The narrow follow-up removes trace-only queue counter reads and unused timer
  snapshots, defers RR clock sampling until a new quantum is needed, and consumes
  the staged SVC owner once at absolute-sleep admission. Scheduler/profiler locks,
  wait identity, userspace ABI, and frame layout are unchanged. The user reported
  10000 complete idle cycles with no overruns: release average/maximum
  6075/12344 ns and estimated mean work excluding suspension 12177 ns. This is
  instrumented user-reported evidence, not an observed round-trip maximum or
  controlled per-change speedup; deployed FIT identity was not supplied.
- Active wait metadata now retains one exact token while a separate phase
  changes. Clock sleep bypasses the out-of-line dispatcher for buffered handlers;
  ABI and lock ownership are unchanged. Agent-executed Pi UART checks of both
  diagnostic FITs estimated mean work excluding suspension at 12157..12181 ns
  before and 11358..11425 ns after. The [recorded comparison](../docs/wake-profiling.md#wait-layout-and-dispatch-hardware-check-agent-executed)
  retains all three runs, overruns, and uploaded FIT identities; it does not
  establish a sub-5-us observed maximum. The ordinary follow-up FIT also passed
  physical boot and CPU1/CPU2 smoke; three uninstrumented runs reported release
  means 2690..2693 ns and maxima 6927..8385 ns without overruns. No ordinary
  before-FIT comparison or combined round-trip maximum was collected.
- Agent-executed focused submission checks on 2026-10-18 used the same Pi
  diagnostic FIT and alternated full collection with `-F 0:4`. Focused
  SVC-to-handoff means were 5449..5453 ns and paired maxima 12395..12916 ns,
  versus full-mode mean estimates 5566..5575 ns. No runtime code changed:
  focused selection suppresses unselected Rust timestamps, not hook locking
  or lifecycle bookkeeping. Ordinary-kernel submission remains unmeasured.
  See the [focused evidence and limits](../docs/wake-profiling.md#focused-submission-check-agent-executed).
- EL0 sleep uses one scheduler transaction for automatic wait preparation,
  exact timer publication, and commit. Time ownership ends before handoff.
  Usercopy obtains its identity from VM-owned CPU-local installed-root and
  user-access publication, without a scheduler lookup. Idle retains root
  lifetime but not usercopy eligibility.
  See [ADR-0058](decisions/ADR-0058-bounded-sleep-and-vm-owned-usercopy.md).
- POSIX sleep uses one time-owner sleep/quantum publication transaction.
  Single-page private stack reads use EL0 permission translation and
  VM eligibility. Other reads and writes walk the tables to check sharing.
  See [ADR-0059](decisions/ADR-0059-native-counter-sleep-and-active-read-validation.md).
- The native counter-sleep syscall, public helper/header, and rtbench `-C`
  trial interface have been removed. POSIX sleep, internal counter deadlines,
  active-read validation, and batched time publication remain unchanged.
  See [ADR-0060](decisions/ADR-0060-retire-native-counter-sleep-interface.md).
- The retired 2026-10-18 native-sleep trial measured focused submission
  means of 4881..4894 ns with `-C`, versus 5298..5331 ns for POSIX on the same
  diagnostic image. POSIX maxima did not improve; the software-walk control
  retained long tails. No sub-5-us round-trip maximum is claimed. Firmware ARM
  measured-rate queries in U-Boot returned 600 MHz before/after diagnostic boots,
  not a runtime frequency trace. See the [historical evidence](../docs/wake-profiling.md#retired-counter-sleep-experiment-agent-executed).
  On the separate ordinary FIT, three alternating POSIX/native pairs returned
  release means 2643..2683 ns without overruns; these are not round-trip profiles.
- Optional `wake-profile` diagnostics correlate absolute userspace sleeps with
  exact wait identities and raw counter phase observations. Configurable
  heap storage is prepared before START; active collection stays bounded and
  allocation-free. STOP freezes owner-only byte-offset retrieval. Full and
  selected-pair modes distinguish early returns, direct idle wakes, and generic
  selection. Diagnostic artifacts stay separate from ordinary release inputs.
  After STOP, rtbench streams frozen records into fixed per-path aggregates and
  prints interval counts, averages, and maxima directly in the console. There
  is no raw UART export or separate host analyzer. Report sections separate
  execution stages from overlapping totals and deadline references.
  See [profiling procedure](../docs/wake-profiling.md) and
  [ADR-0056](decisions/ADR-0056-bounded-sleep-wakeup-phase-profiling.md).
- Public monotonic observation/resolution use an EL0 physical-counter fast
  path in the shared library; raw clock syscalls retain pointer validation.
  All runtime CPUs permit counter/frequency reads, not timer programming.
  Kernel and userspace conversions retain the same epoch and rounding.
- The scheduler is round-robin and preemptive. A bounded registry
  maps normalized AArch64 hardware identities to CPU0-first logical `CpuId`
  values before scheduler bootstrap. AArch64 retains each logical binding in
  CPU-local `TPIDR_EL1`, making runtime current-CPU resolution O(1); unbound or
  invalid CPUs are rejected rather than treated as CPU0.
- Scheduler contexts are preallocated per logical CPU. Each owns local current,
  idle, ready queue, and initialized/online state; separate CPU-local fixed
  preemption backing keeps lock acquisition independent of shared lifecycle
  storage.
  CPU0 preflights capacity for one idle slot per expected CPU. Every registered
  CPU initializes local idle/current state and becomes online only at first
  saved-frame entry. Runtime scheduler entry points resolve the
  executing CPU once and bind a `CpuScheduler` view for the complete local operation; affinity,
  home-CPU wakeup, bootstrap, and validation retain explicit target selection.
- Production bootstrap provides one idle thread per online CPU and one kernel
  init thread on CPU0; the latter launches and joins userspace `/init`.
- Voluntary scheduling, IRQ exit and initial entry use a direct kernel
  switch; there is no private scheduler SVC. A live exception frame stays
  on the originating stack. Only syscall entry borrows it as `ActiveContext`.
  [ADR-0093](decisions/ADR-0093-direct-kernel-switching.md) details ownership;
  see [stack measurements and Pi comparison](../docs/testing.md#direct-kernel-switching).
- AArch64 checks and enables FP/AdvSIMD per CPU. Each preallocated thread
  stack (64 KiB debug, 32 KiB release) has a 640-byte `KernelContext` for
  x19..x30, SP, ownership and the user bank. Exception frames remain 288 bytes.
  Fork captures live state before publication, including remote placement;
  committed exec clears it. See [ADR-0084](decisions/ADR-0084-el0-fpsimd.md)
  and the [physical Pi comparison](../docs/testing.md#physical-comparison-for-issue-33).
  The four-core register lifecycle probe passed on the Pi. Measured mean
  user-to-user handoff time rose from 627 to 771 ns; no-switch IRQ p99
  remained seven counter ticks. These are instrumented observations, not bounds.
- Only the scheduler handoff and architecture facade pass opaque kernel
  context pointers. Only architecture code interprets register layouts. Context switching remains bounded and
  allocation-free.
- The architected timer runs in per-CPU one-shot nearest-deadline mode.
- `CLOCK_REALTIME` starts at the Unix epoch plus uptime. Any process can
  replace the system-wide time until reboot. No RTC or network synchronization
  is assumed. Picolibc `time()` and `gettimeofday()` read this same clock.
  Raw clock IDs and sleep flags now match Picolibc; kernel and userspace
  must be rebuilt together. See [ADR-0118](decisions/ADR-0118-realtime-clock.md).
- The same architecture counter is the userspace `CLOCK_MONOTONIC` domain.
  Checked nanosecond conversion provides normalized observation and resolution,
  relative sleeps, and drift-free `TIMER_ABSTIME` deadlines without a second
  time source. Representable deadline products use checked native-width
  arithmetic rather than software 128-bit division; wider inputs retain the
  exact fallback and the same overflow and ceiling semantics.
- `kernel::time` owns one preallocated, IRQ-safe deadline queue per logical
  CPU for exact wait deadlines and scheduler quantum expiration. Timed events
  carry their CPU owner; only that CPU inserts events and programs its physical
  timer. Each CPU also owns a fixed expired-event transfer buffer allocated at
  bootstrap. IRQ dispatch releases the queue before one scheduler transaction
  handles the batch and return selection, then applies quantum intent and rearms
  after releasing the scheduler. An enabled-preemption idle/single-wait path
  skips ready-queue insertion and RR work; multi-event/peer paths retain normal
  first-wins completion and round-robin behavior. Idle contexts remain saved.
  Missing event cancellations do not reprogram the timer; remote or IRQ-batch
  cancellation still leaves programming to the owning CPU's timer transaction.
- AArch64 selects the controller statically. Physical timer and scheduler
  IPI stay direct. The [device IRQ domain](../kernel/src/irq/README.md)
  accepts exclusive or shared registrations from any CPU. Device affinity
  is CPU0 and priority Normal at boot. Each input has up to four static or
  Arc-owned handlers. Explicit removal requires callback and controller
  quiescence. Mini UART checks its own AUX bit. One GIC IAR yields at most one peripheral;
  a Pi cascade yields up to 72 distinct inputs from one snapshot. See
  [ADR-0092](decisions/ADR-0092-shared-device-irqs.md).
  QEMU register ownership lives in `arch/aarch64/src/platform/gic.rs`.
  Generic `PlatformInfo` stores a typed controller MMIO map, not GIC fields;
  the low boot handoff keeps two fixed, controller-neutral range slots.
- On QEMU, CPU0 initializes the distributor. Device SPI delivery targets CPU0
  independently of which CPU registers a device.
  Architecture entry initializes each CPU's vector base, banked GICC interface,
  physical-timer PPI, and local `CNTP_*` state. CPU0 preallocates all generic
  deadline queues before PSCI startup. Generic secondary scheduler
  initialization occurs only after local setup, without a duplicate
  interrupt-readiness flag. Secondary timer IRQs are attributed to their
  logical CPU and may make local scheduler handoff.
- Reschedule requests coalesce in `kernel::sync::preempt`. IRQ exit and
  the direct task checkpoint may consume them only at disable depth
  zero; outermost guard release invokes that checkpoint automatically when the
  saved IRQ state is safe.
- Kernel yield under preemption exclusion returns to the same thread. Blocking
  waits and terminal thread/process transitions fail fast under a guard.
- Kernel thread slots, stacks, per-CPU ready queues, remote-ready ingress, and
  handles are bounded and generation-checked. Each thread has immutable
  `home_cpu` selected from `ThreadAttrs` before publication. A remote wake
  publishes into the home CPU's ingress and raises one coalesced targeted
  scheduler SGI. Only that CPU drains ingress into its local ready queue and
  consumes the request through the existing IRQ-return checkpoint. Idle and
  sole-current contexts do not retain a polling quantum; RR deadlines exist
  only while a local runnable peer exists. Migration and remote timer insertion
  are not implemented.
- `ThreadId { index, generation }` directly indexes an occupied bounded slot;
  free and stale generations are rejected without a second scheduler identity.
- A free slot parks its preallocated kernel stack and next wait sequence. An
  occupied `Thread` owns that stack, `KernelContext`, lifecycle/join state,
  active wait metadata, and optional userspace resources.
- After exit selection, the outgoing thread remains occupied in one CPU-local
  retired slot until the next scheduler entry proves execution moved to the new
  kernel stack. Only then can join completion or detached reap publish that
  stack in the free-slot pool. A coalesced self-targeted scheduler SGI guarantees
  that later entry without depending on a timer deadline.
- The private scheduler transition layer exclusively mutates thread state, slot
  generation, current identity, and ready-queue membership. Ready entries carry
  complete `ThreadId` generations; debug and QEMU-test builds run a bounded
  invariant validator after lifecycle transitions.
- Each blocking episode has a scheduler-owned `WaitToken` containing a complete
  `ThreadId`, immutable home `CpuId`, and a checked per-slot sequence. Inline
  wait metadata moves through `Prepared`, `Blocked`, and `Completed`; the
  sequence survives slot reuse.
- Wait-deadline events carry the exact `WaitToken`, while scheduler-quantum
  events carry `ThreadId`; both carry their queue-owning CPU. Stale generations
  and earlier waits by the same live thread cannot complete a later wait.
- Transition selection returns a context-free switch outcome. Context
  save/restore, TTBR0 activation, and switch logging remain in handoff code.
- Sleep and join consume blocked waits automatically. Mailboxes use two
  `WaitQueue` conditions, with bounded registration and wakeups. `Completion`
  latches early notification; reuse requires producer quiescence. Blocking
  `waitpid` joins once on its original syscall stack. Filesystem and UART
  operations sleep on that same stack. Scheduler tokens stay inside
  scheduling, synchronization, timer and profiling code.
- [WaitSet](decisions/ADR-0108-descriptor-readiness.md) waits on several
  distinct queues with a single scheduler wait and optional absolute deadline.
  Single-queue waits share the algorithm without building a source list.
- [Shared-word waits](decisions/ADR-0125-shared-word-waits.md) use the
  same one-shot handoff with a fixed keyed FIFO. The [C interface](../user/c/common/README.md#shared-word-waits)
  supports shared anonymous and tmpfs mappings across independent images.

## Processes and userspace

- Production, examples and guest contracts share a static Picolibc 1.8.12
  sysroot. Genrt provides startup, strict decimal parsing, TLSF and OS adapters.
  Standard calls translate errno and constants; raw SVC remains unchanged.
  Constructors see environ; exit runs handlers, destructors and stream flushing.
  There is no TLS or dynamic linker. See [ADR-0098](decisions/ADR-0098-picolibc.md).
  Clang uses -O0/-O2 for genrt debug/release code, MinSizeRel for Picolibc.
- CRT0 initializes [TLSF](../user/c/common/README.md#dynamic-allocation)
  before main using a 64 KiB extension of the break, or exits with status
  125. `malloc`, `calloc`, `realloc` and `free` use process-owned pools with
  16-byte alignment. Growth adds one pool per miss (at least 16 KiB);
  free does not shrink the break. See [ADR-0088](decisions/ADR-0088-userspace-tlsf.md).
- `/bin/rtbench` uses the existing monotonic time/sleep ABI for absolute
  periodic releases that never reset after overruns. Required decimal options
  select a nonzero u64 period, a nonzero u32 step count and 0..UINT32_MAX unsigned-add
  payload operations per step, preserved by a register compiler barrier.
  Sample storage scales with `-n`; optional return and verbose buffers are
  allocated only when requested, before measurement. Profiling retains the
  26213-record session limit. Release latency is S-R; elapsed TET is E-S, including
  preemption; only E greater than the next release is an overrun. Each
  non-overrun iteration includes an absolute sleep, even after the final
  sample, with preflight horizon R[0]+period*steps. No normal measurement I/O
  occurs. Checked timestamps, horizon/release arithmetic, and post-run sums
  fail rather than wrap. Summary averages/maxima/overrun count and deterministic
  result are emitted afterward; per-STEP rows require verbose `-v`. CLI errors
  exit 2 and runtime/arithmetic/output failures exit 1. Host tests execute the utility
  with controlled time/output, and existing QEMU contracts cover exact product
  execution and CPU1 placement. The [unprofiled hardware results](../docs/testing.md#raspberry-pi-hardware-result-user-reported)
  record user-supplied physical Pi CPU3 runs at 8000 ns and 15000 ns periods,
  each with 1000 steps and 30 operations. Hardware observations remain
  separate from emulator verification and certified timing bounds.
- The bounded process table owns process state, TTBR0 address spaces, loaded
  ELF segments, cwd, file descriptors, relationships, terminal status, and
  `main_thread: ThreadId`.
- Every live process, its main thread, and its `AddressSpaceId` share one
  immutable `CpuId`. Process binding occurs in a bounded pre-ready publication
  hook before the scheduler exposes the exact thread ID in a ready queue or
  remote ingress.
- Each process-table slot contains a generation and one identity-independent
  `Process` aggregate. `ProcessResources` groups its address-space/image bundle
  with `ProcessFileState`; operation modules remain separate without changing
  ownership or synchronization semantics.
- A user thread owns its `OwnedUserStack` and retains only a non-owning
  `AddressSpaceId`. Scheduler code stores no `ProcessId` or process metadata;
  the process table resolves the current process in O(1) through a fixed
  thread-slot reverse index that validates `ThreadId`, `ProcessId`, and
  `main_thread` generations.
- `fork` eagerly clones the user address space and process resources. By
  default the child keeps the parent's owner; `sched_setforkaffinity` may set,
  replace, or reset a process-owned one-shot CPU for the next successfully
  published child. Failed staging preserves it and children never inherit it.
- `sched_getaffinity` reports that immutable owner as exactly one bit in a
  fixed 1024-bit userspace `cpu_set_t`. PID `0` selects the caller; positive
  generation-bearing PIDs may select another unreaped process.
- `execve` captures a static AArch64 ELF through ordinary VFS Open/Stat/Read,
  including FAT32, before staging the replacement. A private OFD consumes no FD
  slot. Owned args, bytes and transactions survive blocking calls. Short reads
  continue; premature EOF fails without replacing the old process. The ELF loader
  receives a slice of owned bytes, never a backend-provided permanent slice.
  Peak memory increases by the file buffer. Capture requires accurate regular-file
  metadata and is not atomic against writers. Initial `/init` remains an archive
  bootstrap policy. See [ADR-0075](decisions/ADR-0075-vfs-backed-executable-capture.md).
- Exit, abort and fault release the heap before switching out. `process_join` and
  `waitpid` use ordinary thread join/reap to release the stack, ELF and root.
  `waitpid` accepts a positive direct child PID or `-1` with options `0`.
  Picolibc's `wait` uses the latter. The parent blocks on its queue only
  when eligible children exist but none has published a terminal status.
  See [ADR-0117](decisions/ADR-0117-wait-any-child.md).
  Picolibc's `abort()` calls the port's `raise(SIGABRT)`. The parent sees
  signal termination, distinct from `exit(134)` and a user fault.
  See [ADR-0116](decisions/ADR-0116-process-abort.md).
- Lower-EL faults terminate the attributed user process and remain joinable;
  current-EL kernel faults stay fatal. [Panic recovery](decisions/ADR-0106-panic-recovery.md)
  defaults to a one-shot 3000 ms watchdog reset on Pi and halt on QEMU virt.
  The [build policy](../arch/aarch64/platform/panic.toml) also controls fatal
  initialization errors and kernel allocation failure.
- The syscall ABI supports `openat`, `read`, `write`, `close`, `dup`, `dup2`,
  `fsync`, `lseek`, `getdents64`, `mount`, `mkdirat`, `unlinkat`, `fcntl`,
  `renameat`, `truncate`, `ftruncate`, `sync`, `umount`, `poll`, `umask`,
  `uname`, `sethostname`, `sysconf`, `pathconf`, `ttyname`, `realpath`,
  `fstat`, `fstatat`, `faccessat`, `fchmodat`, `fchownat`, `utimensat`,
  `symlinkat`, `readlinkat`, `mknodat`,
  `chdir`, `getcwd`, `brk`, `fork`, `execve`, `waitpid`, `sched_setforkaffinity`,
  `sched_getaffinity`, `clock_gettime`, `clock_getres`, `clock_settime`, `clock_nanosleep`,
  Linux-shaped `reboot`, `exit` and `abort`. Failures use negative errno. Restart and
  power off use PSCI on QEMU and the watchdog/firmware backend on Pi. Both
  are terminal on success and allocate nothing; all processes may
  currently request them because credentials are not implemented.
- [Metadata updates](decisions/ADR-0119-file-metadata-updates.md) use the
  pinned inode for chmod, chown and utimens, including FD variants after
  rename or unlink. FAT32 persists its read-only attribute, UTC access
  date and two-second mtime, not arbitrary POSIX mode bits or owners.
  The single identity, read-only mounts and creation mask are unchanged.
- [System identity](decisions/ADR-0111-system-identity.md) shares build
  metadata between uname and procfs. The kernel initializes a single
  nodename to `genrt`. Init optionally sets it from `/etc/hostname`;
  gethostname reads it through uname.
- [Configuration queries](decisions/ADR-0112-configuration-queries.md)
  use kernel-derived limits for fixed properties, scheduler and boot
  state for processor counts, and pinned mounts for filesystem limits.
  Picolibc supplies `confstr(_CS_PATH)` locally.
- [Single-user identity](decisions/ADR-0113-single-user-identity.md)
  supplies real and effective UID/GID zero to libc and VFS without
  per-process credentials. Picolibc resolves `root` through the stock
  initramfs account files. There is no authenticated login or privilege
  bypass.

## Filesystem and console

- [File creation masks](decisions/ADR-0110-file-creation-mask.md) start at
  `0022`, copy on fork and survive exec. FAT32 does not persist Unix modes.
- [mkstemp and mkdtemp](../user/c/common/README.md#temporary-files-and-directories)
  use exclusive open and mkdir in a caller-selected writable directory.
  The stock `/init` mounts [tmpfs](decisions/ADR-0123-tmpfs.md) at `/tmp`
  and `/dev/shm` before disk entries. Each instance has its own sparse stores and quota.
  Only an explicit `size=` limits the mount in bytes; otherwise it draws
  from the shared frame pool without reserving memory.
  Detaching by target or rebooting discards contents. No disk fallback.
- [Directory streams](decisions/ADR-0100-directory-streams.md) use batched
  getdents64 and directory rewind over the leased OFD. Picolibc DIR holds
  read-ahead for ls and shell completion. Conventional open, mkdir, unlink
  and rmdir delegate to directory-relative operations. Raw syscall numbers
  3 and 24 through 26 were retired; rebuild kernel and static ELFs together.

- [File metadata and access](decisions/ADR-0099-file-metadata.md) support
  descriptor and directory-relative queries, including covered locations.
  Picolibc also exposes `stat`, `lstat` and `access`. Use `ls -n` for
  numeric IDs or `ls -l` for names; mode queries do not authorize execution.

- QEMU loads a deterministic uncompressed `newc` initramfs into a reserved
  physical region. The kernel mounts it as a readonly ramfs index.
- A mount-aware VFS owns pathname traversal and dispatch to filesystem
  backends. Ramfs remains the archive-backed readonly root; disk mounts are
  published and [removed](decisions/ADR-0107-dynamic-unmount.md) on userspace requests.
  `umount=41` rejects busy and protected roots, synchronizes unlocked,
  and releases a partition claim only after successful removal.
  A [location](decisions/ADR-0101-typed-vfs-objects.md) pairs a mount with a canonical
  dentry. Each filesystem weakly caches dentries by parent and stored name,
  and inodes by number. Typed backend data and explicit open-file methods
  replace generic dispatch. Paths are assembled from live ancestry.
- The first initialization task mounts [devfs](decisions/ADR-0103-devfs.md)
  at `/dev` before EL0. The independent append-only device registry supports
  character and block nodes. [Disks and partitions](decisions/ADR-0105-block-devices.md)
  are read-only raw block nodes with byte offsets and capacities. Device opens
  use normal VFS descriptions, including both UART nodes. The sixteen runtime
  slots are shared by virtual mounts and disk partitions.
- [procfs](decisions/ADR-0104-procfs.md) is mounted at `/proc` before
  namespace publication, including diskless boots. `uptime`, `version`,
  `meminfo`, `cpuinfo` and `mounts` are read-only per-open reports. Kernel providers
  can register and withdraw nested directories and generated files, serve
  binary snapshots, stream records or accept bounded commands. No production
  control is registered. See the [provider guide](../kernel/src/fs/README.md#generated-files).
- Registration checks primary MBR slots once. Invalid layouts leave only
  the disk. `mount=23` requires an existing absolute target directory and
  flags zero or readonly. `vfat`/`fat32` resolves a partition path through
  VFS with NULL data. `tmpfs` uses its type as the source, without a disk,
  and accepts NULL or a `size=<bytes>` string. SMP-safe publication retains
  old cwd/OFD references and rejects conflicts and duplicate partition caches.
  `/init` reads `/etc/fstab` from initramfs and execs `/bin/shell` afterward.
  Missing or empty fstab skips all entries; malformed or unreadable input
  stops initialization. After tmpfs, init requests disk0 partitions 1 and 2
  at `/mnt/disk` read-only and `/mnt/disk/DATA` read-write. Failures warn on
  stderr and do not skip later entries or shell startup, even when all fail.
  No disk-root fstab or fallback remains. See
  [ADR-0073](decisions/ADR-0073-best-effort-init-mounts.md).
  Partitions share one exclusive physical owner through blocking reservations,
  never a spinlock spanning I/O. Early boot performs no disk I/O.
  Pi late bootstrap now binds an SDHC-only SDHOST PIO owner; firmware clock
  bounds, GPIO48-53 ALT0 and masked GPU IRQ56 are validated before takeover.
  Property messages use isolated PoC-maintained physical backing retained on
  unanswered submissions. The common FAT/VFS has no Pi-specific branches.
  Physical read-only tests on SE16G SDHC detected 30244864 sectors and matched
  U-Boot's CRC32 for the complete 3023104-byte start.elf. Boot-partition and MBR
  CRCs remained unchanged after reset. A [separate DATA test](../arch/aarch64/platform/raspberrypi-3b-plus/README.md#physical-data-write-and-reboot-readback)
  verified a 5000-row file in the guest after reboot, not explicit fsync,
  host-side checksum agreement or physical fault recovery.
  Loader-provided boot-medium selection is not implemented. See the
  [storage bootstrap backlog](../docs/roadmap/hardening.md#storage-bootstrap).
  Repeatable `--disk` shares ordered attachments with DTB generation;
  diskless command/release composition is unchanged. See [storage](../docs/storage.md)
  and [ADR-0072](decisions/ADR-0072-runtime-mounts-and-userspace-init.md).
- `cargo xtask disk-create` explicitly provisions a new empty MBR/FAT32 data
  image for QEMU by default. Optional `--layout` schema-1 TOML declares up to
  four primary FAT32 partitions with labels, sizes and source directories;
  the last size may be omitted. Source paths are relative to the manifest.
  Sorted files, dotfiles and empty directories are copied with fixed FAT
  timestamps; disk source trees supply data and mountpoint directories only.
  The example fstab is `examples/storage/initramfs/etc/fstab`, selected with
  `run-aarch64 --initramfs-root examples/storage/initramfs`.
  `sfdisk` chooses alignment; `mkfs.fat` chooses cluster size. The default total
  is 128 MiB.
  Existing output paths are never overwritten;
  a privately staged, formatted image is published with a no-clobber hard link.
  Ordinary `--disk` attachment still never creates or formats images. See
  [disk preparation](../docs/storage.md#create-a-data-disk).
- One resident `kernel::dtb::RuntimeDtb` is published after MMU entry and reused
  by boot memory, CPU/PSCI, chosen payloads, UART discovery and late probing.
  Shared framing/status/MMIO translation is separate from device policy.
  AArch64 `platform/bootstrap::init_early` owns essential boot setup without
  heap allocation; `init_devices` performs late matching, MMIO mapping and
  device registration in the IRQ-enabled init task after runtime VM/heap.
  The selected GIC's firmware domain is resolved once per late discovery.
  The independent pre-MMU parser extracts only mapping inputs, including the
  Pi ARM-local window. See
  [ADR-0069](decisions/ADR-0069-shared-runtime-dtb-and-staged-probe.md) and
  [ADR-0076](decisions/ADR-0076-dtb-owned-pi-interrupt-resources.md).
  Concrete controller implementations
  live in `platform/block`; `virtio_block` receives mapped resources and owns
  transport identification, queue/DMA storage and bounded request execution.
  Neither driver parses DTB nodes or selects platform resources. On Pi, SDHOST
  negotiates optional 3.3 V High Speed (up to 50 MHz) using CMD6 when the board
  permits it; otherwise transfers stay at up to 25 MHz. SDHOST owns
  allocation-free native multiblock PIO and bounded cleanup with permanent
  poison after uncertain controller failures; it never replays writes or
  power-cycles a potentially programming card. See
  [ADR-0074](decisions/ADR-0074-raspberrypi-sdhost-and-firmware-mailbox.md).
- [DMA memory](../kernel/src/dma/README.md) supplies coherent VirtIO backing
  and non-coherent Pi property messages independently of engine channels.
  Pi bootstrap intersects DTB and firmware masks. The BCM2835 engine leases
  Normal and Lite channels, chains finite memory and paced FIFO operations,
  and uses shared or dedicated IRQs with scheduler completions. Reusable
  chains support variable prefixes, duplex port bindings, guarded PIO and
  joint peripheral/DMA waits. The SDHOST endpoint is discovered but not
  authorized for DMA; storage and UART still use PIO. Only `--dma-test`
  runs the Pi diagnostics. The [recorded board checks](../docs/testing.md#raspberry-pi-dma-verification)
  predate dynamic transfers. See [ADR-0094](decisions/ADR-0094-dma-ownership.md)
  and [ADR-0097](decisions/ADR-0097-reusable-dma.md).
- [File lifetime](decisions/ADR-0102-file-lifecycle.md) separates unlink
  and replacement from last close. Open regular files survive with zero
  links. Live directories and mountpoints still reject removal. Rename
  moves the canonical binding across directories within one mount.
  FAT defers detached chain release to subsequent volume work or sync.
- FAT uses a local extension of resident-fat 0.3.1 with one persistent filesystem and one
  canonical file handle per live opened inode under a volume lease. IDs
  for existing objects use parent cluster and entry slot. An index tracks
  only additions and moves since mount. Enumeration creates no child inodes and
  there is no visited-object cap. OFDs
  share current file metadata but keep independent positions. Small library
  metadata allocations are permitted; generic reusable staging is unchanged.
  A private Send wrapper admits only the library's default epoch clock.
  Explicit `fsync=20` publishes FAT/FSInfo then flushes the device without
  unmounting; close/drop perform no I/O. FAT submits partial edges and up to
  128 aligned sectors per call from OFD storage. Only confirmed calls advance
  the position; failed batches are never replayed. Device and inconsistent
  metadata failures latch. See [batched FAT I/O](decisions/ADR-0096-batched-fat-io.md).
  FAT has no global call/time budget; actual device deadlines remain in the
  driver. A complete filesystem operation has no hard wall-time guarantee.
  BPB validation and partition-capacity checks use the library; the adapter
  retains only overflow/root/FSInfo and unsupported-feature checks. Absent
  FSInfo is supported without validating the unused backup-sector field.
  See [ADR-0067](decisions/ADR-0067-resident-fat-and-canonical-file-handles.md),
  [driver-owned timeouts](decisions/ADR-0068-driver-owned-storage-timeouts.md),
  and the [library comparison](../tests/storage/fat-poc/README.md).
- [Symbolic links and special nodes](decisions/ADR-0120-symbolic-links-and-special-nodes.md)
  use the shared VFS walker, typed inode methods and Picolibc wrappers.
  Mutable testfs stores real link targets and inert device metadata.
  Production FAT32 can create regular files with mknod but cannot store
  links or device nodes. Only devfs registrations open devices.
- [`realpath`](decisions/ADR-0115-realpath.md) resolves existing paths
  through the VFS and returns visible canonical names without opening a
  descriptor or changing cwd. The caller supplies `PATH_MAX` bytes or
  requests an owned string with a NULL destination.
- Processes have bounded FD tables and mount-aware cwd references. All 32 slots
  refer to VFS descriptions. Initial stdio uses three independent opens of
  `/dev/console` (5:1). Open and dup select the lowest free slot;
  dup2 atomically replaces a validated destination. Fork shares descriptions,
  file/directory positions and terminal state. Fork copies FD_CLOEXEC
  per slot. Successful exec detaches marked slots. F_GETFD/F_SETFD operate
  on slots; F_GETFL/F_SETFL expose access and change shared O_APPEND and
  O_NONBLOCK. [Poll](../kernel/src/fs/README.md#readiness-and-file-status)
  observes pinned targets without taking the I/O lease. Files and block
  devices are synchronous; console and raw UART share RX/TX readiness queues.
  The exclusive `/dev/uart0` (4:0) description stays image-private across
  dup, is skipped on fork and detached on successful exec. Syscall 28 is
  [retired](decisions/ADR-0109-devfs-uart.md). [YMODEM utilities](../docs/uart-transfer.md)
  use nonblocking open, poll and monotonic deadlines in userspace.
  Backend work and final resource destruction run outside process/scheduler
  critical sections. [Blocking VFS](decisions/ADR-0095-blocking-vfs.md)
  operations resume where they slept, without issuing another syscall.
- Open provisions reusable I/O staging per OFD, with a 4096-byte
  baseline. Read, write and getdents64 reuse it across calls; no pending call is
  stored in the process. Capacity grows only when insufficient. File I/O accepts
  the full signed-representable request count; generic usercopy has no fixed
  byte cap and validates the whole range before copying. Individual names,
  stdin and profiling retain their own bounds.
  See [ADR-0063](decisions/ADR-0063-reusable-open-description-io-storage.md) and
  [ADR-0066](decisions/ADR-0066-usercopy-length-and-owned-io-growth.md).
- A test-only second backend exercises generated and writable files, independent
  mounts, blocking operations, and process ownership through the same VFS
  interfaces. It is absent from production artifacts. See
  [ADR-0062](decisions/ADR-0062-mount-aware-vfs-and-shared-open-descriptions.md).
- The stock data tree contains only four files in `/etc` (fstab, group,
  hostname, passwd) and the four license/notice files in `/usr/share/licenses`.
  xtask validates it before adding executables and mountpoints.
- `/init` is a separate freestanding initializer; it validates initramfs fstab,
  sets the default environment, mounts automatic entries and execs `/bin/shell`
  in the same process. [One registry](../user/c/programs.toml) selects ten native
  and [69 sbase](../docs/sbase.md) standalone executables and their invocations.
- `/bin/sleep` accepts fractional seconds to nanosecond precision via the
  existing relative sleep ABI. See [ADR-0121](decisions/ADR-0121-sbase.md).
- The shell prints a six-line ASCII logo only when stdin and stdout are
  terminals, followed by the release and architecture. The prompt shows
  login, hostname and cwd, falling back to `#` for narrow terminals or long
  paths. The editor has a fixed 16-entry history with draft/cursor restoration,
  CSI/SS3 Left/Right, cursor-relative insertion/Backspace, and Alt+Backspace
  word/path-component deletion. Tab retains bare command completion for builtins
  and `/bin` ELF images and adds streamed filesystem paths in arguments and
  redirects, preserving typed suffixes. Scroll-aware ANSI redraw reserves rows
  and uses an initial cursor-position report, with an 80x24 fallback. The
  line (up to 64 KiB) and argv grow on the heap. Only exec enforces the
  argument block budget. Host editor tests and the production-shell QEMU
  contract cover history, completion, bounds, and escape recovery.
- The shell supports external-command stdout `>` and `>>` using child-only
  open/dup2 before exec. Builtin redirection and malformed syntax are rejected.
  The parent retains its original UART descriptors. See
  [ADR-0071](decisions/ADR-0071-unified-descriptors-and-shell-redirection.md).
- [Terminal identity](decisions/ADR-0114-tty-core.md) belongs to the logical
  TTY shared by independent console opens. The [TTY](../kernel/src/tty.rs)
  opens `/dev/console` and uses a shared transport for I/O and readiness.
  `isatty`, `ttyname` and `ttyname_r` query a pinned description without
  leasing the I/O buffer.
  `/dev/uart0` is never a terminal; raw ownership suspends console I/O
  without changing its terminal identity.
- Text and raw UART share one 2 KiB RX ring (256-byte text limit) and a
  32 KiB TX ring. After boot, producers prime the FIFO and CPU0 services
  RX and pending TX refills. [Text writes](decisions/ADR-0082-text-uart-admission.md)
  and [raw writes](decisions/ADR-0083-raw-uart-admission.md) complete at queue
  admission. The TTY expands only text LF to CRLF, outside the port lock.
  Raw activation requires idle hardware. A coalescing per-CPU alarm checks
  final drain and recovery outside the time lock. Normal last close retains queued
  binary bytes ahead of later text without waiting for physical completion;
  clean release has no post-prompt delay. Emergency output bypasses the queue.
  See [ADR-0080](decisions/ADR-0080-shared-uart-transport.md).
  Stdin, mailbox, and process owner state use IRQ-safe SMP locks; completion
  occurs after the owner is released. Editing and command policy remain in EL0.

## Verification and releases

- `cargo xtask check` is the host/build gate.
- `cargo xtask test-aarch64` runs declarative QEMU contracts.
- `cargo xtask ci` is the canonical merge gate.
- Guest assertions use the test-only `GTRT/1` protocol; terminal cases also
  check the QEMU lifecycle and the storage case inspects the disk on the host.
  Human UART logs are diagnostic only.
- Test markers, protocol code, and test provenance are rejected from production
  kernel and initramfs artifacts.
- Release packaging dynamically tests exact production executables in
  controlled contract images, structurally verifies the release initramfs, and
  emits deterministic archives and checksums.
- Release bundles run without a source checkout through generated `run.sh`:
  one CPU by default or `-c 1..4` with matching packaged DTBs. Launcher and
  standalone guide commands share the canonical QEMU configuration. Every
  payload is hashed; tar metadata includes executable launcher permissions.
- `dist` additionally emits a versioned Raspberry Pi 3B+ FIT and manifest,
  covered by the shared `SHA256SUMS`. The Pi kernel receives structural,
  composition, and FIT checks, not an automated physical boot claim. Its
  initramfs is byte-identical to the QEMU release's verified production CPIO;
  no contract-tested userspace is rebuilt. Metadata records platform features,
  component hashes, hardware tools, and the verification scope. See
  [ADR-0061](decisions/ADR-0061-raspberrypi-fit-release-artifacts.md).

## Current boundaries

- Secondary CPUs execute permanent idle, explicitly pinned kernel threads, and
  independently owned user processes. They handle their local timer and
  targeted scheduler notifications; device IRQs remain CPU0-owned.
- There is no migration, CPU hotplug, remote timer insertion, shared userspace
  address space, ASID support, or userspace TLB shootdown. Shared runtime owners
  are cross-CPU locked and remote-ready publication uses targeted scheduler
  IPIs.
- EL0 supports FP32, FP64 and 128-bit NEON. No SVE, SME or kernel FP math.
- No ASIDs, copy-on-write, demand paging, recoverable usercopy faults,
  asynchronous signals or multiple user threads within one process.
- No GPT/extended partitions, page cache, arbitrary ownership changes,
  forced unmount, or terminal line discipline. FAT is not crash-consistent.
- Kernel TTBR1 mutation remains limited to the current mapping granularity.
- Heap growth and comprehensive hardware latency certification are deferred.
