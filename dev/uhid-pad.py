#!/usr/bin/env python3
"""A game controller on /dev/uhid, the VM rig's stand-in for a real pad.

The rig guests have no controller to plug in, so this creates one through
uhid and plays the pad's side of the wire, the kernel's own driver binding
it as it would the real thing:

  dualsense  a USB DualSense with Sony's ids, answering the feature reports
             hid-playstation reads at probe, which builds the gamepad,
             motion and touchpad event nodes, the lightbar and player LEDs,
             hidraw and the battery supply.
  xbox       an Xbox Wireless Controller on Bluetooth with Microsoft's ids
             and that pad's report layout, which hid-microsoft (or
             hid-generic) turns into one gamepad event node and hidraw.

It streams input report 0x01 at --rate Hz as a real pad does, takes scripted
input one command per line from the --control FIFO, and logs every output
report the host sends as a decoded JSON line to --log. Once the nodes exist
it opens them to the session user the way a desktop's udev and logind
would, then writes their paths to --status.

  sudo -n python3 dev/uhid-pad.py --pad <dualsense|xbox> --control <fifo> \\
      --log <jsonl> --status <json> [--rate 250]

Commands: stick <l|r> <x> <y> (-1..1, y down), trigger <l|r> <0..1>,
press|release <button>, sweep <seconds>, rest, quit; and on the DualSense
touch <0|1> <x> <y> (0..1), lift <0|1>, gyro <x> <y> <z> (deg/s),
accel <x> <y> <z> (g), battery <0..100> <0|1>.
"""
import argparse
import glob
import json
import math
import os
import select
import signal
import struct
import subprocess
import sys
import threading
import time

UHID_DESTROY = 1
UHID_START = 2
UHID_STOP = 3
UHID_OPEN = 4
UHID_CLOSE = 5
UHID_OUTPUT = 6
UHID_GET_REPORT = 9
UHID_GET_REPORT_REPLY = 10
UHID_CREATE2 = 11
UHID_INPUT2 = 12
UHID_SET_REPORT = 13
UHID_SET_REPORT_REPLY = 14

# u32 type plus the largest union member, uhid_create2_req (4372 bytes).
EVENT_SIZE = 4 + 128 + 64 + 64 + 2 + 2 + 4 * 4 + 4096
DATA_MAX = 4096

BUS_USB = 0x03
BUS_BLUETOOTH = 0x05
MAC = "a0:5a:5e:d5:00:01"

# Vendor page; the driver connects hidraw only and parses reports itself, but
# raw_event only sees report ids declared here.
DESCRIPTOR = bytes([
    0x06, 0x00, 0xFF,        # Usage Page (Vendor 0xFF00)
    0x09, 0x01,              # Usage (0x01)
    0xA1, 0x01,              # Collection (Application)
    0x15, 0x00,              #   Logical Minimum (0)
    0x26, 0xFF, 0x00,        #   Logical Maximum (255)
    0x75, 0x08,              #   Report Size (8)
    0x85, 0x01, 0x09, 0x20, 0x95, 0x3F, 0x81, 0x02,  # Input 0x01, 63 bytes
    0x85, 0x02, 0x09, 0x21, 0x95, 0x2F, 0x91, 0x02,  # Output 0x02, 47 bytes
    0x85, 0x05, 0x09, 0x22, 0x95, 0x28, 0xB1, 0x02,  # Feature 0x05, 40 bytes
    0x85, 0x09, 0x09, 0x23, 0x95, 0x13, 0xB1, 0x02,  # Feature 0x09, 19 bytes
    0x85, 0x20, 0x09, 0x24, 0x95, 0x3F, 0xB1, 0x02,  # Feature 0x20, 63 bytes
    0xC0,                    # End Collection
])

HW_VERSION = 0x00000617
FW_VERSION = 0x0110002A
# Feature version 2.36; 2.21 and later take the driver's vibration v2 path.
UPDATE_VERSION = 0x0224


def feature_pairing():
    buf = bytearray(20)
    buf[0] = 0x09
    # Stored little endian; the driver prints it back reversed into uniq.
    buf[1:7] = bytes(reversed(bytes.fromhex(MAC.replace(":", ""))))
    return bytes(buf)


