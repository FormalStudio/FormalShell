#!/usr/bin/env python3
"""A window that takes a file dropped on it, the way a file manager does,
logging what the drag carried.

    droptarget.py APP_ID LOG

Each line of LOG is `<monotonic ms> <event>`: `configure WxH`, `enter
<mime>,...`, `leave`, `drop`, then `uri <line>` for each line of the
`text/uri-list` it received and `finish`. It accepts `text/uri-list` with
the copy action on every enter and motion, and finishes the offer once the
data is read. Talks the Wayland wire protocol through dev/wl.py, so it
needs nothing but python3 and WAYLAND_DISPLAY.
"""

import os
import struct
import sys
import time

from wl import Wire, string

XRGB8888 = 1
COPY = 1
URI_LIST = "text/uri-list"
POOL_W, POOL_H = 3840, 2160


def read_string(body, at=0):
    n = struct.unpack_from("<I", body, at)[0]
    return body[at + 4:at + 4 + n - 1].decode(), at + 4 + n + (-n % 4)


def main(app_id, log_path):
    log = open(log_path, "a", buffering=1)

    def note(what):
        log.write(f"{int(time.monotonic() * 1000)} {what}\n")

    w = Wire("droptarget")
    registry = w.new_id()
    w.send(1, 1, struct.pack("<I", registry))
    found = {}

    def global_(obj, op, body):
        if obj == registry and op == 0:
            name, n = struct.unpack_from("<II", body)
            found[body[8:8 + n - 1].decode()] = name

    w.roundtrip(global_)

    def bind(iface, version):
        if iface not in found:
            sys.exit(f"droptarget: no {iface}")
        i = w.new_id()
        w.send(registry, 0, struct.pack("<I", found[iface]) + string(iface) + struct.pack("<II", version, i))
        return i

    compositor = bind("wl_compositor", 4)
    shm = bind("wl_shm", 1)
    wm = bind("xdg_wm_base", 1)
    seat = bind("wl_seat", 1)
    ddm = bind("wl_data_device_manager", 3)

    device = w.new_id()
    w.send(ddm, 1, struct.pack("<II", device, seat))

    fd = os.memfd_create("droptarget")
    os.ftruncate(fd, POOL_W * POOL_H * 4)
    pool = w.new_id()
    w.send(shm, 0, struct.pack("<Ii", pool, POOL_W * POOL_H * 4), fd=fd)

    surface = w.new_id()
    w.send(compositor, 0, struct.pack("<I", surface))
    xdg_surface = w.new_id()
    w.send(wm, 2, struct.pack("<II", xdg_surface, surface))
    toplevel = w.new_id()
    w.send(xdg_surface, 1, struct.pack("<I", toplevel))
    w.send(toplevel, 2, string(app_id))
    w.send(toplevel, 3, string(app_id))
    w.send(surface, 6)

    pending = (640, 400)
    mimes = {}
    offer = None

    def accept(serial):
        w.send(offer, 0, struct.pack("<I", serial) + string(URI_LIST))
        w.send(offer, 4, struct.pack("<II", COPY, COPY))

    while True:
        obj, op, body = w.read()
        if obj == wm and op == 0:
            w.send(wm, 3, body[:4])
        elif obj == toplevel and op == 0:
            width, height = struct.unpack_from("<ii", body)
            if width > 0 and height > 0:
                pending = (min(width, POOL_W), min(height, POOL_H))
        elif obj == xdg_surface and op == 0:
            w.send(xdg_surface, 4, body[:4])
            note(f"configure {pending[0]}x{pending[1]}")
            buffer = w.new_id()
            w.send(pool, 0, struct.pack("<IiiiiI", buffer, 0, pending[0], pending[1], pending[0] * 4, XRGB8888))
            w.send(surface, 1, struct.pack("<Iii", buffer, 0, 0))
            w.send(surface, 2, struct.pack("<iiii", 0, 0, pending[0], pending[1]))
            w.send(surface, 6)
        elif obj == device and op == 0:
            mimes[struct.unpack_from("<I", body)[0]] = []
        elif obj in mimes and op == 0:
            mimes[obj].append(read_string(body)[0])
        elif obj == device and op == 1:
            serial, _, _, _, offer = struct.unpack_from("<IIiiI", body)
            if offer:
                note("enter " + ",".join(mimes.get(offer, [])))
                accept(serial)
        elif obj == device and op == 2:
            note("leave")
        elif obj == device and op == 4 and offer:
            note("drop")
            r, wfd = os.pipe()
            w.send(offer, 1, string(URI_LIST), fd=wfd)
            os.close(wfd)
            data = b""
            while chunk := os.read(r, 65536):
                data += chunk
            os.close(r)
            for line in data.decode(errors="replace").splitlines():
                note(f"uri {line}")
            w.send(offer, 3)
            w.send(offer, 2)
            note("finish")
            offer = None


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
