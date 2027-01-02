# Process subsystem

`process` is the architecture-neutral owner of process policy. Its facade in
`mod.rs` is the only interface used by syscall, init, and AArch64 fault code.

| Module | Responsibility |
| --- | --- |
| `id`, `state` | Generation-checked identity and pure lifecycle/fault types |
| `error` | Private operational errors and errno conversion |
| `affinity` | Immutable owner lookup for current or explicit process IDs |
| `record` | Identity-independent `Process` aggregate and process metadata |
| `table` | Generation-plus-process slots, global table, and O(1) `ThreadId` reverse index |
| `resources` | Process-owned image/address-space bundle and `ProcessFileState` |
| `files`, `image` | Process-local FD/cwd state, ELF, argv/envp/stack preparation and heap access |
| `access` | Current-process FD/cwd facade orchestration over the table |
| operation modules | Existing spawn, fork, exec, wait, lifecycle, and fault paths |

`ProcessSlot` contains only its generation and one identity-independent
`Process`. That aggregate owns `ProcessState`, `ProcessResources`, parent and
main-thread relationships, terminal status, and one consumer claim.
`ProcessResources` owns the address space, ELF image, and
`ProcessFileState { FdTable, cwd }`; it never contains a user stack. The
corresponding `Thread` owns its `OwnedUserStack` and retains only a non-owning
`AddressSpaceId`.

The address space owns the [process heap](../memory/README.md#process-heap).
The sole thread checks out the break and [dynamic mappings](../memory/README.md#dynamic-mappings)
under process-table ownership, leaving the ID available to affinity queries.
It returns them on both success and failure. Fork copies the borrowed stack
before any wait and duplicates shared pins outside preemption exclusion.
Successful exec replaces the entire image. Exit, abort and fault release the
dynamic regions and files before publishing status, without waiting for reap.

The [file creation mask](../../../memory/decisions/ADR-0110-file-creation-mask.md)
belongs to the process, not its open descriptions. Init starts at `0022`.
Fork copies it with cwd and the FD table. Exec never replaces the mask.

FD slots own references to VFS open descriptions. The initial process opens
`/dev/console` three times for replaceable stdin, stdout and stderr. Fork
shares ordinary descriptions and offsets but skips every image-private
raw UART alias. Independent opens remain independent. Dup2 replaces a destination atomically
under table ownership and releases its old reference after unlocking.
Fork copies each slot's FD_CLOEXEC bit. By contrast, O_APPEND and O_NONBLOCK
belong to the [shared description](../fs/README.md#readiness-and-file-status).
Poll pins its targets before waiting and never holds the process lock across
a readiness check.
Exec retains the mount-aware cwd. It detaches marked descriptors and private
UART aliases only at successful image commit. Clearing a bit never changes
UART inheritance. See [ADR-0100](../../../memory/decisions/ADR-0100-directory-streams.md).
Process locks protect only bounded
reference transfers, never backend callbacks, usercopy or final destruction.
All terminal paths and failed staging detach resources before task-context cleanup.
The process holds no pending file call. Blocking operations resume on their
original kernel stack. The open description lends its request and staging
through completion, copyout and offset commit.
See the [VFS guide](../fs/README.md) and
[ADR-0062](../../../memory/decisions/ADR-0062-mount-aware-vfs-and-shared-open-descriptions.md).

Runtime exec receives complete kernel-owned ELF bytes, not a path or permanent
backend slice. VFS owns read-only opening, metadata, buffered capture and blocking
I/O; argv/envp are copied once before payload waits. Process code keeps
the existing staging and atomic replacement. Precommit failures preserve the old
image, stack, descriptors and cwd; no old-image usercopy occurs after commit.
Both initial spawn and exec reserve 64 KiB below the initial SP for the
working stack. Above SP, the [entry block](../../../user/c/aarch64/README.md#execve-initial-stack)
takes only the pages needed for the aligned pointer table and strings.
Argument capture rejects more than 64 KiB with `E2BIG` before staging;
insufficient frames return `ENOMEM`.
Captured bytes are released after eager segment loading. Initial `/init` remains
an archive bootstrap source. See
[ADR-0075](../../../memory/decisions/ADR-0075-vfs-backed-executable-capture.md)
for memory cost and concurrent-writer limitations.

Every live process has one immutable logical CPU owner. Before main-thread
publication, process code assigns that same owner to the completed address
space and the thread's `home_cpu`. Publication holds process-table ownership
while a bounded scheduler pre-ready hook binds the exact `ThreadId`; only then
can the scheduler expose the thread through a local ready queue or remote
ingress. The scheduler remains unaware of `ProcessId`.

`sched_setforkaffinity(cpu)` stores a process-owned one-shot override for the
next successfully published child. A later call replaces it, `-1` resets it,
and failed pre-publication staging preserves it. A child starts without an
override. Default fork placement uses the parent's immutable owner; `execve`
preserves that owner.

`sched_getaffinity(pid, cpusetsize, mask)` reads the same immutable process
owner under short process-table ownership and copies a one-bit, fixed userspace
mask only after releasing that lock. PID `0` resolves through the current
thread reverse index; a positive generation-bearing PID may name another
unreaped process. The query does not expose `CpuId`, kernel CPU capacity, or a
runtime migration operation.

The table publishes and clears the reverse index with `main_thread`; scheduler
code never stores or resolves a `ProcessId`. Its IRQ-safe SMP lock covers only
bounded slot/index mutation. It is released before waiter completion,
scheduler handoff, user copy, parsing, or resource cleanup.

Normal exit, explicit abort and attributed EL0 faults all use
[the same terminal transition](lifecycle.rs). The process table preserves
`Exited(code)`, `Aborted` or `Faulted(fault)` until consumption. The
scheduler needs only the thread exit, never a signal number or a process
cause. The [wait adapter](wait.rs) exports a private abort tag; libc
translates it to `SIGABRT`. See [ADR-0116](../../../memory/decisions/ADR-0116-process-abort.md).

`waitpid` validates optional status storage before claiming a child. A
positive PID selects a direct child in O(1), even while it runs. `-1` scans
the bounded table, skipping live, unpublished, foreign and claimed entries.
Selection and the single-consumer claim share the table lock. No eligible
child means `ECHILD`. If eligible children exist but none is ready, the
parent subscribes to its slot's stable queue and checks again before sleep.

An `Exiting` child releases its regions and files outside the table lock,
then publishes `Zombie` and its status together. Notification happens
after unlocking. A wake is only a hint: the scan compares full parent
generations. Both selectors join the chosen main thread without the table
lock before reclaiming its image. The original syscall resumes and copies
status through a fresh usercopy check. See
[ADR-0117](../../../memory/decisions/ADR-0117-wait-any-child.md).

Operation modules use sibling interfaces, never the public facade. Table
critical sections cover slot/index and bounded process-local mutations;
scheduler handoff, user copies, parsing, thread join/reap, and address-space
destruction occur after the table guard is released. Transactional staging and
rollback ownership refactoring are deferred.
