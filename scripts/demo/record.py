#!/usr/bin/env python3
"""Record a picocom session from the local Bash prompt to the Pi benchmark."""
import argparse
import json
import os
import pty
import secrets
import select
import shlex
import termios
import time
from pathlib import Path

DATA = "/mnt/disk/DATA"
COLUMNS, ROWS = 80, 24
DSR = b"\x1b[6n"
HOST_PROMPT = "[user@host genrt]$ "


class Console:
    def __init__(self, fd, cast):
        self.fd = fd
        self.cast = cast
        self.start = time.monotonic()
        self.cwd = "/"

    def send(self, data):
        if os.write(self.fd, data) != len(data):
            raise OSError("short UART write")

    def read(self, timeout):
        if timeout <= 0 or not select.select([self.fd], [], [], timeout)[0]:
            raise TimeoutError("no response from Pi")
        data = os.read(self.fd, 4096)
        if not data:
            raise OSError("UART disconnected")
        self.cast.write(json.dumps([round(time.monotonic() - self.start, 4),
                                    "o", data.decode("ascii")]) + "\n")
        return data

    def wait_for(self, marker, timeout):
        deadline = time.monotonic() + timeout
        data = bytearray()
        while marker not in data:
            data.extend(self.read(deadline - time.monotonic()))
        return data

    def connect(self, port):
        self.wait_for(HOST_PROMPT.encode(), 5)
        time.sleep(0.7)
        self.type_line(f"picocom -b 115200 {shlex.quote(port)}")
        self.wait_for(b"Terminal ready", 5)
        print("Connected. Start the Pi now.", flush=True)

    def boot(self):
        data = self.wait_for(b"Starting kernel ...", 90)
        data = data.rsplit(b"Starting kernel ...", 1)[1]
        deadline = time.monotonic() + 15
        while DSR not in data:
            data += self.read(deadline - time.monotonic())
        if b"Raspberry Pi 3" not in data or b"init: warning:" in data:
            raise RuntimeError("expected a Pi boot with both volumes mounted")
        self.send(f"\033[{ROWS};{COLUMNS}R".encode())
        self.prompt(data)
        time.sleep(2)

    def prompt(self, data=b""):
        prompt = b"\x1b[Jroot@genrt:" + self.cwd.encode() + b"# "
        deadline = time.monotonic() + 12
        while not data.endswith(prompt) or select.select([self.fd], [], [], 0.1)[0]:
            data += self.read(deadline - time.monotonic())
        return data[:-len(prompt)]

    def type_line(self, line):
        print(line, flush=True)
        for byte in line.encode("ascii"):
            self.send(bytes([byte]))
            echo = self.read(3)
            if echo != bytes([byte]):
                raise RuntimeError(f"unexpected UART echo: {echo!r}")
            time.sleep(0.067)
        time.sleep(0.15)
        self.send(b"\r")

    def command(self, line, *, cwd=None, pause=0.65):
        self.type_line(line)
        if cwd:
            self.cwd = cwd
        output = self.prompt().split(b"\x1b", 1)[0].strip().decode("ascii")
        time.sleep(pause)
        return output

    def quiet(self, *args, **kwargs):
        error = self.command(*args, **kwargs)
        if error:
            raise RuntimeError(error)

    def demo(self):
        self.boot()
        self.command("uname -a")
        self.command("whoami")
        self.command("ls /bin")
        self.command("cat /proc/meminfo")
        mounts = self.command("mount", pause=1.1)
        if f"/dev/disk0p2 on {DATA} type vfat (rw)" not in mounts.splitlines():
            raise RuntimeError("no writable DATA volume")
        self.command("ls /dev")
        self.quiet(f"cd {DATA}", cwd=DATA)
        name = "demo-" + secrets.token_hex(3)
        self.quiet(f"mkdir {name}", pause=0.2)
        self.quiet(f"cd {name}", cwd=f"{DATA}/{name}", pause=0.2)
        self.quiet("echo Hello from genrt > message")
        self.quiet("cp message copy")
        if self.command("cat copy") != "Hello from genrt":
            raise RuntimeError("unexpected copy contents")
        self.quiet("rm message copy", pause=0.2)
        self.quiet("cd ..", cwd=DATA, pause=0.2)
        self.quiet(f"rmdir {name}", pause=0.2)
        self.quiet("cd /", cwd="/")
        summary = self.command("taskset 3 rtbench -p 7000 -n 10000 -o 300")
        if "SUMMARY steps=10000" not in summary or "result=3000000" not in summary:
            raise RuntimeError(summary)
        print(summary)


def record(port, path, console_type=Console):
    with path.open("x", encoding="ascii") as cast:
        # A private PTY gives Bash and picocom a real terminal without
        # reading the user's startup files or exposing their prompt.
        pid, fd = pty.fork()
        if pid == 0:
            termios.tcsetwinsize(0, (ROWS, COLUMNS))
            # Exit after picocom (-t): never run board commands on the host
            # if the serial adapter disconnects in the middle of the demo.
            os.execvpe("bash", ["bash", "--noprofile", "--norc", "-it"], {
                "PATH": os.environ["PATH"], "TERM": "xterm-256color",
                "PS1": HOST_PROMPT, "HISTFILE": "/dev/null", "INPUTRC": "/dev/null",
                "LC_ALL": "C",
            })
        try:
            cast.write(json.dumps({"version": 2, "width": COLUMNS, "height": ROWS,
                                   "title": "picocom | Raspberry Pi 3B+ | genrt"}) + "\n")
            console = console_type(fd, cast)
            console.connect(port)
            console.demo()
        finally:
            os.close(fd)
            os.waitpid(pid, 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port")
    parser.add_argument("cast", type=Path)
    args = parser.parse_args()
    record(args.port, args.cast)


if __name__ == "__main__":
    main()
