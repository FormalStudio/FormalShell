#!/usr/bin/python3
# A stand-in for a game, on SDL2 through ctypes: a fullscreen window at a
# display mode of its own choosing (or a small borderless one, for a toast),
# drawing every refresh and printing what it is given as JSON lines.
#   testgame.py --driver x11 --mode 640x480 --class steam_app_480 --seconds 20
#   testgame.py --driver x11 --toast --class steam --title notificationtoasts_1_desktop
import argparse, ctypes, json, os, struct, sys, time

p = argparse.ArgumentParser()
p.add_argument("--driver", default="x11")
p.add_argument("--mode", default="")
p.add_argument("--desktop", action="store_true")
p.add_argument("--toast", action="store_true")
p.add_argument("--class", dest="cls", default="steam_app_480")
p.add_argument("--title", default="Test Game")
p.add_argument("--seconds", type=float, default=20)
p.add_argument("--novsync", action="store_true")
a = p.parse_args()

os.environ["SDL_VIDEODRIVER"] = a.driver
os.environ["SDL_VIDEO_X11_WMCLASS"] = a.cls
os.environ["SDL_VIDEO_WAYLAND_WMCLASS"] = a.cls
os.environ["SDL_APP_ID"] = a.cls
os.environ["SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS"] = "0"

def say(**kw):
    print(json.dumps(kw), flush=True)

sdl = ctypes.CDLL("libSDL2-2.0.so.0")
sdl.SDL_CreateWindow.restype = ctypes.c_void_p
sdl.SDL_CreateWindow.argtypes = [ctypes.c_char_p] + [ctypes.c_int] * 4 + [ctypes.c_uint32]
sdl.SDL_CreateRenderer.restype = ctypes.c_void_p
sdl.SDL_CreateRenderer.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_uint32]
sdl.SDL_GetError.restype = ctypes.c_char_p
sdl.SDL_GetCurrentVideoDriver.restype = ctypes.c_char_p
for f in ("SDL_SetRenderDrawColor", "SDL_RenderClear", "SDL_RenderFillRect", "SDL_RenderPresent",
          "SDL_GetWindowSize", "SDL_GetRendererOutputSize", "SDL_GetWindowFlags"):
    getattr(sdl, f).argtypes = None
vp = ctypes.c_void_p

class Mode(ctypes.Structure):
    _fields_ = [("format", ctypes.c_uint32), ("w", ctypes.c_int), ("h", ctypes.c_int),
                ("refresh", ctypes.c_int), ("data", ctypes.c_void_p)]

class Rect(ctypes.Structure):
    _fields_ = [("x", ctypes.c_int), ("y", ctypes.c_int), ("w", ctypes.c_int), ("h", ctypes.c_int)]

if sdl.SDL_Init(0x20) != 0:
    say(error="init", why=sdl.SDL_GetError().decode()); sys.exit(1)
desk = Mode(); sdl.SDL_GetDesktopDisplayMode(0, ctypes.byref(desk))
modes = []
for i in range(sdl.SDL_GetNumDisplayModes(0)):
    m = Mode(); sdl.SDL_GetDisplayMode(0, i, ctypes.byref(m)); modes.append("%dx%d@%d" % (m.w, m.h, m.refresh))
say(driver=sdl.SDL_GetCurrentVideoDriver().decode(), desktop="%dx%d@%d" % (desk.w, desk.h, desk.refresh),
    modes=sorted(set(modes), key=modes.index)[:24], displays=sdl.SDL_GetNumVideoDisplays())

CENTER = 0x2FFF0000
if a.toast:
    w, h, flags = 360, 120, 0x4 | 0x10
elif a.mode:
    w, h = (int(v) for v in a.mode.split("x")); flags = 0x4 | 0x1
else:
    w, h, flags = desk.w, desk.h, 0x4 | 0x1001
