# TLSF 3.2

Vendored from [Matt Conte's TLSF](https://github.com/mattconte/tlsf/tree/046e3031054492dde4d9ff4b2e2e4a2bc61afdc4)
at commit `046e3031054492dde4d9ff4b2e2e4a2bc61afdc4`. No network fetch is
part of the build. The original BSD-3-Clause notice remains in
[tlsf.h](tlsf.h); the default initramfs ships a [copy](../../../initramfs/usr/share/licenses/TLSF-LICENSE)
at `/usr/share/licenses/TLSF-LICENSE`. Include the notice when redistributing other images.

SHA-256 before local edits:

```text
0f614bc9e2f0a6dea6c40bd7a9fa5c5fb5e0212d1d3027e747c36ae1e4171c61  tlsf.c
de0d23e8c87a0a8e65fb5c4b7230978040192d41e5eed406a9a3ba34af883da5  tlsf.h
```

Local changes:

- Normalize line endings and strip trailing whitespace.
- Remove hosted assert, stdio and stdlib dependencies. Internal invariant
  violations trap; ordinary failures use return values. Omit diagnostic
  printing, including the default pool walker. A NULL walker does nothing.
- Reject pool lengths shorter than the overhead and free blocks at or
  above the exclusive size limit before indexing the free lists.
- Expose `tlsf_pool_size_for` using the same rounding mask as the allocation
  search. A new pool needs space for the selected size class and sentinel,
  even when the requested payload itself fits in fewer bytes.

The [genrt adapter](../../common/malloc.c) owns all break operations, growth
and ABI alignment. The vendor block format and alignment are unchanged.
