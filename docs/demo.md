# Raspberry Pi 3B+ console demo

[Watch the GIF](assets/genrt-pi.gif) or replay the [original terminal
recording](assets/genrt-pi.cast) locally from the repository root:

```sh
asciinema play docs/assets/genrt-pi.cast
```

Use a terminal at least 80 columns wide and 24 lines high. Space pauses
and resumes playback. Use the player's seek controls to inspect the boot
records or benchmark summary. No upload or board connection is required.

## What was recorded

On 2026-12-31 a Raspberry Pi 3B+ booted the production configuration
from a working tree based on `680041a`, with the sbase integration and
boot presentation changes. The version in the recording identifies the
base revision, not a new release. The board's existing `boot.scr` loaded
`/genrt.itb` from the first microSD partition. U-Boot verified the kernel,
DTB and initramfs before starting genrt. The earlier `Boot failed` message
refers to U-Boot's EFI attempt. The next boot method, the microSD script,
succeeds without intervention.

The [recorder](../scripts/demo/record.py) starts in a private Bash terminal
with a neutral prompt and runs `picocom -b 115200 /dev/ttyUSB0` (8N1).
The Pi boots automatically without input at the U-Boot prompt. The first
command on the board is `uname -a` in the genrt shell. Kernel timestamps
start at the kernel boot marker.

The original cast preserves the terminal output and timing. The README GIF
adds a static Alacritty frame and status bar, slows typing to at most one
character every 80 ms and pauses briefly before Enter. It holds the final
result for four seconds. Rendering does not start a graphical session.

- `uname -a`, `whoami` and `ls /bin` show the system and installed programs.
- `cat /proc/meminfo`, `mount` and `ls /dev` show live kernel data and both
  microSD partitions.
- The shell redirects output on the writable DATA partition, runs `cp`,
  reads the copy back and removes both files and the temporary directory.
- `taskset` starts `rtbench` on CPU3. The **single recorded run** had one
  740 ns overrun. It is not part of the earlier series below.

## Timing on the board

Each boot below used one warmup followed by ten invocations of:

```sh
taskset 3 rtbench -p 7000 -n 10000 -o 300
```

No wake profiling, verbose output or redirection. All runs returned
`result=3000000`. Each row covers 100,000 measured steps. Averages are
means of the ten printed averages, maxima are the largest reported values.
Release latency is measured from the scheduled release to the observed
start of the step. TET measures the workload itself.

| Boot order | Release avg / max (ns) | TET avg / max (ns) | Overruns | Longest overrun (ns) |
| --- | ---: | ---: | ---: | ---: |
| Demo FIT, first boot | 1,726.2 / 8,364 | 655.7 / 730 | 10 | 1,989 |
| Previous sbase FIT, reboot | 1,448.9 / 9,094 | 578.7 / 625 | 8 | 2,719 |
| Demo FIT, reboot | 1,544.9 / 7,584 | 588.8 / 677 | 10 | 1,209 |

FIT SHA-256:

- Demo: `0689912fea0b7699b8274d58e3669e44fdc2880f8466236a26a98b2b519be1f5`
- Previous: `57c696da514fb7a299383f7d1bfe668e75cc196035ca41f48a89894547bfc602`

Both demo series had higher mean release latency than the previous image.
The two boots of the same demo FIT also differed in both latency and TET.
The comparison does not isolate a cause, certify a worst-case bound or
show overrun-free operation at 7 microseconds. See the [earlier sbase
comparison](sbase.md#raspberry-pi-3b-measurements) and
[benchmark definitions](../user/README.md#periodic-timing-benchmark).

## Record another session

1. Prepare the [board](../arch/aarch64/platform/raspberrypi-3b-plus/README.md)
   with a production FIT and [microSD autoboot](../arch/aarch64/platform/raspberrypi-3b-plus/README.md#boot-from-microsd).
   Keep the stock hostname `genrt` and [mount table](../user/initramfs/etc/fstab).
   The first FAT32 partition must contain the directory `DATA`, and partition
   2 must be a writable FAT32 volume. Use a test card.
2. Use a Linux host with Python 3.11+, Bash and `picocom`. Connect the
   serial adapter and close other UART clients. Run the command below
   **before** starting the board. The stock recorder uses autoboot. It
   waits up to 90 seconds for U-Boot to start the kernel; it neither resets
   the board nor changes U-Boot settings.

   ```sh
   python3 scripts/demo/record.py /dev/ttyUSB0 /tmp/pi.cast
   ```

3. Wait for `Connected. Start the Pi now.` and power on the board.
   The recorder verifies the DATA mount and creates a fresh
   `demo-XXXXXX` directory there. It removes its own files and directory on
   success. If interrupted, inspect the printed directory name and remove
   only the session's files. The output cast must not already exist. Check
   boot logs for private network addresses or device IDs before sharing.

## Render the README GIF

The [renderer](../scripts/demo/render.sh) uses `jq`, `agg` (1.6.0),
FFmpeg with SVG decoding (librsvg), and the Nimbus Mono PS and Nimbus Sans
fonts. These are optional host tools, not genrt build dependencies.

```sh
sh scripts/demo/render.sh docs/assets/genrt-pi.cast /tmp/pi.gif
```

For a fresh capture, pass `/tmp/pi.cast` instead. Adjust the serial port in
the [status bar](../scripts/demo/window.svg) if your setup differs.
