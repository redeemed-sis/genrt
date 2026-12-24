# feat(procfs): expose IRQ statistics, affinity and priority

## Motivation

Runtime placement of device interrupts is a system policy, not a driver
choice. Build on the [device IRQ domain](../../kernel/src/irq/README.md)
from [#37](https://github.com/redeemed-sis/genrt/issues/37). An operator
should be able to inspect delivery on a multicore system and keep unrelated
interrupts off a real-time CPU without rebuilding drivers.

## Scope

- Implement a generated procfs backend using the existing VFS. Mount it at
  `/proc` during startup. Files must support ordinary open, partial reads,
  offsets, EOF, close and directory enumeration. No on-disk files.
- Provide `/proc/interrupts` with stable kernel IRQ identifiers, registered
  device names, per-CPU delivery counts and unhandled counts. Show shared
  participants on the same line. Count one delivery, not one per callback.
  Identify timer and scheduler IPI separately as read-only system sources.
- Expose `/proc/irq/<id>/smp_affinity` (hex logical CPU mask),
  `effective_affinity` (read-only), `priority` (high, normal, low) and
  `spurious` (read-only). Document identifiers, units, counter wrap and
  snapshot consistency. Start with one online destination per route.
- Add administrative IRQ policy operations in the kernel. Keep boot defaults
  usable before procfs mounts. Do not expose controller registers to VFS or
  let drivers override routing. Policy belongs to the whole shared line.
- On GICv2, translate the logical CPU through the registered interface
  binding. On BCM2837, expose a single writable route for the peripheral
  cascade; child affinity is inherited and read-only. Report unsupported
  priority changes explicitly. Do not claim hardware preemption on Pi.
- Require an explicit authorization mechanism for writes. Until one exists,
  keep policy files read-only. Reject empty, malformed, offline or unsupported
  targets, reserved priorities, stale handles and writes to system sources.
  Rejected changes must not affect live delivery.

## Real-time and lifecycle constraints

No allocation, formatting, filesystem access or new global lock in IRQ
dispatch. Snapshot counters and names safely across registration and
unregistration; format in task context outside IRQ locks. Bound memory per
open. Serialize administrative writes with line changes and synchronize
in-flight callbacks, pending interrupts and controller completion before a
route change. Do not drop pending edges or enable a previously masked line.

## Acceptance criteria

- [ ] Host tests cover snapshots, partial reads, shared-line accounting,
  invalid and unauthorized writes, and teardown during an open snapshot.
- [ ] Four-CPU QEMU tests read procfs through production userspace, move
  a test SPI between CPUs, check counters and priority readback, verify
  mask preservation and exercise rejected changes during live delivery.
- [ ] Pi mocks verify cascade ownership. Verify console, YMODEM and timer
  behavior on a Pi 3B+ and compare CPU3 rtbench before and after the change.
- [ ] Document configuration examples, authorization, controller limitations,
  concurrency rules and measured cost; update the VFS and IRQ guides and ADRs.

## Non-goals

General Linux procfs compatibility, process inspection, a duplicate sysfs
control plane, interrupt balancing, threaded or nested handlers and userspace
interrupt delivery.
