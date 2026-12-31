#!/usr/bin/env python3
"""Opt-in production YMODEM/FAT check; does not implement a GTRT case.

Run from the repo root with a built disk-bearing QEMU kernel and the stock
production initramfs. The output directory must not exist. Requires Python
3.11+, QEMU, lrzsz, cpio, sfdisk, and mtools.
"""

import argparse
import binascii
import hashlib
import json
import os
from pathlib import Path
import select
import shlex
import shutil
import socket
import subprocess
import sys
import time
from contextlib import contextmanager


DATA = "/mnt/disk/DATA"
CRC, ACK, NAK, CAN = b"C", b"\x06", b"\x15", b"\x18"
DSR = b"\x1b[6n"
SHELL_READY = b"\r\x1b[s\x1b[u\r\x1b[s\x1b[J"
LRZSZ_AUTOSTART = b"rz\r**\x18B00000000000000\r\x8a\x11"
QUIET = 0.15


class ContractError(Exception):
    pass


def require(condition, message):
    if not condition:
        raise ContractError(message)


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=2)


@contextmanager
def process(argv, **kwargs):
    proc = subprocess.Popen(argv, **kwargs)
    try:
        yield proc
    finally:
        stop(proc)
        for stream in (proc.stdin, proc.stdout):
            if stream is not None:
                stream.close()


def wait_fd(readers, writers, until):
    remaining = until - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("deadline expired")
    ready, writable, _ = select.select(readers, writers, [], remaining)
    if not (ready or writable):
        raise TimeoutError("deadline expired")
    return ready, writable


def write(fd, data, until):
    while data:
        wait_fd([], [fd], until)
        data = data[os.write(fd, data):]


class Serial:
    def __init__(self, qemu, log, tx_log, limit):
        self.qemu, self.log, self.tx_log, self.limit = qemu, log, tx_log, limit
        self.rx = qemu.stdout.fileno()
        self.tx = qemu.stdin.fileno()
        self.pending = b""
        self.shell_ready = False
        self.control_tail = b""
        os.set_blocking(self.tx, False)

    def deadline(self, seconds):
        return min(self.limit, time.monotonic() + seconds)

    def read(self, eof_ok=False):
        data = os.read(self.rx, 4096)
        self.log.write(data)
        if not data and not eof_ok:
            raise ContractError("QEMU serial EOF before the expected poweroff")
        controls = self.control_tail + data
        self.shell_ready |= SHELL_READY in controls
        self.control_tail = controls[-(len(SHELL_READY) - 1):]
        return data

    def send(self, data, until):
        self.tx_log.write(data)
        write(self.tx, data, until)

    def scan(self, marker, seconds):
        """Find a wire control sequence, not a prompt or diagnostic string."""
        until = self.deadline(seconds)
        while marker not in self.pending:
            self.pending = self.pending[-len(marker):]
            wait_fd([self.rx], [], until)
            self.pending += self.read()
        self.pending = self.pending.split(marker, 1)[1]

    def quiet(self, seconds=QUIET):
        until = self.deadline(3)
        self.pending = b""
        while True:
            ready, _, _ = select.select([self.rx], [], [], seconds)
            if not ready:
                return
            self.read()
            if time.monotonic() >= until:
                raise TimeoutError("serial did not settle")

    def command(self, line):
        # A completed peer can precede raw-session release. The shell's ANSI
        # redraw only synchronizes the handoff; it is not a transfer result.
        until = self.deadline(30)
        while not self.shell_ready:
            wait_fd([self.rx], [], until)
            self.read()
        self.quiet()
        self.shell_ready = False
        self.control_tail = b""
        # Pace the short shell command; do not pace YMODEM frames.
        until = self.deadline(2)
        for byte in (line + "\r").encode("ascii"):
            self.send(bytes((byte,)), until)
            time.sleep(0.001)

    def recv_start(self, name):
        self.command(f"/bin/recv {name}")
        # Shell Enter finishes with CRLF; then the raw receiver advertises CRC.
        self.scan(b"\n" + CRC, 8)

    def expect(self, data, seconds=8):
        until = self.deadline(seconds)
        while len(self.pending) < len(data):
            wait_fd([self.rx], [], until)
            self.pending += self.read()
        got, self.pending = self.pending[:len(data)], self.pending[len(data):]
        require(got == data, f"wire: expected {data.hex()}, got {got.hex()}")

    def peer(self, argv, cwd, log, initial=b""):
        """Relay one peer over a socketpair; EOF, not poll(), drains its final ACK."""
        until = self.deadline(90)
        relay, child = socket.socketpair()
        with relay, child, process(argv, cwd=cwd, stdin=child, stdout=child,
                                   stderr=log) as peer:
            child.close()
            relay.setblocking(False)
            write(relay.fileno(), initial + self.pending, until)
            self.pending = b""
            while True:
                ready, _ = wait_fd([relay, self.rx], [], until)
                if relay in ready:
                    try:
                        data = relay.recv(4096)
                    except ConnectionResetError:
                        # Closing with unread bytes can reset the socket.
                        # The peer's status is still required below.
                        break
                    if not data:
                        break
                    self.send(data, until)
                if self.rx in ready:
                    data = self.read()
                    try:
                        write(relay.fileno(), data, until)
                    except (BrokenPipeError, ConnectionResetError):
                        # The peer may have closed while its final ACK is
                        # still queued for us to read in the next iteration.
                        pass
            require(peer.wait(timeout=2) == 0, f"{Path(argv[0]).name} failed: {peer.returncode}")

    def poweroff(self, command):
        self.command(command)
        until = self.deadline(12)
        while True:
            wait_fd([self.rx], [], until)
            if not self.read(eof_ok=True):
                break
        require(self.qemu.wait(timeout=2) == 0, "QEMU did not power off cleanly")