def feature_firmware():
    buf = bytearray(64)
    buf[0] = 0x20
    buf[1:12] = b"Jun 15 2021"
    buf[12:20] = b"10:25:43"
    struct.pack_into("<I", buf, 24, HW_VERSION)
    struct.pack_into("<I", buf, 28, FW_VERSION)
    struct.pack_into("<H", buf, 44, UPDATE_VERSION)
    return bytes(buf)


def feature_calibration():
    # Gyro: the driver scales raw by (speed_plus + speed_minus) * 1024 over
    # |plus - bias| + |minus - bias| per axis, with no bias offset. 1080 * 1024
    # / 17280 = 64, so raw 16 reads 1024 = 1 deg/s.
    # Accel: bias = plus - (plus - minus) / 2 and scale 2 * 8192 / (plus - minus),
    # so plus 8192, minus -8192 gives bias 0 and raw 8192 = 1 g.
    gyro = [0, 0, 0, 8640, -8640, 8640, -8640, 8640, -8640, 540, 540]
    accel = [8192, -8192, 8192, -8192, 8192, -8192]
    buf = bytearray(41)
    buf[0] = 0x05
    struct.pack_into("<17h", buf, 1, *gyro, *accel)
    return bytes(buf)


FEATURES = {0x05: feature_calibration(), 0x09: feature_pairing(), 0x20: feature_firmware()}

BUTTONS = {
    "square": (0, 0x10), "cross": (0, 0x20), "circle": (0, 0x40), "triangle": (0, 0x80),
    "l1": (1, 0x01), "r1": (1, 0x02), "create": (1, 0x10), "options": (1, 0x20),
    "l3": (1, 0x40), "r3": (1, 0x80),
    "ps": (2, 0x01), "touchpad": (2, 0x02), "mute": (2, 0x04),
}
DPAD = ("up", "down", "left", "right")
# Hat nibble: 0 up, clockwise in eighths, 8 released.
HAT = {
    (True, False, False, False): 0, (True, False, False, True): 1,
    (False, False, False, True): 2, (False, True, False, True): 3,
    (False, True, False, False): 4, (False, True, True, False): 5,
    (False, False, True, False): 6, (True, False, True, False): 7,
}
TRIGGER_EFFECT = {0x21: 1, 0x25: 2, 0x26: 3}

# The Xbox Wireless Controller's Bluetooth layout: both sticks as 16 bits an
# axis, the triggers as 10 on brake and accelerator, the hat, then fifteen
# buttons of which the pad uses eleven.
XBOX_DESCRIPTOR = bytes([
    0x05, 0x01, 0x09, 0x05,  # Usage Page (Generic Desktop), Usage (Gamepad)
    0xA1, 0x01,              # Collection (Application)
    0x85, 0x01,              #   Report ID (1)
    0x09, 0x01, 0xA1, 0x00,  #   Pointer, Collection (Physical)
    0x09, 0x30, 0x09, 0x31,  #     X, Y
    0x15, 0x00, 0x27, 0xFF, 0xFF, 0x00, 0x00, 0x95, 0x02, 0x75, 0x10, 0x81, 0x02,
    0xC0,
    0x09, 0x01, 0xA1, 0x00,
    0x09, 0x32, 0x09, 0x35,  #     Z, Rz
    0x15, 0x00, 0x27, 0xFF, 0xFF, 0x00, 0x00, 0x95, 0x02, 0x75, 0x10, 0x81, 0x02,
    0xC0,
    0x05, 0x02, 0x09, 0xC5,  #   Simulation Controls, Brake
    0x15, 0x00, 0x26, 0xFF, 0x03, 0x95, 0x01, 0x75, 0x0A, 0x81, 0x02,
    0x15, 0x00, 0x25, 0x00, 0x75, 0x06, 0x95, 0x01, 0x81, 0x03,
    0x05, 0x02, 0x09, 0xC4,  #   Accelerator
    0x15, 0x00, 0x26, 0xFF, 0x03, 0x95, 0x01, 0x75, 0x0A, 0x81, 0x02,
    0x15, 0x00, 0x25, 0x00, 0x75, 0x06, 0x95, 0x01, 0x81, 0x03,
    0x05, 0x01, 0x09, 0x39,  #   Hat switch, 1..8 with 0 released
    0x15, 0x01, 0x25, 0x08, 0x35, 0x00, 0x46, 0x3B, 0x01, 0x66, 0x14, 0x00,
    0x75, 0x04, 0x95, 0x01, 0x81, 0x42,
    0x75, 0x04, 0x95, 0x01, 0x15, 0x00, 0x25, 0x00, 0x35, 0x00, 0x45, 0x00, 0x65, 0x00, 0x81, 0x03,
    0x05, 0x09, 0x19, 0x01, 0x29, 0x0F,  # Buttons 1..15
    0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x0F, 0x81, 0x02,
    0x15, 0x00, 0x25, 0x00, 0x75, 0x01, 0x95, 0x01, 0x81, 0x03,
    0x06, 0x00, 0xFF, 0x09, 0x01,        # The rumble report, 8 bytes
    0x85, 0x03, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x08, 0x91, 0x02,
    0xC0,
])

