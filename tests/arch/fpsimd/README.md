# FP/AdvSIMD on Raspberry Pi 3B+

These are manual test images, **not** release artifacts. Run from the
repository root on Linux with the normal Pi toolchain, GNU cpio and patch.
Use a fresh work directory outside any existing TFTP root. Do not patch the
live tree. The baseline uses the last pre-FP revision. The candidate and
fixtures use the issue 33 revision, not the current CRT and build inputs.

```bash
set -euo pipefail
mkdir -p target
w=$(mktemp -d "$PWD/target/pi-fpsimd.XXXXXX")
mkdir "$w/before" "$w/issue33"
git archive d5dd873ae7c97fe5a99ae272724e5019d51f208b | tar -xf - -C "$w/before"
git archive f8bb60b0df903529d2583e1321ab082ca0b7f860 | tar -xf - -C "$w/issue33"
cd "$w/issue33"
cp -a "$w/before" "$w/after"
cp --parents arch/aarch64/src/{context.rs,exception.rs,exceptions.s,fpsimd.rs,lib.rs} \
  kernel/src/{arch/context.rs,test_support/kernel_runtime.rs} \
  tools/xtask/src/{hardware.rs,workflow.rs} "$w/after/"
cp -a "$w/before" "$w/gc"
sed -i 's/\.arg("--whole-archive")/.args(["--gc-sections", "--whole-archive"])/' \
  "$w/gc/tools/xtask/src/hardware.rs"
for v in before gc after; do
  cp -a "$w/$v" "$w/$v-probe"
  patch --batch -p1 -d "$w/$v-probe" < tests/arch/fpsimd/probes.patch
  cp tests/arch/fpsimd/counters.rs "$w/$v-probe/kernel/src/"
  (cd "$w/$v" && cargo xtask build-raspberrypi-3b-plus)
  (cd "$w/$v-probe" && cargo xtask build-raspberrypi-3b-plus)
done
bash tests/arch/fpsimd/pack.sh "$w"
```

`before` is unchanged. `gc` relinks that kernel with section garbage
collection, matching `after`. This control separates the linker change
from the architecture changes. [pack.sh](pack.sh) takes the baseline
userspace, adds two fixtures via the xtask test archive writer and uses
one identical DTB and initramfs across the six images. Only `fpcheck`
requires FP instructions. The benchmark, support library and other
programs are scalar even on the candidate. Keep the emitted hashes.

Serve only `$w/tftp` and use the [manual TFTP procedure](../../../arch/aarch64/platform/raspberrypi-3b-plus/README.md#development-boot-over-tftp)
with the selected filename. Verify each FIT in RAM before booting. Keep
firmware, clock policy, workload, cooling and placement unchanged. Capture
UART output and alternate kernels. Never install a probe FIT as the default.

## Ordinary kernels

```text
taskset 3 latency svc
taskset 3 rtbench -p 15000 -n 10000 -o 300
taskset 3 rtbench -p 15000 -n 10000 -o 300 -v
```

[latency.c](latency.c) times 10,000 raw `SYS_CLOCK_GETTIME` round trips
between ordered EL0 counter reads, including usercopy. It also reports
the cost of an empty counter pair. No calibration is subtracted. The
separate verbose rtbench run prints all STEP samples after measurement.
Keep startup and overruns. Release latency is not the time spent in the IRQ.

Only on `after`, run `fpcheck` directly from the CPU0 shell. Require the
`pi-fpsimd` producer's `PASS|fpsimd-lifecycle` and `DONE|pi-fpsimd|PASS`.
This reuses the [SMP probe](../../qemu/user/fpsimd.h) including the
assembly entry snapshot, syscall, preemption, fork and exec checks.

## Instrumented kernels only

```text
taskset 3 latency irq
taskset 3 latency idle
taskset 3 latency rr
```

The [overlay](probes.patch) adds probes only in disposable exports.
It samples the firmware-measured ARM clock during bootstrap; that is
neither a continuous frequency trace nor the timer counter frequency.

- `irq`: on CPU3 each raw clock-resolution SVC requests a scheduler
  self-IPI. There is no runnable peer. The EL0 loop leaves at least 2 us
  between submissions because a mailbox bit is not a counted queue.
  Time starts after saving x0/x1 at
  lower-EL IRQ entry and ends after dispatch before frame restoration.
  Excludes the triggering SVC, interrupt delivery delay and ERET. Require
  10,000 `ipi` samples, no handoffs and no missing IPI report.
- `idle`: 10,000 relative 50 us sleeps. Require 10,000 `block` (user to
  idle) and 10,000 `resume` (idle to user) samples.
- `rr`: two CPU3 users run for three seconds with no voluntary yield.
  Count the actual preemptive user-to-user handoffs, not loop iterations.
  Handoffs bracket save, restore and address-space activation, excluding
  scheduler selection and exception return.

Require each latency case's `pi-latency` PASS and DONE records. Check the
whole transcript: the RR child can emit counters before its parent exits.
[Counters](counters.rs) accumulate on CPU3 only, with no logging in the
measurement hooks. TICKS reports count, sum, nearest-rank p50/p95/p99 and
maximum. Histogram bin 1023 includes larger values; a percentile in this
bin is a lower bound. Sums and maxima are not clipped. Multiply ticks by
`1e9 / COUNTER_hz`; divide the sum by count for the mean. Compute changes
as `100 * (after - before) / before` for nonzero references.

## Recorded images

SHA-256 identities for the [2026-12-21 Pi comparison](../../../docs/testing.md#physical-comparison-for-issue-33).
Building twice from independent exports reproduced all six FITs.

```text
54bb0d0cad4eddb936d4cdd07f25f3ba59b957d5acadae0949f162e5b9095f9a  initramfs.cpio
b3a4b302abd65a1c2f1278847851f325b1abbc07711c7d3807cba98d17986a49  before.itb
23d08b9b4e27d9b9410d89cc9def85e5dd7c344075de64ba24f3079406a15602  gc.itb
3e726bf79a120ebbaf54c303d46fbffcdd33764939c1e3dc841efc569eac3971  after.itb
77fb148363fb4bce18bbf701a9ae7477d5366f9f4544796e44e68cb9cb6acb94  before-probe.itb
468f04c31dcf1a94e9d17cba074ee91abdea8db614b0ee4bc2c4335284a5653b  gc-probe.itb
148942ccd5bd961e19d4f68a7679b47f1629c8f7c87a843d6b44e62003a2eea1  after-probe.itb
```