def frame(number, data):
    require(len(data) <= 128, "scripted payload exceeds a 128-byte packet")
    body = data.ljust(128, b"\0")
    return bytes((1, number, number ^ 255)) + body + binascii.crc_hqx(body, 0).to_bytes(2, "big")


def digest(path):
    with path.open("rb") as stream:
        return path.stat().st_size, hashlib.file_digest(stream, "sha256").hexdigest()


def check_file(actual, expected):
    actual_id, expected_id = digest(actual), digest(expected)
    require(actual_id == expected_id, f"{actual}: {actual_id} != {expected_id}")
    print(f"PASS {actual.parent.name}/{actual.name}: {actual_id[0]} bytes sha256={actual_id[1]}")


def host(argv, repo, timeout=30):
    return subprocess.run(argv, cwd=repo, check=True, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, timeout=timeout).stdout


def run(args, out):
    repo = args.repo.resolve()
    arch = repo / "target/aarch64-unknown-none-softfloat" / args.profile
    archive = args.initramfs.resolve() if args.initramfs else arch / "initramfs.cpio"
    disk = out / "disk.raw"
    phase = "setup"
    try:
        sb, rb = (next((p for name in names if (p := shutil.which(name))), None)
                  for names in (("lrzsz-sb", "sb"), ("lrzsz-rb", "rb")))
        if not sb or not rb:
            raise OSError("lrzsz sb/rb (or lrzsz-sb/lrzsz-rb) are not on PATH")
        for tool in ("qemu-system-aarch64", "mcopy", "mdir", "sfdisk", "cpio", "cargo"):
            if not shutil.which(tool):
                raise OSError(f"{tool} is not on PATH")
        for artifact in (archive, arch / "genrt-aarch64.elf",
                         arch / f"qemu-virt-smp{args.cpus}-disk.dtb"):
            digest_result = digest(artifact)
            print(f"artifact {artifact}: sha256={digest_result[1]}")
        entries = set(host(["cpio", "-it", "--quiet", "-F", archive], repo).decode().splitlines())
        if not {"bin/send", "bin/recv", "bin/poweroff", "etc/hostname", "etc/fstab"} <= entries:
            raise OSError("initramfs lacks transfer utilities, poweroff, hostname, or fstab")
        host(["cargo", "xtask", "disk-create", "--layout", "examples/storage/disk.toml",
              "--size-mib", "256", "--output", disk], repo, timeout=180)
        table = json.loads(host(["sfdisk", "--json", disk], repo))["partitiontable"]
        boot, data = table["partitions"]
        sector = table["sectorsize"]
        fat = f"{disk}@@{data['start'] * sector}"
        boot_offset, boot_size = boot["start"] * sector, boot["size"] * sector

        def boot_hash():
            with disk.open("rb") as raw:
                raw.seek(boot_offset)
                checksum = hashlib.sha256()
                for offset in range(0, boot_size, 1024 * 1024):
                    count = min(1024 * 1024, boot_size - offset)
                    block = raw.read(count)
                    require(len(block) == count, "short BOOT partition read")
                    checksum.update(block)
                return checksum.hexdigest()

        original_boot = boot_hash()
        command = shlex.split(host(["cargo", "xtask", "qemu-cmd", "--arch", "aarch64",
                                    "--profile", args.profile, "--cpus", str(args.cpus),
                                    "--initramfs", archive, "--disk", disk], repo).decode()
                              .replace("\\\n", ""))
        command.remove("-S")
        command.remove("-s")
        (out / "qemu-command.txt").write_text(shlex.join(command) + "\n")
        sources = out / "sources"
        downloads = out / "downloads"
        extracted = out / "fat"
        for directory in (sources, downloads, extracted):
            directory.mkdir()
        sizes = (0, 127, 128, 129, 1023, 1024, 1025, 256 * 1024 + 17)
        pattern = bytes(range(256))
        uploads = {}
        for size in sizes:
            source = sources / f"p{size}.bin"
            source.write_bytes((pattern * (size // 256 + 1))[:max(0, size - 1)] +
                               (b"\x1a" if size else b""))
            uploads[source.name] = source

        def archived(name):
            dest = sources / name.rsplit("/", 1)[-1]
            dest.write_bytes(host(["cpio", "-i", "--quiet", "--to-stdout", "-F", archive, name], repo))
            return dest

        uploads["poweroff"] = archived("bin/poweroff")
        hostname = archived("etc/hostname")
        recovered = sources / "recover.bin"
        recovered.write_bytes(pattern[:128])

        phase = "QEMU startup (host launch or guest boot)"
        with (out / "serial.log").open("wb", buffering=0) as serial_log, \
                (out / "serial-input.log").open("wb", buffering=0) as tx_log, \
                (out / "qemu-stderr.log").open("wb") as qemu_log, \
                (out / "lrzsz.log").open("wb", buffering=0) as peer_log, \
                process(command, cwd=repo, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                        stderr=qemu_log, bufsize=0) as qemu:
            uart = Serial(qemu, serial_log, tx_log, time.monotonic() + 360)
            uart.scan(DSR, 20)
            uart.send(b"\x1b[24;80R", uart.deadline(2))

            phase = "devfs listing and terminal redirection"
            uart.command("/bin/ls /dev")
            # The VFS contract checks entries. Here only synchronize on the
            # next shell handoff, independently of other registered devices.
            line = "/bin/echo hello > /dev/console"
            uart.command(line)
            # One shell echo and one redirected line before the next redraw.
            uart.expect(line.encode("ascii") + b"\r\nhello\r\n" + SHELL_READY)
            print("PASS shell handoff and devfs console CRLF redirection")

            def receive(name, source, autostart=False):
                uart.recv_start(f"{DATA}/{name}")
                if autostart:
                    uart.send(LRZSZ_AUTOSTART, uart.deadline(2))
                uart.peer([sb, "--ymodem", "-k", source.name], sources, peer_log, CRC)

            def send(path, expected):
                uart.command(f"/bin/send {path}")
                uart.quiet()
                uart.peer([rb, "--ymodem", "-b"], downloads, peer_log)
                check_file(downloads / path.rsplit("/", 1)[-1], expected)

            for name, source in uploads.items():
                autostart = name == "p129.bin"
                phase = f"lrzsz upload {name}" + (" after auto-start preamble" if autostart else "")
                receive(name, source, autostart)
                if autostart:
                    print("PASS lrzsz upload after auto-start preamble")
                phase = f"lrzsz download {name}"
                send(f"{DATA}/{name}", source)
            phase = "readonly initramfs download"
            send("/etc/hostname", hostname)

            for phase, path, metadata in (
                ("no clobber", f"{DATA}/p129.bin", b"peer.bin\0" b"1"),
                ("readonly boot", "/mnt/disk/readonly.bin", b"peer.bin\0" b"1"),
                ("invalid metadata", f"{DATA}/bad.bin", b"peer.bin\0bad-size"),
            ):
                uart.recv_start(path)
                uart.send(frame(0, metadata), uart.deadline(2))
                uart.expect(CAN * 2)
                print(f"PASS {phase}: peer received CAN CAN")

            phase = "partial cancellation"
            uart.recv_start(f"{DATA}/partial.bin")
            uart.send(frame(0, b"peer.bin\0" b"256"), uart.deadline(2))
            uart.expect(ACK + CRC)
            uart.send(frame(1, pattern[:128]), uart.deadline(2))
            uart.expect(ACK)
            uart.send(CAN * 2, uart.deadline(2))
            uart.expect(CAN * 2)
            print("PASS partial cancellation: first data ACK, then CAN CAN")

            phase = "silent sender timeout"
            uart.recv_start(f"{DATA}/timeout.bin")
            until = uart.deadline(55)
            retries = 0
            while True:
                while not uart.pending:
                    wait_fd([uart.rx], [], until)
                    uart.pending = uart.read()
                if uart.pending[:1] == CAN:
                    break
                uart.expect(CRC)
                retries += 1
            uart.expect(CAN * 2)
            require(retries > 0, "silent receiver cancelled without retrying")
            print(f"PASS timeout: {retries} retries then CAN CAN")

            phase = "CRC retry, duplicate ACK and recovery"
            uart.recv_start(f"{DATA}/recover.bin")
            uart.send(frame(0, b"remote.bin\0" b"128"), uart.deadline(2))
            uart.expect(ACK + CRC)
            packet = frame(1, pattern[:128])
            uart.send(packet[:-1] + bytes((packet[-1] ^ 1,)), uart.deadline(2))
            uart.expect(NAK)
            for _ in range(2):
                uart.send(packet, uart.deadline(2))
                uart.expect(ACK)
            uart.send(b"\x04", uart.deadline(2))
            uart.expect(ACK + CRC)
            final = frame(0, b"")
            uart.send(final, uart.deadline(2))
            uart.expect(ACK)
            phase = "lost final ACK and terminal linger"
            time.sleep(3.2)
            uart.send(final, uart.deadline(2))
            uart.expect(ACK)
            print("PASS terminal linger: duplicate final block ACK after 3.2 seconds")
            send(f"{DATA}/recover.bin", recovered)

            phase = "execute uploaded ELF and power off"
            uart.poweroff(f"/bin/taskset 0 {DATA}/poweroff")
            print("PASS uploaded production poweroff ELF: QEMU exited cleanly")

        phase = "offline FAT verification"
        require(boot_hash() == original_boot, "readonly BOOT partition contents changed")
        listing = host(["mdir", "-b", "-i", fat, "::/"], repo).decode().splitlines()
        names = {line.removeprefix("::/").lower() for line in listing}
        expected = {*uploads, "hello.txt", recovered.name}
        require(names - {"partial.bin"} == expected, f"unexpected DATA entries: {sorted(names)}")
        for name, source in {**uploads, recovered.name: recovered}.items():
            dest = extracted / name
            host(["mcopy", "-i", fat, f"::/{name}", dest], repo)
            check_file(dest, source)
        if "partial.bin" in names:
            dest = extracted / "partial.bin"
            host(["mcopy", "-i", fat, "::/partial.bin", dest], repo)
            partial = dest.read_bytes()
            require(partial == pattern[:len(partial)] and len(partial) <= 128,
                    "cancelled transfer contains data beyond accepted prefix")
            print(f"PASS cancelled file: retained {len(partial)} prefix bytes")
        print("PASS readonly BOOT unchanged; no files from rejected headers or timeout")
    except (ContractError, OSError, subprocess.SubprocessError) as error:
        print(f"FAIL [{phase}]: {error}", file=sys.stderr)
        if isinstance(error, subprocess.CalledProcessError) and error.stderr:
            print(error.stderr.decode(errors="replace"), file=sys.stderr)
        return 1
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--initramfs", type=Path)
    parser.add_argument("--cpus", type=int, choices=range(1, 5), default=4)
    parser.add_argument("--profile", choices=("debug", "release"), default="debug")
    args = parser.parse_args()
    out = args.output_dir.resolve()
    out.mkdir()
    print(f"evidence: {out}", flush=True)
    return run(args, out)


if __name__ == "__main__":
    sys.exit(main())
