# Device interrupts

[The registry](mod.rs) associates a validated device input with one exclusive
handler or up to four explicitly shared handlers. A driver owns its device
registers and clears its own condition. Physical timers and scheduler IPIs
bypass the registry.

## Driver contract

Bootstrap resolves a `DeviceIrq` from firmware. Probing can run before the
heap or later on a different CPU from the interrupt recipient:

```rust
let registration = irq::register(resources.irq, device)?;
device.configure_interrupts();
registration.enable()?;
```

- Use `register_shared` for a wired shared input. Each instance needs a
  distinct address (not a zero-sized object) and must return `NotMine`
  without side effects for a peer's interrupt. The first claim configures
  the masked line; subsequent claims must agree on sharing and trigger.
- `register` and `register_shared` borrow static instances. For a late
  device use `register_owned` with an existing `Arc` and explicit sharing.
  Keep the unique registration for later control. Dropping it leaves the
  handler installed, including its registry-owned reference.
- First enable publishes before hardware unmask. Quiesce the device's own
  interrupt source before disabling its action; only the last disable masks
  the controller. A captured callback can still run after disable.
- In task context call `unregister(&mut self)` before releasing resources.
  `Busy` leaves the participant disabled but owned. Retry after IRQ completion,
  never spin with IRQs masked. Success invalidates the handle and releases
  owned storage outside the lock. No teardown runs in interrupt context.

## Policy

The [boot policy](../../../arch/aarch64/src/interrupts.rs) gives the domain
one logical recipient (CPU0) and one priority (Normal). It is independent of
the registering CPU. GICv2 translates this to a target byte and device
priority below timer and IPI. BCM2837 routes the whole peripheral cascade,
not individual devices, and has no per-input hardware priority. There is no
live rerouting or userspace policy interface.

## Dispatch

Each controller has a static domain indexed by input. A single atomic
operation pins the enabled set. Every member runs once, even after another
reports `Handled`. No callback holds a registry lock or clones an Arc.
An empty delivery is masked immediately. All-unclaimed deliveries increment
`unhandled`. After eight consecutive misses, each delivery makes a nonblocking
attempt to mask the unchanged set. After containment, clear the peripheral
fault and explicitly re-enable the affected participants.

A handler must do bounded work, acknowledge the device, and may notify an
existing waiter. It cannot change the return frame or perform a scheduler
handoff. The architecture takes at most one timer or IPI checkpoint and
finishes the controller transaction. No worker thread, allocation, waiting,
logging or DTB parsing is needed.

See [AArch64 IRQ lifecycle](../../../arch/aarch64/README.md#exceptions-irq-and-task-return)
and [ADR-0092](../../../memory/decisions/ADR-0092-shared-device-irqs.md).
