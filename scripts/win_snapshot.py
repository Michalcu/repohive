#!/usr/bin/env python3
"""Drives a Windows desktop over VNC (a test VM) and takes screenshots.

Usage:

    python3 scripts/win_snapshot.py [--vnc HOST:PORT] [--ssh "ssh -F cfg host"] \\
        --step click:200,300 --step type:hello --step key:Return --step shot:/tmp/a.png

Steps, in the given order (`--step`, repeatable), as in ui_snapshot.py:
    click:X,Y            left click
    rclick:X,Y           right click
    dclick:X,Y           double click
    drag:X,Y,X2,Y2       drag with the left button
    wheel:up|down:N:X,Y  N wheel steps at a point
    type:TEXT            type text (ASCII) into the focused element
    key:NAME             one key by X keysym, with modifiers: key:ctrl+shift+c
    ssh:SCRIPT           a PowerShell script in the VM (needs --ssh)
    run:CMD              a local shell command
    shot:PATH            screenshot (PNG)
    sleep:SECONDS        wait

Coordinates are screen coordinates of the VM. The VNC server must not ask
for a password (QEMU's does not). Needs Pillow.
"""

import argparse
import base64
import shlex
import socket
import struct
import subprocess
import sys
import time

from PIL import Image

KEYSYMS = {
    "Return": 0xFF0D, "Enter": 0xFF0D, "Tab": 0xFF09, "Escape": 0xFF1B, "BackSpace": 0xFF08,
    "Delete": 0xFFFF, "Home": 0xFF50, "End": 0xFF57, "Left": 0xFF51, "Up": 0xFF52,
    "Right": 0xFF53, "Down": 0xFF54, "Page_Up": 0xFF55, "Page_Down": 0xFF56,
    "F1": 0xFFBE, "F2": 0xFFBF, "F3": 0xFFC0, "F4": 0xFFC1, "F5": 0xFFC2, "F11": 0xFFC8,
    "space": 0x20, "Super_L": 0xFFEB,
}
SHIFTED = set('~!@#$%^&*()_+{}|:"<>?')
MODIFIERS = {"ctrl": 0xFFE3, "shift": 0xFFE1, "alt": 0xFFE9, "super": 0xFFEB}


class Vnc:
    def __init__(self, host, port):
        self.sock = socket.create_connection((host, port), timeout=30)
        version = self.read(12)
        if not version.startswith(b"RFB "):
            raise SystemExit(f"not a VNC server: {version!r}")
        self.sock.sendall(b"RFB 003.008\n")
        count = self.read(1)[0]
        types = self.read(count)
        if 1 not in types:
            raise SystemExit("the VNC server wants a password")
        self.sock.sendall(b"\x01")
        if struct.unpack(">I", self.read(4))[0] != 0:
            raise SystemExit("VNC security handshake failed")
        self.sock.sendall(b"\x01")  # shared
        self.width, self.height = struct.unpack(">HH", self.read(4))
        self.read(16)  # pixel format
        self.read(struct.unpack(">I", self.read(4))[0])  # name
        # 32 bits per pixel, little endian, red at bit 16, green 8, blue 0.
        pixel = struct.pack(">BBBBHHHBBB3x", 32, 24, 0, 1, 255, 255, 255, 16, 8, 0)
        self.sock.sendall(b"\x00\x00\x00\x00" + pixel)
        # Raw encoding and the desktop size pseudo-encoding.
        self.sock.sendall(struct.pack(">BxHii", 2, 2, 0, -223))
        self.buttons = 0
        self.x = self.y = 0

    def read(self, size):
        data = bytearray()
        while len(data) < size:
            chunk = self.sock.recv(size - len(data))
            if not chunk:
                raise SystemExit("the VNC server closed the connection")
            data.extend(chunk)
        return bytes(data)

    def pointer(self, x, y, buttons):
        self.x, self.y, self.buttons = x, y, buttons
        self.sock.sendall(struct.pack(">BBHH", 5, buttons, x, y))

    def key(self, keysym, down):
        self.sock.sendall(struct.pack(">BBxxI", 4, 1 if down else 0, keysym))

    def screenshot(self, path):
        self.sock.sendall(struct.pack(">BBHHHH", 3, 0, 0, 0, self.width, self.height))
        image = Image.new("RGB", (self.width, self.height))
        while True:
            kind = self.read(1)[0]
            if kind == 0:
                break
            if kind == 1:  # colour map entries
                self.read(3)
                count = struct.unpack(">H", self.read(2))[0]
                self.read(count * 6)
            elif kind == 2:  # bell
                continue
            elif kind == 3:  # cut text
                self.read(3)
                self.read(struct.unpack(">I", self.read(4))[0])
            else:
                raise SystemExit(f"unexpected VNC message {kind}")
        self.read(1)
        rects = struct.unpack(">H", self.read(2))[0]
        for _ in range(rects):
            x, y, w, h, encoding = struct.unpack(">HHHHi", self.read(12))
            if encoding == -223:  # the desktop changed its size
                self.width, self.height = w, h
                image = Image.new("RGB", (w, h))
                continue
            if encoding != 0:
                raise SystemExit(f"unexpected VNC encoding {encoding}")
            data = self.read(w * h * 4)
            image.paste(Image.frombuffer("RGB", (w, h), data, "raw", "BGRX", 0, 1), (x, y))
        # A size change arrives as its own update; the next one has the pixels.
        if rects == 1 and image.getbbox() is None:
            return self.screenshot(path)
        image.save(path)


