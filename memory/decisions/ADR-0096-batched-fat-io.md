# ADR-0096: Batched FAT file I/O

## Status

Accepted

Partially supersedes [ADR-0067](ADR-0067-resident-fat-and-canonical-file-handles.md)
only for file payload completion granularity.

## Context

Submitting one sector at a time let the adapter confirm progress at every
sector boundary. It also prevented `resident-fat` from combining contiguous
sectors. The library can split a single call across physical runs but does
not return a byte count on error. A device may modify media before failing.

## Decision

- Clip reads to EOF. For growth, check the free cluster count and existing
  capacity before submission. Only inspect the allocated chain length when
  file size plus cluster slack and free space may be insufficient. Accept a
  writable prefix, including overwrites; return `ENOSPC` if no byte fits.
- Submit a partial leading sector if needed, aligned slices of at most
  `MAX_TRANSFER_SECTORS` (128 sectors / 64 KiB), then any partial tail.
  Pass the original OFD staging slices to the library. It splits fragmented
  runs and handles partial-sector read/modify/write.
- Count only bytes returned by successful library calls. Stop on a short
  read or error. Return the error if no bytes succeeded; otherwise return
  that prefix and its end position. A failed call confirms **zero** bytes,
  even if some runs completed or only publishing the new length failed.
  Never replay it. Retain the device or inconsistent-metadata failure for
  subsequent operations, including `fsync`. A full disk alone is not poison.

## Invariants

Keep the same OFD, volume and physical disk ownership throughout one logical
operation. Append selects EOF once under that ownership. No spinlock spans
device I/O. No extra payload buffer or per-sector allocation in the adapter;
the 4 KiB reusable baseline and library metadata exception remain unchanged.
There is no new syscall limit or implicit durability guarantee.

## Consequences

One contiguous aligned 64 KiB slice can reach the block API in one request.
A failed slice can now leave up to 64 KiB of unconfirmed payload changes.
A short return is not a rollback boundary. Controller command counts still
depend on the driver. This does not bound total operation latency.

## Alternatives considered

Single-sector calls retain finer error reporting at the expense of bulk
transfers. Retrying smaller writes after an error risks duplicate effects.
Exact progress inside a failed call requires a different library contract.

## Validation

Host tests trace payload requests and inject partial media and metadata
failures. The four-CPU storage contract verifies shared positions, concurrent
append, persisted bytes on two boots, independent host extraction and fsck.
See [measurements](../../docs/storage.md#sequential-io-measurements).

## Related decisions

- [ADR-0066](ADR-0066-usercopy-length-and-owned-io-growth.md)
- [ADR-0068](ADR-0068-driver-owned-storage-timeouts.md)
- [ADR-0095](ADR-0095-blocking-vfs.md)
