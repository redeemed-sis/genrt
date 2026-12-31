# genrt resident-fat integration

Vendored from [resident-fat 0.3.1](https://crates.io/crates/resident-fat/0.3.1)
(MIT OR Apache-2.0; see [MIT](LICENSE-MIT) and [Apache](LICENSE-APACHE)).
Upstream crate archive SHA-256:
`679d076043b55081e90cf41a3599da145ab5b75fc8162ae13711b1fb75ecc477`.
The original manifest, licenses and upstream guide accompany the sources.

The local extension in [file.rs](src/file.rs), [fs.rs](src/fs.rs),
[fat.rs](src/fat.rs) and [error.rs](src/error.rs)
supports [ADR-0102](../../memory/decisions/ADR-0102-file-lifecycle.md).
It exposes slot-based open, detached non-copyable file handles, explicit
reclamation and rename with retained destination data and empty directory
replacement. Detached handles must remain on the originating volume.
Never publish size or cluster changes to their former directory entries.
Sync keeps the volume dirty until all detached files have been reclaimed.
Zero extension uses static chunks over one walk of the reserved chain.
Dirty FAT writes use bounded batches; per-fragment run lists grow fallibly.

[ADR-0119](../../memory/decisions/ADR-0119-file-metadata-updates.md) adds
selective short-entry edits, mtime updates on in-place writes, and
[stored times](src/dir.rs) distinguishing absent dates from 1980-01-01.
The installed clock must be Send so the volume can move between task
owners without an unsafe Send implementation.

On update, recheck the clock bound, all slot access paths,
directory cache invalidation and dirty-state ordering. Run the kernel FAT
tests and both boots of the storage contract. The upstream README describes
the unmodified release, not genrt's lifecycle API.