win = sdl.SDL_CreateWindow(a.title.encode(), CENTER, CENTER, w, h, flags)
if not win:
    say(error="window", why=sdl.SDL_GetError().decode()); sys.exit(1)
ren = sdl.SDL_CreateRenderer(vp(win), -1, 0x2 | (0 if a.novsync else 0x4))
if not ren:
    say(error="renderer", why=sdl.SDL_GetError().decode()); sys.exit(1)

def sizes():
    ww, wh, rw, rh = (ctypes.c_int() for _ in range(4))
    sdl.SDL_GetWindowSize(vp(win), ctypes.byref(ww), ctypes.byref(wh))
    sdl.SDL_GetRendererOutputSize(vp(ren), ctypes.byref(rw), ctypes.byref(rh))
    cur = Mode(); sdl.SDL_GetCurrentDisplayMode(0, ctypes.byref(cur))
    return {"window": [ww.value, wh.value], "drawable": [rw.value, rh.value],
            "mode": "%dx%d@%d" % (cur.w, cur.h, cur.refresh), "flags": hex(sdl.SDL_GetWindowFlags(vp(win)))}

def fill(r, g, b, x, y, fw, fh):
    sdl.SDL_SetRenderDrawColor(vp(ren), r, g, b, 255)
    rect = Rect(x, y, fw, fh); sdl.SDL_RenderFillRect(vp(ren), ctypes.byref(rect))

ev = ctypes.create_string_buffer(64)
start = time.monotonic(); last = start; frames = 0; total = 0; worst = 0.0; prev = start
last_size = None; motion = None
while time.monotonic() - start < a.seconds:
    while sdl.SDL_PollEvent(ev):
        kind = struct.unpack_from("I", ev, 0)[0]
        if kind == 0x100:
            say(event="quit"); sdl.SDL_Quit(); sys.exit(0)
        elif kind == 0x400:
            motion = struct.unpack_from("ii", ev, 20)
        elif kind == 0x401:
            say(event="button", at=struct.unpack_from("ii", ev, 20))
        elif kind == 0x300:
            say(event="key", scancode=struct.unpack_from("i", ev, 16)[0], mod=struct.unpack_from("H", ev, 24)[0])
        elif kind == 0x200:
            say(event="window", id=struct.unpack_from("B", ev, 12)[0], data=struct.unpack_from("ii", ev, 16))
    s = sizes()
    if s != last_size:
        say(event="size", **s); last_size = s
    dw, dh = s["drawable"]
    if a.toast:
        sdl.SDL_SetRenderDrawColor(vp(ren), 30, 60, 110, 255); sdl.SDL_RenderClear(vp(ren))
        fill(240, 240, 240, 12, 12, 96, 96)
    else:
        sdl.SDL_SetRenderDrawColor(vp(ren), 16, 16, 24, 255); sdl.SDL_RenderClear(vp(ren))
        q = max(dw // 16, 8)
        fill(255, 0, 0, 0, 0, q, q); fill(0, 255, 0, dw - q, 0, q, q)
        fill(0, 0, 255, 0, dh - q, q, q); fill(255, 255, 0, dw - q, dh - q, q, q)
        fill(255, 255, 255, dw // 2 - 1, 0, 2, dh); fill(255, 255, 255, 0, dh // 2 - 1, dw, 2)
        x = int((time.monotonic() - start) * dw / 2) % dw
        fill(255, 0, 255, x, dh // 4, max(dw // 64, 4), dh // 2)
    sdl.SDL_RenderPresent(vp(ren))
    now = time.monotonic(); worst = max(worst, now - prev); prev = now
    frames += 1; total += 1
    if now - last >= 1:
        say(fps=round(frames / (now - last), 1), worst_ms=round(worst * 1000, 1), motion=motion)
        frames = 0; worst = 0.0; last = now
say(event="done", frames=total, seconds=round(time.monotonic() - start, 1))
sdl.SDL_Quit()
