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

1. Publish with `ToDevice` for a reader, `FromDevice` for a writer, or
   `Bidirectional` for a request/response buffer. Coherent memory needs
   ordering; non-coherent memory also needs the platform cache hook.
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
Discovery of an `Endpoint` does not grant access. Before publication its driver
must exclusively delegate the port through `authorize`; this excludes PIO.
A lease claims both the channel and any delegated port until release.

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

## Completion and reuse

- Preparation allocates and encodes the chain once. Submission synchronizes
  all payloads and descriptors and arms one channel without allocating.
  Cache work scales with the allocated bytes; it runs outside the IRQ lock.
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

See [ADR-0094](../../../memory/decisions/ADR-0094-dma-ownership.md) and
[board verification](../../../docs/testing.md#raspberry-pi-dma-verification).