# Button page usage less one, as bits of the report's last two bytes.
XBOX_BUTTONS = {"a": 0, "b": 1, "x": 3, "y": 4, "lb": 6, "rb": 7, "view": 10, "menu": 11, "xbox": 12, "ls": 13, "rs": 14}


def clamp(v, lo, hi):
    return max(lo, min(hi, v))


def axis_byte(v):
    return clamp(int(round((clamp(v, -1.0, 1.0) + 1.0) * 127.5)), 0, 255)


def s16(v):
    return clamp(int(round(v)), -32768, 32767)


class Pad:
    """What every pad has: two sticks, two triggers, buttons and a hat."""

    buttons_known = {}

    def __init__(self):
        self.lock = threading.Lock()
        self.rest()

    def rest(self):
        self.sticks = {"l": [0.0, 0.0], "r": [0.0, 0.0]}
        self.triggers = {"l": 0.0, "r": 0.0}
        self.buttons = set()
        self.sweep = None

    def command(self, line):
        words = line.split()
        if not words:
            return True
        op, args = words[0], words[1:]
        if op == "quit":
            return False
        if op == "rest":
            self.rest()
        elif op == "stick" and len(args) == 3 and args[0] in self.sticks:
            if args[0] == "l":
                self.sweep = None
            self.sticks[args[0]] = [float(args[1]), float(args[2])]
        elif op == "trigger" and len(args) == 2 and args[0] in self.triggers:
            self.triggers[args[0]] = clamp(float(args[1]), 0.0, 1.0)
        elif op in ("press", "release") and len(args) == 1:
            name, down = args[0], op == "press"
            if name in self.trigger_buttons:
                self.triggers[self.trigger_buttons[name]] = 1.0 if down else 0.0
            elif name in self.buttons_known or name in DPAD:
                (self.buttons.add if down else self.buttons.discard)(name)
            else:
                raise ValueError(f"unknown button {name}")
        elif op == "sweep" and len(args) == 1:
            now = time.monotonic()
            self.sweep = (now, now + float(args[0]))
        elif not self.own_command(op, args):
            raise ValueError(f"bad command {line!r}")
        return True

    def own_command(self, op, args):
        return False

    def swept(self):
        if self.sweep is None:
            return
        now = time.monotonic()
        start, end = self.sweep
        if now >= end:
            self.sweep = None
            self.sticks["l"] = [0.0, 0.0]
        else:
            a = 2.0 * math.pi * (now - start)
            self.sticks["l"] = [math.cos(a), math.sin(a)]

    def hat(self):
        return HAT.get(tuple(d in self.buttons for d in DPAD))

    def output(self, data):
        pass

    def find_hid(self):
        for dev in glob.glob(f"/sys/bus/hid/devices/{self.bus:04X}:{self.vendor:04X}:{self.product:04X}.*"):
            try:
                with open(os.path.join(dev, "uevent")) as f:
                    if f"HID_PHYS={self.phys}\n" in f.read():
                        return os.path.realpath(dev)
            except OSError:
                continue
        return None


