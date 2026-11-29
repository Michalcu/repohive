#!/usr/bin/env python3
"""Runs RepoHive on a virtual display, performs steps and saves a screenshot.

Usage (from the repository root, after `cargo build -p desktop`):

    xvfb-run -a -s "-screen 0 1280x800x24" \
        python3 scripts/ui_snapshot.py --out /tmp/shot.png --step click:200,300

Steps, in the given order (`--step`, repeatable):
    click:X,Y            left click
    rclick:X,Y           right click
    dclick:X,Y           double click
    drag:X,Y,X2,Y2       drag with the left button
    wheel:up|down:N:X,Y  N wheel steps at a point
    resize:W,H           resize the window (Xvfb has no window manager)
    type:TEXT            type ASCII text into the focused element
    key:NAME             one key by X keysym, with modifiers: key:ctrl+shift+c
    run:CMD              shell command
    shot:PATH            intermediate screenshot
    sleep:SECONDS        wait

The window opens in the top left corner of a clean Xvfb, so coordinates are
window coordinates. Requires python3-xlib and ImageMagick.
"""

import argparse
import os
import subprocess
import sys
import time

from Xlib import X, XK, display
from Xlib.ext import xtest

SPECIAL_KEYSYMS = {
    " ": "space", "/": "slash", "-": "minus", ".": "period", ",": "comma",
    "_": "underscore", "~": "asciitilde", ":": "colon", "=": "equal",
    "'": "apostrophe", '"': "quotedbl", "|": "bar", ">": "greater", "<": "less",
    "$": "dollar", "#": "numbersign", "*": "asterisk", "&": "ampersand",
    ";": "semicolon", "(": "parenleft", ")": "parenright", "!": "exclam",
    "?": "question", "@": "at", "+": "plus", "[": "bracketleft",
    "]": "bracketright", "{": "braceleft", "}": "braceright", "\\": "backslash",
    "%": "percent", "^": "asciicircum", "`": "grave",
}
MODIFIERS = {"ctrl": XK.XK_Control_L, "shift": XK.XK_Shift_L, "alt": XK.XK_Alt_L}


def button(dpy, x, y, number, count=1):
    root = dpy.screen().root
    root.warp_pointer(x, y)
    dpy.sync()
    for _ in range(count):
        xtest.fake_input(dpy, X.ButtonPress, number)
        xtest.fake_input(dpy, X.ButtonRelease, number)
        dpy.sync()
        time.sleep(0.05)


def drag(dpy, x, y, x2, y2, steps=10):
    root = dpy.screen().root
    root.warp_pointer(x, y)
    dpy.sync()
    xtest.fake_input(dpy, X.ButtonPress, 1)
    dpy.sync()
    for i in range(1, steps + 1):
        time.sleep(0.02)
        root.warp_pointer(x + (x2 - x) * i // steps, y + (y2 - y) * i // steps)
        dpy.sync()
    xtest.fake_input(dpy, X.ButtonRelease, 1)
    dpy.sync()


def focus_window_under_pointer(dpy):
    """Xvfb runs no window manager, so keyboard focus is handed over manually."""
    pointer = dpy.screen().root.query_pointer()
    if pointer.child:
        dpy.set_input_focus(pointer.child, X.RevertToParent, X.CurrentTime)
        dpy.sync()


def press_keysym(dpy, name):
    parts = name.split("+")
    keysym = XK.string_to_keysym(parts[-1])
    keycode = dpy.keysym_to_keycode(keysym)
    if keycode == 0:
        raise SystemExit(f"unknown key: {name}")
    held = [dpy.keysym_to_keycode(MODIFIERS[m]) for m in parts[:-1]]
    if dpy.keycode_to_keysym(keycode, 0) != keysym:
        held.append(dpy.keysym_to_keycode(XK.XK_Shift_L))
    for code in held:
        xtest.fake_input(dpy, X.KeyPress, code)
    xtest.fake_input(dpy, X.KeyPress, keycode)
    xtest.fake_input(dpy, X.KeyRelease, keycode)
    for code in reversed(held):
        xtest.fake_input(dpy, X.KeyRelease, code)
    dpy.sync()


def type_text(dpy, text):
    for char in text:
        press_keysym(dpy, SPECIAL_KEYSYMS.get(char, char))
        time.sleep(0.01)


def point(value):
    x, y = (int(v) for v in value.split(","))
    return x, y


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default="target/debug/repohive")
    parser.add_argument("--arg", action="append", default=[], help="argument for the app")
    parser.add_argument("--out", required=True)
    parser.add_argument("--wait", type=float, default=3.0, help="seconds after start")
    parser.add_argument("--settle", type=float, default=0.8, help="seconds after each step")
    parser.add_argument("--step", action="append", default=[], help="see the description")
    args = parser.parse_args()

    if "DISPLAY" not in os.environ:
        sys.exit("DISPLAY is not set; run through xvfb-run")

    app = subprocess.Popen([args.binary, *args.arg])
    try:
        time.sleep(args.wait)
        dpy = display.Display()
        for step in args.step:
            kind, _, value = step.partition(":")
            if kind in ("click", "rclick", "dclick"):
                number = 3 if kind == "rclick" else 1
                button(dpy, *point(value), number, 2 if kind == "dclick" else 1)
                focus_window_under_pointer(dpy)
            elif kind == "drag":
                x, y, x2, y2 = (int(v) for v in value.split(","))
                drag(dpy, x, y, x2, y2)
            elif kind == "wheel":
                direction, count, where = value.split(":")
                button(dpy, *point(where), 4 if direction == "up" else 5, int(count))
            elif kind == "resize":
                width, height = point(value)
                for window in dpy.screen().root.query_tree().children:
                    if window.get_attributes().map_state == X.IsViewable:
                        window.configure(width=width, height=height)
                dpy.sync()
            elif kind == "type":
                type_text(dpy, value)
            elif kind == "key":
                press_keysym(dpy, value)
            elif kind == "run":
                subprocess.run(value, shell=True, check=True)
            elif kind == "shot":
                subprocess.run(["import", "-window", "root", value], check=True)
                continue
            elif kind == "sleep":
                time.sleep(float(value))
                continue
            else:
                sys.exit(f"unknown step: {step}")
            time.sleep(args.settle)
        subprocess.run(["import", "-window", "root", args.out], check=True)
    finally:
        app.terminate()
        try:
            app.wait(timeout=5)
        except subprocess.TimeoutExpired:
            app.kill()


if __name__ == "__main__":
    main()
