#!/usr/bin/env python3
"""A virtual keyboard held for the life of a nested session, which no rig
parent provides: with no keyboard on the seat Hyprland gives no window
keyboard focus (`setKeyboardFocus without a valid keyboard capability`),
and a pointer constraint only activates on the window holding it, so a
game's lock never could. It sends a us keymap and no key, then waits for
the compositor to go. Talks the Wayland wire protocol through dev/wl.py.
"""

import os
import struct
import sys

from wl import Wire, string

KEYMAP = b"""xkb_keymap {
  xkb_keycodes { include "evdev+aliases(qwerty)" };
  xkb_types { include "complete" };
  xkb_compat { include "complete" };
  xkb_symbols { include "pc+us+inet(evdev)" };
};
\0"""
XKB_V1 = 1


def main():
    w = Wire("vkeyboard")
    registry = w.new_id()
    w.send(1, 1, struct.pack("<I", registry))
    found = {}

    def global_(obj, op, body):
        if obj == registry and op == 0:
            name, n = struct.unpack_from("<II", body)
            found[body[8:8 + n - 1].decode()] = name

    w.roundtrip(global_)
    for iface in ("wl_seat", "zwp_virtual_keyboard_manager_v1"):
        if iface not in found:
            sys.exit(f"vkeyboard: no {iface}")

    def bind(iface):
        i = w.new_id()
        w.send(registry, 0, struct.pack("<I", found[iface]) + string(iface) + struct.pack("<II", 1, i))
        return i

    seat = bind("wl_seat")
    manager = bind("zwp_virtual_keyboard_manager_v1")
    keyboard = w.new_id()
    w.send(manager, 0, struct.pack("<II", seat, keyboard))
    fd = os.memfd_create("vkeyboard-keymap")
    os.write(fd, KEYMAP)
    w.send(keyboard, 0, struct.pack("<II", XKB_V1, len(KEYMAP)), fd=fd)
    w.roundtrip()
    while True:
        w.read()


if __name__ == "__main__":
    main()
