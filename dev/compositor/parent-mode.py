#!/usr/bin/env python3
"""parent-mode.py <w>x<h>|get: the first output of the compositor at
$WAYLAND_DISPLAY given a custom mode of that size through
wlr-output-management, or its current size printed (`get`, as WxH).

The rig's headless labwc starts its output at wlroots' 1280x720 and fits a
window into it, so formalwm nested there (shoji-run.sh) would get that
mode whatever it asks for. Standard library only: the rig carries no
wlr-randr.
"""
import os
import socket
import struct
import sys

MANAGER = "zwlr_output_manager_v1"


class Conn:
    def __init__(self):
        name = os.environ.get("WAYLAND_DISPLAY") or "wayland-0"
        path = name if name.startswith("/") else os.path.join(os.environ["XDG_RUNTIME_DIR"], name)
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(5)
        self.sock.connect(path)
        self.next_id = 2
        self.buf = b""

    def new_id(self):
        n = self.next_id
        self.next_id += 1
        return n

    def send(self, obj, opcode, payload=b""):
        self.sock.sendall(struct.pack("<II", obj, ((8 + len(payload)) << 16) | opcode) + payload)

    def events(self):
        while True:
            while len(self.buf) >= 8:
                obj, word = struct.unpack("<II", self.buf[:8])
                size = word >> 16
                if len(self.buf) < size:
                    break
                body, self.buf = self.buf[8:size], self.buf[size:]
                yield obj, word & 0xFFFF, body
            chunk = self.sock.recv(65536)
            if not chunk:
                sys.exit("parent-mode: the compositor closed the connection")
            self.buf += chunk


def string(s):
    data = s.encode() + b"\0"
    return struct.pack("<I", len(data)) + data + b"\0" * (-len(data) % 4)


def read_string(body, at):
    (n,) = struct.unpack_from("<I", body, at)
    return body[at + 4 : at + 4 + n - 1].decode(), at + 4 + n + (-n % 4)


def main():
    want = sys.argv[1] if len(sys.argv) > 1 else "get"
    c = Conn()
    registry, sync = c.new_id(), c.new_id()
    c.send(1, 1, struct.pack("<I", registry))
    c.send(1, 0, struct.pack("<I", sync))
    manager = None
    for obj, op, body in c.events():
        if obj == 1 and op == 0:
            sys.exit("parent-mode: protocol error from the compositor")
        if obj == registry and op == 0:
            (name,) = struct.unpack_from("<I", body)
            iface, at = read_string(body, 4)
            (version,) = struct.unpack_from("<I", body, at)
            if iface == MANAGER:
                manager = c.new_id()
                c.send(registry, 0, struct.pack("<I", name) + string(iface) + struct.pack("<II", min(version, 2), manager))
        if obj == sync:
            break
    if manager is None:
        sys.exit(f"parent-mode: the compositor offers no {MANAGER}")
    heads, modes, current, serial = [], {}, {}, None
    for obj, op, body in c.events():
        if obj == manager and op == 0:
            heads.append(struct.unpack_from("<I", body)[0])
        elif obj == manager and op == 1:
            serial = struct.unpack_from("<I", body)[0]
            break
        elif obj in heads and op == 3:
            modes[struct.unpack_from("<I", body)[0]] = None
        elif obj in heads and op == 5:
            current[obj] = struct.unpack_from("<I", body)[0]
        elif obj in modes and op == 0:
            modes[obj] = struct.unpack_from("<ii", body)
    if not heads:
        sys.exit("parent-mode: the compositor lists no output")
    head = heads[0]
    size = modes.get(current.get(head))
    if want == "get":
        print(f"{size[0]}x{size[1]}" if size else "unknown")
        return
    w, h = (int(v) for v in want.split("x"))
    if size == (w, h):
        return
    config, config_head = c.new_id(), c.new_id()
    c.send(manager, 0, struct.pack("<II", config, serial))
    c.send(config, 0, struct.pack("<II", config_head, head))
    c.send(config_head, 1, struct.pack("<iii", w, h, 0))
    c.send(config, 2)
    for obj, op, body in c.events():
        if obj == config:
            if op == 0:
                return
            sys.exit(f"parent-mode: {w}x{h} was {'refused' if op == 1 else 'cancelled'}")


if __name__ == "__main__":
    main()
