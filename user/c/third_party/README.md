# Userspace dependencies

- [TLSF](tlsf/README.md) is the only object allocator.
- [Picolibc 1.8.12](https://github.com/picolibc/picolibc/releases/tag/1.8.12)
  is vendored as the unmodified [tag tarball](https://codeload.github.com/picolibc/picolibc/tar.gz/refs/tags/1.8.12)
  in `picolibc-1.8.12.tar.gz`. SHA-256:
  `910a28f42f67b5b136c6b8793d89876b21aa80ae8406df77644422da6e772e8a`.
  [COPYING.picolibc](../../initramfs/usr/share/licenses/PICOLIBC-LICENSE) is shipped in both
  production images. Clang builds the archive; AArch64 libgcc supplies
  compiler helpers only. No target Linux headers, CRT or libc are linked.

## Picolibc changes

[The version-specific patch](picolibc.patch) disables semihosting and enables
the stream registry for both library and consumers. It flushes output after
finalizers, preserves the registry on repeated flushes, propagates I/O
errors, updates getline ownership after realloc, handles exclusive creation,
validates fdopen, honors inherited positions and append, and distinguishes
genrt's terminal fault status from a stopped child. It also declares
renameat in stdio.h for the genrt port.

The four reentrant passwd/group lookups clear the output pointer on
failure, report database errors and treat clean EOF as a missing record
without changing errno. This fixes the upstream ambiguity between a
missing name and a missing file. The record readers reject short buffers
before accepting a truncated shell path or aligning the group member array
past the buffer. File paths and getlogin are unchanged. Re-evaluate these
changes against upstream before updating the archive, digest and notice
together.

[Build recipe](../../../tools/xtask/src/picolibc.rs) and
[runtime contract](../common/README.md).

## sbase 0.1

The [source archive](https://dl.suckless.org/sbase/sbase-0.1.tar.gz) is
vendored unchanged. Its [published SHA-256](https://dl.suckless.org/sbase/sha256sums.txt)
is `86f6bb67bcc7df3ba7a3f11da72eaeb2cf58c23e9a35a7dbcd316395d934c634`.
The [MIT notice and credits](../../initramfs/usr/share/licenses/SBASE-LICENSE) must match
the archive byte for byte. [Additional notices](../../initramfs/usr/share/licenses/SBASE-NOTICES)
retain per-file terms from libutf, libutil and headers.
[xtask](../../../tools/xtask/src/sbase.rs) extracts
it offline, applies the following patches with no fuzz in a fresh tree,
and generates `getconf.h` from the target preprocessor output. It does not
run a host build of the utility suite.

- [sleep](sbase-sleep.patch): parse decimal seconds as integer seconds
  and scaled nanoseconds, reject out-of-range values and call `nanosleep`.
- [exec](sbase-exec.patch): propagate `putenv` errors in `env` and handle
  empty/missing PATH components in `which`. Share genrt's argument table
  and environment accounting between `find` and `xargs`. Check size before
  submission, split batches, handle substitution, reap children and report
  execution errors. Walk the find expression without recursive evaluation
  and report directory iteration errors.
- [copy](sbase-copy.patch): handle partial writes in the shared stream
  helper, check source/destination identity, move recursive path scratch
  to the heap and bound open directories. Propagate traversal, link,
  metadata and close failures. Remove the source of a cross-volume `mv`
  only after a successful preserving copy.

To update, compare a new upstream archive against the published digest.
Change the version, digest, inventory expectations and extraction paths
together. Refresh the installed notice, review each patch against upstream
and drop fixes no longer needed. Reconcile the changed BIN list with
the registry and documented deferrals. Run [sbase-check](../../../docs/sbase.md),
CI and the release rehearsal; inspect the matrix and image sizes.
