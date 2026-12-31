# sbase on genrt

The [program registry](../user/c/programs.toml) selects 69 sbase 0.1
commands and ten [native applications](../user/README.md#product-programs).
QEMU and Raspberry Pi use identical standalone static executables. No
utility needs a kernel dispatch hook, writable root or host libc.

## Using the commands

On a system with writable DATA, use a fresh directory:

```sh
mkdir /mnt/disk/DATA/demo
cd /mnt/disk/DATA/demo
echo hello > sample
cp sample copy
mv copy saved
cmp sample saved
find . -type f -print
wc -c saved
mktemp -p . scratch.XXXXXX
```

`mktemp` prints the created name. Remove that file by name when done.
Set `TMPDIR` or name a writable location explicitly; the default image
does not provide `/tmp`. `init` supplies `PATH=/bin`, `HOME=/`, `USER=root`
and `LOGNAME=root`. `env`, `which` and child processes see the inherited
environment. The shell still has its own command lookup and grammar;
there is no requirement for pipes or shell quoting.

### Changes from the native tools

- `cat` accepts stdin and `-` operands; `echo -n` suppresses the newline.
- `ls` sorts names and normally hides dot files. `ls -l` resolves accounts,
  `ls -n` prints numbers. Timestamp format varies with file age. An invalid
  operand may end the listing early. `pwd` accepts `-L` and `-P`.
- `mkdir -p` and `rmdir -p` handle parents. `rm -r` traverses directories;
  ordinary `rm` is still nonrecursive. Use nonzero status for failure,
  not the old diagnostic wording or usage status.
- `uname -n` reads the current nodename and `uname -a` prints all fields.
  `sleep .001` and `sleep 1.125` retain decimal precision through a
  separate patch. Invalid durations exit 2; runtime failure exits 1.

`cp -p`, `cp -a` and the cross-mount fallback in `mv` require preservation.
FAT32 cannot store arbitrary ownership, modes, Unix links or pre-1980
times. Such copies can leave a partial destination and return an error;
the move does not then remove the source. Same-mount moves use rename.
See [storage](storage.md) and [the patches](../user/c/third_party/README.md#sbase-01).

## Compatibility report

```sh
cargo xtask sbase-check
```

With the normal [development dependencies](../tools/xtask/README.md)
installed and Cargo dependencies cached, the build needs no network.
xtask reads `BIN` and the library object lists from the verified Makefile,
builds the libraries with Clang and llvm-ar, and generates `getconf.h`
using target headers. It does not import host limits or run upstream
install rules. Separate profile caches cover sources, patches, recipe,
tools, headers, CRT, runtime, libraries and linker script. Cached outputs
are checked against their digests.

`target/sbase-check.json` has one row per upstream name, including
selection, deferral reason, compilation, link, diagnostic, patch names,
ELF SHA-256, test case and runtime status. A selected command starts
pending. A failed invocation identifies its case. A pass requires the
two-boot storage run and the same executable hash, not merely a link.
An interrupted run does not grant coverage. Deferred commands never
enter the image, even if they link.

| Port check | Count | Runtime |
| --- | ---: | --- |
| Selected and linked | 69 | Passed in release QEMU |
| Deferred, linked | 9 | Unsupported |
| Deferred, failed to link | 11 | Unsupported |
| Deferred, failed to compile | 8 | Unsupported |

These are observations for this version, not a second selection list.
To promote an ordinary utility, add its `[[program]]` and `[program.test]`
to the registry. Specify upstream basename, `provider = "sbase"`, source
`<name>.c`, `install = "bin/<name>"`, `contract = "storage"`, arguments
after argv[0], optional stdin/stdout and expected exit. The generated
`sbase-<name>` case runs with real file descriptors on a disposable disk.
Use [grouped scenarios](../tests/qemu/README.md) for behavior requiring
multiple processes, mounts, terminal state or controlled time. No
per-command shell transcript is needed.

## Footprint

Release sample on AArch64: 2,572,688 bytes of sbase ELFs, 2,971,096
bytes of executables overall, 3,239,984 bytes in the uncompressed
production initramfs and 4,212,080 bytes in the Pi FIT. The 4 MiB limit
applies to the initramfs, not the whole FIT. Kernel, compiler and source
revision can affect sizes.

The upstream release archive omits the box generator. For comparison,
an experimental link renamed each of the 69 entry points and dispatched
by the basename of `argv[0]`. It used the same target libraries and flags.
This shared code within one 285,304-byte image, but current newc policy
does not provide regular-file hard-link aliases. Repeating the box for
every name would exceed 18 MiB. More importantly, exec captures the whole
image even to run `true`. See [ADR-0121](../memory/decisions/ADR-0121-sbase.md).

| Command | ELF B | Stack touched B | Additional frames at staging | Kernel heap delta B | Median exec ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| true | 17,176 | 96 | 27 | 22,360 | 0.638 |
| cp -R | 37,960 | 15,152 | 33 | 43,336 | 0.702 |
| mv across mounts | 46,152 | 19,344 | 35 | 51,464 | 0.692 |
| find | 51,328 | 7,648 | 36 | 56,864 | 0.891 |
| experimental box true | 285,304 | 160 | 111 | 290,488 | 1.910 |

Development measurements used an isolated release VFS fixture in QEMU
11.1.4 with four Cortex-A72 CPUs, not instrumentation in the production
image. One six-byte leaf sat under 24 directories. Two stack-fill patterns
agreed on the high-water marks within the 64 KiB working stack. All five
processes committed 65,536 bytes of user heap at peak, including TLSF
overhead; this is not live payload. Frame and kernel heap changes compare
exec entry with staging before old-image reclamation, not steady-state RSS.
Separate timing runs used 20 samples after two warmups per boot over three
boots, with the same predecessor and guest counter. All box measurements used
an earlier copy-helper revision. These figures are not hardware RT bounds.

The original `cp` frame measured 8,480 bytes at `-O2`. Sharing the path
buffers on the heap bounds stack use without changing every process.
The copy walk allows 24 open directories, leaving room for other FDs.
At 25 the copy and move tests require failure and source preservation.
`find` retains a directory FD per level and reports exhaustion; expression
evaluation does not recurse.

## Board verification

Boot the [production FIT](../arch/aarch64/platform/raspberrypi-3b-plus/README.md)
in RAM. Compare repeated `taskset 3 rtbench -p 7000 -n 10000 -o 300` runs
before and after with identical board settings. Record release latency,
TET and overruns. Check the mounts and choose an unused directory; stop
if creation or `cd` fails. Only run the following in that fresh directory:

```sh
taskset 3 rtbench -p 7000 -n 10000 -o 300 -v > bench.txt
wc bench.txt
grep SUMMARY bench.txt
head -n 10 bench.txt
sha256sum bench.txt
du /mnt/disk/DATA
cp bench.txt copied
cmp bench.txt copied
mv copied moved
find . -type f -print
cal
date -u
xargs -E END -n 2 echo
```

For `xargs` send `one two END` followed by a **space**. A terminal that
sends only CR on Enter does not delimit the marker. Check for `one two`
and return to the prompt. Remove only `bench.txt` and `moved` and remove
the empty test directory from its parent. Do not set the board clock.
Check storage integrity separately; building a FIT does not verify a
physical board.

The same workflow was exercised with the production initramfs in
four-CPU QEMU on a disposable two-partition image. The log had 10,001
lines, both SHA-256 digests agreed after the move, and both volumes
passed host `fsck.fat -n` after cleanup and guest power-off. This checks
the commands and file path, not physical microSD or timing.

### Raspberry Pi 3B+ measurements

On 2026-12-31 the same board booted two production FITs via U-Boot
TFTP into RAM, without changing the boot partition or clock settings.
The baseline was `680041a`; the candidate was the #55 working tree on
that commit (local distribution label `v0.0.0-sbase.2`). The initramfs
grew from 956,000 to 3,239,984 bytes, within the 4 MiB limit.

After one warmup per image, each ran the CPU3 command above ten times
without profiling, verbose output or redirection. Each run completed
10,000 steps with `result=3000000`. Averages are the means of the ten
reported averages; maxima are the largest observations across runs.

| Image | Release avg / max (ns) | TET avg / max (ns) | Overruns / 100,000 | Longest overrun (ns) |
|---|---:|---:|---:|---:|
| `680041a` | 1,448.5 / 8,469 | 577.0 / 625 | 9 | 2,042 |
| #55 | 1,450.7 / 7,271 | 577.7 / 625 | 9 | 844 |

Neither image sustained a 7 us period without overruns. The summaries
do not identify the affected steps or establish a worst-case bound.

In a separate verbose run on the candidate, `bench.txt` on writable
microSD DATA contained 10,001 lines (579,091 bytes) and one 1,312 ns
overrun at `STEP 1`. The copy passed `cmp`. After the rename, `sync` and
a reboot into the same FIT, both files still matched the original
SHA-256. The remaining board commands above also passed. After removing
the test files and directory, three successive DATA scans reported
28,080 free frames and 8,374,312 bytes of kernel heap in use. The board
check verified persistence, not an offline filesystem check.
