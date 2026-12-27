# DMA memory and finite transfers

Two interfaces serve different owners. A bus master such as VirtIO needs
device-visible memory, not a second controller. A driver asking a DMA
controller to move bytes needs both memory and a channel.

## DMA memory

[buffer.rs](buffer.rs) maps one physical RAM interval to a device bus interval.
Bootstrap supplies a validated `DmaDevice` with that translation and cache
policy. The CPU uses a direct-map alias; only `DmaAddress` goes to the device.
Translation checks the entire byte range. Peripheral registers use their own
bus addresses, never this RAM translation.

`DmaBuffer::allocate` takes exclusive, contiguous frames and zeroes them.
Padding belongs to that allocation, so cache maintenance cannot discard a
neighbor's writes. The allocation is not a mapping of borrowed kernel or
userspace data. Use `bytes()` only during CPU ownership:

1. Use `publish` for all bytes or `publish_range(offset, len, direction)`
   for a nonempty subrange. The address returned includes the offset.
   Use `ToDevice` for a reader, `FromDevice` for a writer, or
   `Bidirectional` for a request/response buffer. Coherent memory needs
   ordering; on Pi the cache hook covers all intersecting lines, cleaning
   boundary bytes before device writes. The loan excludes CPU access to
   the whole allocation, including bytes sharing a partial line.
2. Keep the owner alive. While published, `bytes()` returns `Busy`.
3. Only after confirmed quiescence may the driver call unsafe `reclaim()`.
   Dropping an outstanding loan retains its frames, even after timeout.

The [VideoCore mailbox](../../../arch/aarch64/src/platform/bootstrap/firmware.rs)
uses bidirectional loans. The [VirtIO HAL](../../../arch/aarch64/src/platform/block/virtio_block/dma.rs)
uses the separate unsafe coherent-pointer interface: the split queue owns
concurrent ring access and barriers. Only ranges within registered allocations
can be shared. An uncertain request retains the queue and request storage.
Neither consumer needs an `Engine`.

## DMA engine

[engine.rs](engine.rs) registers permitted physical channels before publishing
the immutable boot catalog. An IRQ line can serve multiple channels. A
peripheral request signal (DREQ) selects pacing, not a channel or an IRQ.
Discovery of an `Endpoint` does not grant access. Before publication the
driver may authorize DMA on the port. It then guards **every** PIO access
to that FIFO with `engine.pio(endpoint)?`, including IRQ access. The guard
does not disable IRQs or spin. A lease reserves a channel and prevents a
second binding, but an idle binding does not exclude PIO. A submission
competes with the guard for exclusive access until collection or confirmed
cancellation. Keep unrelated control/status register access in the driver.

For a 64 KiB memory copy on the Pi, a client in task context can use:

```rust
use alloc::vec;
use kernel::dma::{DmaBuffer, DmaError, Engine, Route, Segment, Transfer};

let engine = Engine::get().ok_or(DmaError::Unsupported)?;
let lease = engine.request(Route::MemoryToMemory, |_, c| c.max_bytes >= 65532)?;
let memory = lease.channel().capabilities().memory;
let payload = || Segment::new(DmaBuffer::allocate(&memory, 65536, 4)?, 0, 65536);
let mut copy = lease.prepare(Transfer {
    source: vec![payload()?],
    destination: vec![payload()?],
}, 2)?;
copy.source(0)?.fill(0x5a);
copy.submit()?;
copy.wait(500)?; // milliseconds
assert!(copy.destination(0)?.iter().all(|&b| b == 0x5a));
```

[chain.rs](chain.rs) moves one allocation per segment into the transfer.
The two memory streams need equal total lengths, not matching boundaries.
Each descriptor ends at the next source boundary, destination boundary or
channel limit, whichever comes first. A peripheral side has an empty vector;
the route supplies its address, width, burst and increment policy. A fixed
FIFO stays fixed across splits. Preparation rejects invalid shapes and
insufficient caller-selected capacity before any submission. `descriptors()`
reports used and allocated counts. There is no common 64 KiB limit.

## Variable requests

`request` reserves one route. `request_duplex` requires support for both
directions on one authorized port. Allocate for the largest transfer once;
the populated memory side selects the initial direction. For example, with
an authorized `fifo` and a compatible channel:

```rust
let lease = engine.request_duplex(fifo, |_, _| true)?;
let memory = lease.channel().capabilities().memory;
let buffer = DmaBuffer::allocate(&memory, 65536, 4)?;
let mut op = lease.prepare(Transfer {
    source: vec![Segment::new(buffer, 0, 65536)?],
    destination: vec![],
}, 2)?;

op.configure(Route::MemoryToDevice(fifo), 512)?;
op.source(0)?[..512].copy_from_slice(payload);
op.submit()?;
op.wait(500)?;

op.configure(Route::DeviceToMemory(fifo), 4096)?;
op.submit()?;
op.wait(500)?;
let received = &op.destination(0)?[..4096];
```

This shows only the DMA side. The driver sequences peripheral commands,
checks device status and handles errors. Invalid lengths or routes leave the
old configuration intact. A failed encoding can overwrite links and leaves
`State::Unconfigured`; configure successfully before resubmitting. A prefix can span
multiple segments. Each accessor exposes the full segment after collection,
but only the requested prefix is valid output. Repeated `submit()` calls
reuse the last encoded chain.

## Completion and reuse

- Preparation allocates the chain once. Reconfiguration, submission,
  notification and recovery allocate nothing. Only active payload ranges
  and used descriptor slots need cache work, outside the IRQ lock.
- IRQ and polling sample live status under the same channel lock. Only a
  final success or a fault latches a result. The handler signals the common
  `Completion` after unlocking. An already acknowledged delivery cannot
  complete a new chain. Rearming returns `Busy` while an old signal retires.
- `poll()` and `wait(ms)` collect in task context. Zero timeout only polls.
  A timeout leaves the transfer active: wait again or call `cancel()`.
  The last descriptor and pending bus accesses must finish before CPU reuse.
- Cancellation and fault recovery use bounded steps with the lock released
  between samples. A drained transfer becomes `Completed`, `Cancelled` or
  `Failed`; only completion promises valid output. Refill and resubmit the
  same preparation. Dropping an active handle attempts cancellation.
- An uncertain stop poisons the channel and retains all hardware-visible
  backing and the port claim permanently. No worker, per-descriptor wakeup,
  cyclic mode or userspace mapping is involved.

For a combined wait, use `op.submit_notifying(&EVENTS)` with a resident
`WaitQueue`. The peripheral IRQ first publishes its own sticky status,
then calls `EVENTS.wake_all()` outside the device lock. In task context use
`EVENTS.wait_until_counter(deadline, || fault() || op.terminal_pending())`.
The condition is checked even if the notification preceded registration.
Collect with `poll()` or cancel on peripheral failure. Wait separately for
any remaining device conditions under the same deadline. A notification
is not proof of success; retire old peripheral IRQs before resetting status.

See [ADR-0094](../../../memory/decisions/ADR-0094-dma-ownership.md),
[ADR-0097](../../../memory/decisions/ADR-0097-reusable-dma.md) and
[board verification](../../../docs/testing.md#raspberry-pi-dma-verification).
