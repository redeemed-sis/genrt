"""Cross the production packet state machines with real host YMODEM peers."""
import binascii
import hashlib
import os
from pathlib import Path
import socket
import shutil
import subprocess
import tempfile

def build(root, name):
    executable = root / name
    subprocess.run(["clang", "-std=gnu11", "-Wall", "-Wextra", "-Werror",
                    "-include", "tests/user/ymodem_host_include/syscall.h", f"user/c/{name}.c",
                    "-o", executable], check=True)
    return executable
def tool(name):
    cmd = shutil.which("lrzsz-" + name) or shutil.which(name)
    if not cmd:
        raise RuntimeError("install lrzsz")
    return cmd

def pair(guest, peer, cwd):
    guest_line, host_line = socket.socketpair()
    jobs = []
    try:
        for args, fd in ((peer, host_line), (guest, guest_line)):
            jobs.append(subprocess.Popen(args, stdin=fd, stdout=fd, cwd=cwd))
        for job in reversed(jobs):
            if job.wait(timeout=45):
                raise RuntimeError(f"{job.args} failed")
    finally:
        for job in jobs:
            if job.poll() is None: job.kill()
            job.wait()
        guest_line.close()
        host_line.close()

def frame(seq, payload):
    data = payload.ljust(128, b"\x1a")
    return bytes([1, seq, 255-seq]) + data + binascii.crc_hqx(data, 0).to_bytes(2, "big")


def exact(line, n):
    data = b""
    while len(data) < n:
        chunk = line.recv(n - len(data))
        if not chunk:
            raise RuntimeError("unexpected disconnect")
        data += chunk
    return data


def receiver_faults(recv, dest, mode):
    guest, line = socket.socketpair()
    line.settimeout(4)
    env = dict(os.environ, YM_TEST_FAULT=mode)
    job = subprocess.Popen([recv, "-d", "/dev/uart1", dest], stdin=guest, stdout=guest, env=env)
    try:
        assert exact(line, 1) == b"C"
        if mode == "timeout":
            assert job.wait(timeout=5) != 0 and not dest.exists()
            return
        meta = b"../../never-use-this\x004\x00"
        line.sendall(b"rz\r**\x18B00000000000000\r\x8a\x11")
        line.sendall(frame(0, meta if mode != "size" else b"name\x0067108865\x00"))
        if mode in ("size", "exists"):
            assert exact(line, 2) == b"\x18\x18"
        else:
            assert exact(line, 2) == b"\x06C"
            if mode == "cancel":
                line.sendall(b"\x18\x18")
            else:
                pkt = frame(1, b"x\x00\xff\x1a")
                line.sendall(pkt[:-1] + bytes([pkt[-1] ^ 1]))
                assert exact(line, 1) in (b"C", b"\x15")
                line.sendall(pkt)
                if mode != "nospace":
                    assert exact(line, 1) == b"\x06"
                    line.sendall(pkt)  # Previous ACK lost: no second write.
                    assert exact(line, 1) == b"\x06"
                    line.sendall(b"\x04")
                    if mode != "sync":
                        assert exact(line, 2) == b"\x06C"
                        line.sendall(frame(0, b"\x00"))
                        assert exact(line, 1) == b"\x06"
                        line.sendall(frame(0, b"\x00"))  # Lost final ACK.
                        assert exact(line, 1) == b"\x06"
        assert (job.wait(timeout=5) == 0) == (mode == "duplicate")
    finally:
        if job.poll() is None: job.kill()
        job.wait()
        guest.close()
        line.close()


def sender_retry(send, source):
    """Lose one ACK, then explicitly NAK: both retries must be identical."""
    guest, line = socket.socketpair()
    line.settimeout(4)
    job = subprocess.Popen([send, "-d", "/dev/uart1", source], stdin=guest, stdout=guest,
                           env=dict(os.environ, YM_TEST_FAULT="retry"))
    try:
        line.sendall(b"C")
        header = exact(line, 133)
        assert header[:3] == b"\x01\x00\xff"
        line.sendall(b"\x06C")
        packet = exact(line, 1029)
        assert packet[:3] == b"\x02\x01\xfe"
        assert exact(line, 1029) == packet
        line.sendall(b"\x15")
        assert exact(line, 1029) == packet
        line.sendall(b"\x06")
        assert exact(line, 1) == b"\x04"
        line.sendall(b"\x15")
        assert exact(line, 1) == b"\x04"
        line.sendall(b"\x06C")
        assert exact(line, 133) == frame(0, bytes(128))
        line.sendall(b"\x06")
        assert job.wait(timeout=5) == 0
    finally:
        if job.poll() is None: job.kill()
        job.wait()
        guest.close()
        line.close()


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    send, recv = (build(root, name) for name in ("send", "recv"))
    incoming = root / "incoming"
    incoming.mkdir()
    for size in (0, 1, 128, 129, 1024, 1025, 256*1024+1):
        content = (bytes(range(256)) * (size//256+1))[:max(0,size-1)] + b"\x1a" * bool(size)
        source = root / "source.bin"
        source.write_bytes(content)
        copy = root / "copy.bin"
        pair([recv, copy], [tool("sb"), "--ymodem", "-k", "-q", source], incoming)
        pair([send, copy], [tool("rb"), "--ymodem", "-q"], incoming)
        for f in (copy, incoming/"copy.bin"):
            actual = f.read_bytes()
            assert len(actual) == size and hashlib.sha256(actual).digest() == hashlib.sha256(content).digest()
            f.unlink()
        print(f"PASS: {size} bytes both directions", flush=True)
    source.write_bytes(bytes(range(256)))
    result = subprocess.run([recv, "-d", source, copy], capture_output=True, timeout=2)
    assert result.returncode == 1 and source.read_bytes() == bytes(range(256))
    result = subprocess.run([recv, copy], stdin=subprocess.DEVNULL, capture_output=True,
                            env=dict(os.environ, YM_TEST_FAULT="late"), timeout=3)
    assert result.returncode == 1 and b"UART unavailable" in result.stderr
    assert not copy.exists()
    sender_retry(send, source)
    for mode in ("timeout", "size", "exists", "cancel", "nospace", "sync", "duplicate"):
        dest = root / mode
        if mode == "exists": dest.write_bytes(b"untouched")
        receiver_faults(recv, dest, mode)
        if mode in ("timeout", "size"): assert not dest.exists()
        elif mode == "exists": assert dest.read_bytes() == b"untouched"
        elif mode in ("cancel", "nospace"): assert dest.read_bytes() == b""
        else: assert dest.read_bytes() == b"x\x00\xff\x1a"