class DualSense(Pad):
    name = b"Sony Interactive Entertainment DualSense Wireless Controller"
    phys = "usb-uhid-dualsense/input3"
    bus, vendor, product = BUS_USB, 0x054C, 0x0CE6
    descriptor = DESCRIPTOR
    features = FEATURES
    drivers = ("playstation",)
    buttons_known = BUTTONS
    trigger_buttons = {"l2": "l", "r2": "r"}

    def __init__(self):
        self.battery = (100, False)
        self.left_effect = 0
        self.right_effect = 0
        self.seq = 0
        self.touch_id = 0
        super().__init__()

    def rest(self):
        super().rest()
        self.touches = [None, None]
        self.gyro = (0.0, 0.0, 0.0)
        self.accel = (0.0, 1.0, 0.0)

    def own_command(self, op, args):
        if op == "touch" and len(args) == 3 and args[0] in ("0", "1"):
            slot = int(args[0])
            if self.touches[slot] is None:
                self.touches[slot] = [self.touch_id, 0.0, 0.0]
                self.touch_id = (self.touch_id + 1) & 0x7F
            self.touches[slot][1:] = [float(args[1]), float(args[2])]
        elif op == "lift" and len(args) == 1 and args[0] in ("0", "1"):
            self.touches[int(args[0])] = None
        elif op == "gyro" and len(args) == 3:
            self.gyro = tuple(float(a) for a in args)
        elif op == "accel" and len(args) == 3:
            self.accel = tuple(float(a) for a in args)
        elif op == "battery" and len(args) == 2:
            self.battery = (clamp(int(args[0]), 0, 100), args[1] == "1")
        else:
            return False
        return True

    def output(self, data):
        if len(data) < 33 or data[0] != 0x02:
            return
        common = data[1:]
        if common[0] & 0x04:
            self.right_effect = TRIGGER_EFFECT.get(common[10], 0)
        if common[0] & 0x08:
            self.left_effect = TRIGGER_EFFECT.get(common[21], 0)

    def report(self):
        self.swept()
        r = bytearray(64)
        r[0] = 0x01
        p = memoryview(r)[1:]
        p[0], p[1] = axis_byte(self.sticks["l"][0]), axis_byte(self.sticks["l"][1])
        p[2], p[3] = axis_byte(self.sticks["r"][0]), axis_byte(self.sticks["r"][1])
        p[4] = clamp(int(round(self.triggers["l"] * 255)), 0, 255)
        p[5] = clamp(int(round(self.triggers["r"] * 255)), 0, 255)
        p[6] = self.seq
        self.seq = (self.seq + 1) & 0xFF

        buttons = [0, 0, 0, 0]
        hat = self.hat()
        buttons[0] = 8 if hat is None else hat
        for name in self.buttons:
            if name in BUTTONS:
                i, mask = BUTTONS[name]
                buttons[i] |= mask
        if p[4]:
            buttons[1] |= 0x04
        if p[5]:
            buttons[1] |= 0x08
        p[7:11] = bytes(buttons)

        # Calibration above makes gyro 16 raw per deg/s and accel 8192 raw per g.
        struct.pack_into("<3h", p, 15, *(s16(v * 16) for v in self.gyro))
        struct.pack_into("<3h", p, 21, *(s16(v * 8192) for v in self.accel))
        # Sensor clock ticks in 1/3 us.
        struct.pack_into("<I", p, 27, (time.monotonic_ns() * 3 // 1000) & 0xFFFFFFFF)

        for slot, touch in enumerate(self.touches):
            off = 32 + slot * 4
            if touch is None:
                p[off] = 0x80
                continue
            tid, tx, ty = touch
            x = clamp(int(round(tx * 1919)), 0, 1919)
            y = clamp(int(round(ty * 1079)), 0, 1079)
            p[off] = tid
            p[off + 1] = x & 0xFF
            p[off + 2] = (x >> 8) | ((y & 0x0F) << 4)
            p[off + 3] = y >> 4

        p[47] = (self.left_effect << 4) | self.right_effect

        pct, charging = self.battery
        # The driver reads capacity as nibble * 10 + 5, capped at 100.
        p[52] = (int(charging) << 4) | clamp(int((pct - 5) / 10 + 0.5), 0, 10)
        return bytes(r)

    def decode(self, data):
        if len(data) < 48 or data[0] != 0x02:
            return {}
        c = data[1:48]
        return dict(
            valid_flag0=c[0], valid_flag1=c[1], valid_flag2=c[38],
            motor_right=c[2], motor_left=c[3], mute_button_led=c[8],
            right_trigger=list(c[10:21]), left_trigger=list(c[21:32]),
            lightbar=[c[44], c[45], c[46]], player_leds=c[43],
            led_brightness=c[42], lightbar_setup=c[41],
        )

    def nodes(self, hid):
        hidraw = glob.glob(os.path.join(hid, "hidraw", "hidraw*"))
        events = sorted(glob.glob(os.path.join(hid, "input", "input*", "event*")),
                        key=lambda e: int(e.rsplit("event", 1)[1]))
        leds = sorted(glob.glob(os.path.join(hid, "leds", "*")))
        supply = glob.glob(os.path.join(hid, "power_supply", "ps-controller-battery-*"))
        players = [l for l in leds if ":white:player-" in l]
        rgb = [l for l in leds if l.endswith(":rgb:indicator")]
        if not (hidraw and len(events) >= 3 and supply and len(players) == 5 and rgb):
            return None
        return {
            "hidraw": "/dev/" + os.path.basename(hidraw[0]),
            "events": ["/dev/input/" + os.path.basename(e) for e in events],
            "leds": ["/sys/class/leds/" + os.path.basename(l) for l in leds],
            "supply": os.path.basename(supply[0]),
        }


class Xbox(Pad):
    name = b"Xbox Wireless Controller"
    phys = "bt-uhid-xbox"
    bus, vendor, product = BUS_BLUETOOTH, 0x045E, 0x0B13
    descriptor = XBOX_DESCRIPTOR
    features = {}
    drivers = ("microsoft", "hid-generic")
    buttons_known = XBOX_BUTTONS
    trigger_buttons = {"lt": "l", "rt": "r"}

    def report(self):
        self.swept()
        axis = lambda v: clamp(int(round((clamp(v, -1.0, 1.0) + 1.0) * 32767.5)), 0, 65535)
        pull = lambda v: clamp(int(round(v * 1023)), 0, 1023)
        hat = self.hat()
        bits = sum(1 << XBOX_BUTTONS[name] for name in self.buttons if name in XBOX_BUTTONS)
        return struct.pack(
            "<B4H2HBH", 0x01,
            axis(self.sticks["l"][0]), axis(self.sticks["l"][1]), axis(self.sticks["r"][0]), axis(self.sticks["r"][1]),
            pull(self.triggers["l"]), pull(self.triggers["r"]),
            0 if hat is None else hat + 1, bits,
        )

    def decode(self, data):
        # Enable bits, then the two trigger motors and the two grip motors, 0..100.
        if len(data) < 6 or data[0] != 0x03:
            return {}
        return dict(enable=data[1], trigger_left=data[2], trigger_right=data[3], motor_left=data[4], motor_right=data[5])

    def nodes(self, hid):
        hidraw = glob.glob(os.path.join(hid, "hidraw", "hidraw*"))
        events = sorted(glob.glob(os.path.join(hid, "input", "input*", "event*")))
        if not (hidraw and events):
            return None
        return {
            "hidraw": "/dev/" + os.path.basename(hidraw[0]),
            "events": ["/dev/input/" + os.path.basename(e) for e in events],
            "leds": [],
            "driver": os.path.basename(os.path.realpath(os.path.join(hid, "driver"))),
        }


PADS = {"dualsense": DualSense, "xbox": Xbox}


def decode_output(pad, data, rtype):
    entry = {"t": time.monotonic(), "rtype": rtype, "size": len(data),
             "report_id": data[0] if data else None, "raw": data.hex()}
    entry.update(pad.decode(data))
    return entry


def write_event(fd, payload):
    os.write(fd, payload.ljust(EVENT_SIZE, b"\0"))


def create(fd, pad):
    head = struct.pack(
        "<I128s64s64sHHIIII", UHID_CREATE2, pad.name, pad.phys.encode(), MAC.encode(),
        len(pad.descriptor), pad.bus, pad.vendor, pad.product, 0x0100, 0,
    )
    write_event(fd, head + pad.descriptor)


def nodes(pad, hid):
    if os.path.basename(os.path.realpath(os.path.join(hid, "driver"))) not in pad.drivers:
        return None
    dev = pad.nodes(hid)
    if dev is None or not all(os.path.exists(n) for n in [dev["hidraw"], *dev["events"]]):
        return None
    return dev


def publish(pad, status_path, stop):
    deadline = time.monotonic() + 15
    dev = None
    while dev is None and time.monotonic() < deadline and not stop.is_set():
        hid = pad.find_hid()
        dev = nodes(pad, hid) if hid else None
        if dev is None:
            time.sleep(0.05)
    if dev is None:
        status = {"ok": False, "error": f"{' or '.join(pad.drivers)} did not bind within 15s"}
    else:
        # udev applies its own modes on add; settle first so ours stick.
        try:
            subprocess.run(["udevadm", "settle", "--timeout=5"], check=False)
        except OSError:
            pass
        os.chmod(dev["hidraw"], 0o666)
        for led in dev["leds"]:
            for attr in ("brightness", "multi_intensity"):
                path = os.path.join(led, attr)
                if os.path.exists(path):
                    os.chmod(path, 0o666)
        status = {"ok": True, **dev}
    tmp = status_path + ".tmp"
    with open(tmp, "w") as f:
        json.dump(status, f)
        f.write("\n")
    os.chmod(tmp, 0o644)
    os.replace(tmp, status_path)
    if not status["ok"]:
        print(status["error"], file=sys.stderr)
        stop.set()
        os.kill(os.getpid(), signal.SIGTERM)


class Control:
    def __init__(self, path):
        self.path = path
        if not os.path.exists(path):
            os.mkfifo(path)
        os.chmod(path, 0o666)
        self.buf = b""
        self.open()

    def open(self):
        self.fd = os.open(self.path, os.O_RDONLY | os.O_NONBLOCK)
        # A writer of our own keeps the reader from seeing EOF between clients.
        self.keep = os.open(self.path, os.O_WRONLY | os.O_NONBLOCK)

    def reopen(self):
        os.close(self.fd)
        os.close(self.keep)
        self.open()

    def lines(self):
        try:
            chunk = os.read(self.fd, 4096)
        except BlockingIOError:
            return []
        if not chunk:
            self.reopen()
            return []
        self.buf += chunk
        *done, self.buf = self.buf.split(b"\n")
        return [l.decode(errors="replace").strip() for l in done]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--pad", choices=sorted(PADS), default="dualsense")
    ap.add_argument("--control", required=True)
    ap.add_argument("--log", required=True)
    ap.add_argument("--status", required=True)
    ap.add_argument("--rate", type=float, default=250.0)
    args = ap.parse_args()

    stop = threading.Event()

    def on_term(*_):
        raise SystemExit(1 if stop.is_set() else 0)

    signal.signal(signal.SIGTERM, on_term)
    signal.signal(signal.SIGINT, on_term)

    pad = PADS[args.pad]()
    control = Control(args.control)
    log = open(args.log, "a", buffering=1)
    os.chmod(args.log, 0o644)
    uhid = os.open("/dev/uhid", os.O_RDWR | os.O_CLOEXEC)
    create(uhid, pad)
    threading.Thread(target=publish, args=(pad, args.status, stop), daemon=True).start()

    period = 1.0 / args.rate
    next_tick = time.monotonic()
    try:
        while True:
            timeout = max(0.0, next_tick - time.monotonic())
            ready, _, _ = select.select([uhid, control.fd], [], [], timeout)
            if uhid in ready:
                ev = os.read(uhid, EVENT_SIZE)
                kind = struct.unpack_from("<I", ev)[0]
                if kind == UHID_GET_REPORT:
                    rid, rnum, rtype = struct.unpack_from("<IBB", ev, 4)
                    data = pad.features.get(rnum)
                    # EIO for a report the pad does not have.
                    err, data = (0, data) if data else (5, b"")
                    write_event(uhid, struct.pack("<IIHH", UHID_GET_REPORT_REPLY,
                                                  rid, err, len(data)) + data)
                elif kind == UHID_SET_REPORT:
                    rid, rnum, rtype, size = struct.unpack_from("<IBBH", ev, 4)
                    data = ev[12:12 + size]
                    log.write(json.dumps({**decode_output(pad, data, rtype), "set_report": rnum}) + "\n")
                    pad.output(data)
                    write_event(uhid, struct.pack("<IIH", UHID_SET_REPORT_REPLY, rid, 0))
                elif kind == UHID_OUTPUT:
                    size, rtype = struct.unpack_from("<HB", ev, 4 + DATA_MAX)
                    data = ev[4:4 + size]
                    log.write(json.dumps(decode_output(pad, data, rtype)) + "\n")
                    pad.output(data)
            if control.fd in ready:
                for line in control.lines():
                    try:
                        if not pad.command(line):
                            return 0
                    except ValueError as e:
                        print(f"uhid-pad: {e}", file=sys.stderr)
            now = time.monotonic()
            if now >= next_tick:
                report = pad.report()
                write_event(uhid, struct.pack("<IH", UHID_INPUT2, len(report)) + report)
                next_tick += period
                if now - next_tick > 0.1:
                    next_tick = now + period
    finally:
        stop.set()
        write_event(uhid, struct.pack("<I", UHID_DESTROY))
        os.close(uhid)
        log.close()


if __name__ == "__main__":
    sys.exit(main())
