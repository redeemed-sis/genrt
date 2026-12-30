# Userspace dependencies

- [TLSF](tlsf/README.md) is the only object allocator.
- [Picolibc 1.8.12](https://github.com/picolibc/picolibc/releases/tag/1.8.12)
  is vendored as the unmodified [tag tarball](https://codeload.github.com/picolibc/picolibc/tar.gz/refs/tags/1.8.12)
  in `picolibc-1.8.12.tar.gz`. SHA-256:
  `910a28f42f67b5b136c6b8793d89876b21aa80ae8406df77644422da6e772e8a`.
  [COPYING.picolibc](../../initramfs/etc/PICOLIBC-LICENSE) is shipped in both
  production images. Clang builds the archive; AArch64 libgcc supplies
  compiler helpers only. No target Linux headers, CRT or libc are linked.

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