def keysym_of(name):
    if name in KEYSYMS:
        return KEYSYMS[name]
    if len(name) == 1:
        return ord(name)
    raise SystemExit(f"unknown key {name}")


def click(vnc, x, y, button=1, count=1):
    vnc.pointer(x, y, 0)
    time.sleep(0.05)
    for _ in range(count):
        vnc.pointer(x, y, button)
        time.sleep(0.05)
        vnc.pointer(x, y, 0)
        time.sleep(0.08)


def run_step(vnc, ssh, step):
    kind, _, value = step.partition(":")
    if kind in ("click", "rclick", "dclick"):
        x, y = (int(v) for v in value.split(","))
        click(vnc, x, y, 4 if kind == "rclick" else 1, 2 if kind == "dclick" else 1)
    elif kind == "drag":
        x, y, x2, y2 = (int(v) for v in value.split(","))
        vnc.pointer(x, y, 0)
        vnc.pointer(x, y, 1)
        for i in range(1, 11):
            vnc.pointer(x + (x2 - x) * i // 10, y + (y2 - y) * i // 10, 1)
            time.sleep(0.03)
        vnc.pointer(x2, y2, 0)
    elif kind == "wheel":
        direction, count, point = value.split(":")
        x, y = (int(v) for v in point.split(","))
        mask = 8 if direction == "up" else 16
        for _ in range(int(count)):
            vnc.pointer(x, y, mask)
            vnc.pointer(x, y, 0)
            time.sleep(0.03)
    elif kind == "type":
        for char in value:
            keysym = 0xFF0D if char == "\n" else ord(char)
            # QEMU's VNC turns keysyms into US key codes and leaves the shift
            # state to the client: without Shift ":" would arrive as ";".
            shifted = char.isupper() or char in SHIFTED
            if shifted:
                vnc.key(MODIFIERS["shift"], True)
            vnc.key(keysym, True)
            vnc.key(keysym, False)
            if shifted:
                vnc.key(MODIFIERS["shift"], False)
            time.sleep(0.02)
    elif kind == "key":
        *mods, name = value.split("+")
        for mod in mods:
            vnc.key(MODIFIERS[mod], True)
        vnc.key(keysym_of(name), True)
        vnc.key(keysym_of(name), False)
        for mod in reversed(mods):
            vnc.key(MODIFIERS[mod], False)
    elif kind == "ssh":
        if not ssh:
            raise SystemExit("ssh: steps need --ssh")
        script = "$ProgressPreference = 'SilentlyContinue'\n" + value
        encoded = base64.b64encode(script.encode("utf-16-le")).decode()
        subprocess.run(
            shlex.split(ssh)
            + [f"powershell -NoProfile -NonInteractive -InputFormat None -EncodedCommand {encoded}"],
            check=False,
        )
    elif kind == "run":
        subprocess.run(value, shell=True, check=False)
    elif kind == "shot":
        vnc.screenshot(value)
        print(f"saved {value}", file=sys.stderr)
    elif kind == "sleep":
        time.sleep(float(value))
    else:
        raise SystemExit(f"unknown step {step}")
    time.sleep(0.15)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--vnc", default="127.0.0.1:5900")
    parser.add_argument("--ssh", help='how to reach the VM, e.g. "ssh -F cfg host"')
    parser.add_argument("--step", action="append", default=[])
    args = parser.parse_args()
    host, _, port = args.vnc.rpartition(":")
    vnc = Vnc(host or "127.0.0.1", int(port))
    print(f"screen {vnc.width}x{vnc.height}", file=sys.stderr)
    for step in args.step:
        run_step(vnc, args.ssh, step)


if __name__ == "__main__":
    main()
