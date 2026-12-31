# Transfer a file over the running console

Use `recv [-d DEVICE] NEW_PATH` to upload one file and `send [-d DEVICE] PATH`
to download one file. Both default to `/dev/uart0`. Select another registered
raw UART with e.g. `send -d /dev/uart1 /etc/hostname` if present. The tools
check the opened character device family before sending any protocol bytes.
A regular file or `/dev/console` selected with `-d` fails with `UART unavailable`
before the first protocol byte. The current boards expose only `/dev/uart0`.

These are runtime commands, not U-Boot's `loady`. No new FIT or reboot
is needed. The Pi boot partition and initramfs can be sources; the stock
writable destination is the second FAT32 partition, `/mnt/disk/DATA`.

Start picocom from an empty host download directory with exactly one process
owning the adapter. Use 115200 baud, 8 data bits, no parity, one stop bit and
no flow control. Arch packages the helpers with the `lrzsz-` prefix;
on Debian/Ubuntu substitute `sb` and `rb`:

```sh
picocom -b 115200 --flow n \
  --send-cmd 'lrzsz-sb --ymodem --binary -k' \
  --receive-cmd 'lrzsz-rb --ymodem --binary' /dev/ttyUSB0
```

1. On the host, run `sha256sum /path/to/upload.bin`. At the genrt prompt run
   `recv /mnt/disk/DATA/upload.bin`. Press **Ctrl-A, Ctrl-S**, enter the
   absolute host filename, and wait for picocom to return to the console.
2. Run `send /mnt/disk/DATA/upload.bin` on genrt. Press **Ctrl-A, Ctrl-R**.
   At picocom's `*** file:` prompt, **leave it empty and press Enter**.
   The host command should have no filename after `--binary`:

   ```text
   *** file:
   $ lrzsz-rb --ymodem --binary
   ```

   YMODEM supplies the filename in block zero. The receiver saves `upload.bin`
   in the directory where you started picocom. Use a fresh directory.
   If you enter a name, `lrzsz-rb` reports `garbage on commandline` and exits
   with status 2. genrt then times out waiting for the receiver (`-110`).
   Wait for the shell prompt and repeat step 2; the source file is unchanged.
3. On the host compare `sha256sum upload.bin /path/to/upload.bin` and
   `wc -c upload.bin /path/to/upload.bin`. Likewise `send /etc/hostname`
   reads from initramfs. A supported static genrt ELF uploaded to DATA can be
   invoked with its arguments by absolute path in the running shell. For a
   program taking no arguments use e.g. `taskset 0 /mnt/disk/DATA/program`:
   a lone absolute path outside `/bin` is the shell's print-file shortcut.

Do not run a second terminal or serial logger beside picocom. It hands its
existing line to the helper; sending keystrokes while the helper owns it can
corrupt the exchange. Quit the active helper to cancel, or allow the bounded
handshake to time out. After a successful upload, genrt retains the raw line
for up to four idle read windows (normally 12 seconds) to re-acknowledge a
retransmitted final block without repeating file I/O. Wait for the shell
prompt before typing another command; helper exit alone is not that prompt.
After a clean close the next command can start immediately at the prompt.
After RX loss, emergency output or an abandoned active transfer, stop the
host helper. The console discards trailing input and delays the prompt until
the line has been quiet for 12 seconds. Each late burst restarts that wait.

## What switches on the board

The port, baud rate and pin configuration stay the same. The kernel changes
who owns the byte stream:

1. **Text:** `/dev/console` stdin receives keystrokes, output expands LF to CRLF.
2. **Opening:** reserve the line, reject new text I/O, drain queued output
   and wait for the UART to finish transmitting. Discard stale input.
3. **Raw:** one private open description reads and writes unmodified bytes.
   Normal logs are suppressed. The last close discards residual raw input
   and restores text mode. The receiver's final ACK window runs in userspace
   *before* this close.

Both modes use the same queues and CPU0 UART interrupt. The first writer
starts transmission; a TX interrupt refills the FIFO while bytes remain.
Raw ownership suspends console I/O but [terminal queries](../user/c/common/README.md#terminal-identification)
still identify the console, never the raw descriptor.
An empty software queue does not mean the last stop bit has left the wire.
Only raw open waits for hardware idle. Both text and raw writes return once
queued. Normal last close leaves pending raw bytes ahead of the shell prompt,
without translating them. The protocol still waits for the peer's ACK.

Both tools [open the device](../user/c/aarch64/README.md#exclusive-uart)
with `O_RDWR | O_NONBLOCK`. Open reserves the UART but need not wait for
the last stop bit. The first `POLLOUT` signals that the raw stream can send.
An alarm checks hardware idle if the UART generates no final interrupt.

[`ymodem.h`](../user/c/ymodem.h) sets monotonic deadlines in userspace:
one second to acquire the line, three seconds for a receive operation and
one second for a transmit operation. Short transfers, interrupted waits and
`EAGAIN` use the remaining time. Already accepted bytes stay queued. These
are operation deadlines, not a time limit on the file.

## Protocol and file handling

Only single-file YMODEM-CRC is supported: block zero must contain a decimal
byte length (0 through 64 MiB), and data blocks are 128 or 1024 bytes with
CRC16/XMODEM. The receiver writes exactly the announced length, ignores the
peer pathname, and never opens an existing destination for overwrite. A repeated
block is acknowledged without a second write. An empty final block zero ends
the session; batch, checksum-only and streaming YMODEM-G are not supported.

On send, length is obtained with `lseek(fd, 0, SEEK_END)` then rewind on the
*same open file*. Do not modify the source concurrently: this is not a
snapshot. On receive, data is synced before EOT acknowledgement. If transfer
fails after creation, inspect the reported path and remove it manually before
retrying. The program does not unlink by name: after close, that name might
refer to someone else's file. Exit/fault can likewise leave a partial file;
a successful FAT sync is not a power-loss atomicity guarantee. Throughput is
best effort; use a different transport if the console must remain interactive.
