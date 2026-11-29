#!/usr/bin/env python3
"""Slow greyscale animations for the LED Matrix, sent over its MIDI port (or its serial port)."""

import argparse
import errno
import math
import os
import random
import select
import signal
import sys
import time
import tty
from pathlib import Path
from typing import Callable, NamedTuple

WIDTH, HEIGHT = 9, 34
BITS = 8
MAX_CODE = (1 << BITS) - 1
GET_VERSION = 0x04
DRAW = 0x05
VERSION_REPLY = b"LM\x06\x00\x04"
USB_ID = ("32ac", "0020")
SYSEX_START, MANUFACTURER, SYSEX_END = 0xF0, 0x7D, 0xF7
FPS = 60
FADE = 4.0


def draw_command(codes):
    return bytes([DRAW, *codes])


def serial_frame(message):
    return b"LM" + len(message).to_bytes(2, "little") + message


def sysex(message):
    out = bytearray([SYSEX_START, MANUFACTURER])
    for at in range(0, len(message), 7):
        group = message[at : at + 7]
        out.append(sum((b >> 7) << j for j, b in enumerate(group)))
        out += bytes(b & 0x7F for b in group)
    out.append(SYSEX_END)
    return bytes(out)


def to_codes(lightness):
    return [round(min(max(v, 0.0), 1.0) * MAX_CODE) for v in lightness]


def smoothstep(a, b, x):
    x = min(max((x - a) / (b - a), 0.0), 1.0)
    return x * x * (3 - 2 * x)


SOFT = 0.6


def coverage(distance, soft=SOFT):
    return min(max(0.5 - distance / (2 * soft), 0.0), 1.0)


def segment_distance(px, py, ax, ay, bx, by):
    dx, dy = bx - ax, by - ay
    h = min(max(((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy), 0.0), 1.0)
    return math.hypot(px - ax - dx * h, py - ay - dy * h)


def hash01(*keys):
    return random.Random(repr(keys)).random()


def canvas():
    return [0.0] * (WIDTH * HEIGHT)


def paint(img, shade, box=(0, 0, WIDTH, HEIGHT)):
    """`shade(x, y)` returns (lightness, coverage) at a pixel centre; layers paint in order."""
    x0, y0, x1, y1 = box
    for y in range(max(int(y0), 0), min(math.ceil(y1), HEIGHT)):
        for x in range(max(int(x0), 0), min(math.ceil(x1), WIDTH)):
            value, alpha = shade(x, y)
            if alpha > 0:
                i = x + WIDTH * y
                img[i] += (value - img[i]) * alpha


def wind(t):
    return (
        0.55
        + 0.30 * math.sin(t * 2 * math.pi / 13.0)
        + 0.15 * math.sin(t * 2 * math.pi / 7.3 + 1.1)
        + 0.10 * math.sin(t * 2 * math.pi / 4.1 + 2.3)
    )


TREE_BASE = (4.0, 33.6)
TREE_HEIGHT = 15.0
CLUMPS = [
    (4.2, 4.0, 2.0),
    (2.2, 7.2, 2.1),
    (6.0, 7.0, 2.1),
    (4.1, 9.8, 2.2),
    (1.2, 11.4, 1.9),
    (7.1, 11.6, 1.9),
    (2.8, 14.6, 2.1),
    (5.6, 15.0, 2.1),
]
BRANCHES = [(0.55, 1.6, 11.6), (0.62, 6.6, 12.0), (0.75, 3.0, 14.0)]


GROUND = 32.5


def tree_shape(t, scale=(1.0, 1.0)):
    bend = 2.0 * (wind(t) - 0.3)
    bx, by = TREE_BASE

    def trunk_point(s):
        return bx + bend * s * s, by - TREE_HEIGHT * s

    def sway(y):
        lift = min(max((by - y) / TREE_HEIGHT, 0.0), 1.2)
        return bend * lift * lift - 0.3

    limbs = [(trunk_point(k / 8), trunk_point((k + 1) / 8), 1.15 - 0.6 * k / 8) for k in range(8)]
    limbs += [(trunk_point(s), (tx + sway(ty), ty), 0.45) for s, tx, ty in BRANCHES]
    clumps = [
        (cx + sway(cy) + 0.25 * math.sin(t * 2 * math.pi / (2.7 + 0.41 * k) + 1.7 * k), cy, r)
        for k, (cx, cy, r) in enumerate(CLUMPS)
    ]
    sx, sy = scale

    def at(x, y):
        return bx + (x - bx) * sx, by + (y - by) * sy

    return (
        [(at(*a), at(*b), w * sx) for a, b, w in limbs],
        [(*at(cx, cy), r * sx) for cx, cy, r in clumps],
    )


def wood_distance(x, y, limbs):
    return min(segment_distance(x, y, *a, *b) - w for a, b, w in limbs)


def wood_box(limbs, soft=SOFT):
    reach = max(w for _, _, w in limbs) + soft
    xs = [p[0] for a, b, _ in limbs for p in (a, b)]
    ys = [p[1] for a, b, _ in limbs for p in (a, b)]
    return min(xs) - reach, min(ys) - reach, max(xs) + reach, max(ys) + reach


def ground(img, value):
    paint(img, lambda x, y: (value, coverage(GROUND - y)), (0, GROUND - SOFT, WIDTH, HEIGHT))


def tree(t):
    img = canvas()
    limbs, clumps = tree_shape(t)
    ground(img, 0.16)
    paint(img, lambda x, y: (0.34, coverage(wood_distance(x, y, limbs))), wood_box(limbs))

    for k, (cx, cy, r) in enumerate(clumps):
        def clump(x, y, cx=cx, cy=cy, r=r, k=k):
            nx, ny = (x - cx) / r, (y - cy) / r
            rustle = 0.06 * math.sin(1.1 * x + 1.7 * y + k + t * 2 * math.pi / 3.3)
            light = max(0.0, 1.0 - math.hypot(nx + 0.3, ny + 0.45) / 1.8)
            return 0.40 + 0.5 * light + rustle, coverage(math.hypot(x - cx, y - cy) - r)

        paint(img, clump, (cx - r - SOFT, cy - r - SOFT, cx + r + SOFT, cy + r + SOFT))

    for k in range(int(t / 6.0) - 2, int(t / 6.0) + 1):
        born = k * 6.0 + 4.0 * hash01("leaf", k)
        age = t - born
        if not 0 <= age < 9 or hash01("skip", k) < 0.35:
            continue
        start_x = 1.5 + 5.0 * hash01("x", k)
        start_y = 7.0 + 8.0 * hash01("y", k)
        lx = start_x + 1.3 * age + 0.5 * math.sin(age * 1.4)
        ly = start_y + 1.6 * age - 0.06 * age * age + 0.4 * math.sin(age * 2.1)
        fade = smoothstep(0, 1.2, age) * (1 - smoothstep(7, 9, age))
        paint(img, lambda x, y: (0.85, fade * coverage(math.hypot(x - lx, y - ly) - 0.45)))
    return img


BULB = (4.0, 28.0, 4.4)
NECK = (2.75, 5.25, 19.0)
LIQUID_TOP = 25.0


def flask_distance(x, y):
    cx, cy, r = BULB
    left, right, top = NECK
    bulb = math.hypot(x - cx, y - cy) - r
    neck = max(left - x, x - right, top - y, y - cy)
    return min(bulb, neck)


def potion(t):
    img = canvas()
    cx, cy, _ = BULB
    top = NECK[2]

    tilt = 0.18 * math.sin(t * 2 * math.pi / 6.5)
    swell = 0.25 * math.sin(t * 2 * math.pi / 9.0 + 0.7)

    def level(x):
        return LIQUID_TOP + swell + tilt * (x - cx)

    def liquid(x, y):
        inside = flask_distance(x, y) + 0.55
        depth = y - level(x)
        glow = 0.36 + 0.06 * math.sin(0.7 * y - t * 2 * math.pi / 5.0) + 0.22 * smoothstep(1.4, 0.2, depth)
        return glow, coverage(max(inside, -depth))

    paint(img, liquid)

    for k in range(int(t / 0.9) - 8, int(t / 0.9) + 1):
        born = k * 0.9 + 0.6 * hash01("bubble", k)
        speed = 1.2 + 0.9 * hash01("speed", k)
        start_x = cx + 2.6 * (hash01("x", k) - 0.5) * 2
        start_y = cy + 2.8
        age = t - born
        by = start_y - speed * age
        surface = level(start_x)
        if age < 0 or by < surface - 0.6:
            continue
        bx = start_x + 0.35 * math.sin(age * 2.2 + 6 * hash01("phase", k)) - (start_x - cx) * 0.12 * age
        radius = 0.42 + 0.14 * min(age, 3)
        alpha = smoothstep(0, 0.6, age) * smoothstep(surface - 0.6, surface + 0.5, by)
        paint(img, lambda x, y: (1.0, alpha * coverage(math.hypot(x - bx, y - by) - radius)))

    def glass(x, y):
        return 0.30, coverage(abs(flask_distance(x, y)) - 0.32)

    paint(img, glass)

    def lip(x, y):
        return 0.5, coverage(max(abs(x - cx) - 1.9, abs(y - top) - 0.5))

    paint(img, lip)

    for k in range(int(t / 2.3) - 6, int(t / 2.3) + 1):
        born = k * 2.3 + 1.0 * hash01("float", k)
        age = t - born
        life = 6.0 + 4.0 * hash01("life", k)
        if not 0 <= age < life:
            continue
        fy = top - 0.6 - 1.7 * age
        fx = cx + 0.8 * math.sin(age * 0.9 + 6 * hash01("sway", k)) + 0.3 * age * (hash01("lean", k) - 0.5)
        radius = 0.55 + 0.05 * age
        pop = 1 - smoothstep(life - 0.8, life, age)
        alpha = smoothstep(0, 1.0, age) * pop
        paint(img, lambda x, y: (0.8, alpha * coverage(math.hypot(x - fx, y - fy) - radius)))
    return img


CLOUD_EVERY = 9.0
CLOUD_JITTER = 4.0
SLOWEST_CLOUD = 0.16
CLOUD_MARGIN = 6.0
CLOUD_SOFT = 0.8
LEAF_SOFT = 0.9
SILHOUETTE_SCALE = (0.8, 0.6)


def clouds(t):
    crossing = (WIDTH + 2 * CLOUD_MARGIN) / SLOWEST_CLOUD
    for k in range(math.floor((t - crossing - CLOUD_JITTER) / CLOUD_EVERY), math.floor(t / CLOUD_EVERY) + 1):
        born = k * CLOUD_EVERY + CLOUD_JITTER * hash01("cloud", k)
        cx = -CLOUD_MARGIN + (SLOWEST_CLOUD + 0.12 * hash01("drift", k)) * (t - born)
        if not -CLOUD_MARGIN <= cx <= WIDTH + CLOUD_MARGIN:
            continue
        cy = 5.0 + 21.0 * hash01("height", k)
        half = 1.8 + 1.4 * hash01("width", k)
        count = 2 + round(hash01("puffs", k))
        puffs = [
            (
                cx + half * (((j + 0.5) / count + 0.2 * (hash01("px", k, j) - 0.5)) * 2 - 1) * 0.8,
                cy - 0.5 - 1.2 * hash01("py", k, j),
                0.9 + 1.0 * hash01("pr", k, j),
            )
            for j in range(count)
        ]
        bright = 0.8 + 0.2 * hash01("bright", k)

        def cloud(x, y, cx=cx, cy=cy, half=half, puffs=puffs, bright=bright):
            base = math.hypot(max(abs(x - cx) - half + 0.8, 0.0) / 0.8, (y - cy) / 0.8) * 0.8 - 0.8
            d = min([base] + [math.hypot(x - px, y - py) - r for px, py, r in puffs])
            return bright * (1.0 - 0.3 * smoothstep(cy - 2.0, cy + 0.8, y)), coverage(d, soft=CLOUD_SOFT)

        reach = CLOUD_SOFT
        box = (
            min([cx - half] + [px - r for px, _, r in puffs]) - reach,
            min([cy - 0.8] + [py - r for _, py, r in puffs]) - reach,
            max([cx + half] + [px + r for px, _, r in puffs]) + reach,
            max([cy + 0.8] + [py + r for _, py, r in puffs]) + reach,
        )
        yield cloud, box


def sky(t):
    img = canvas()
    paint(img, lambda x, y: (0.22 + 0.16 * smoothstep(0, GROUND, y), 1.0))
    for cloud, box in clouds(t):
        paint(img, cloud, box)
    return img


def silhouette(t):
    img = sky(t)
    limbs, clumps = tree_shape(t, SILHOUETTE_SCALE)
    ground(img, 0.0)
    paint(img, lambda x, y: (0.0, coverage(wood_distance(x, y, limbs))), wood_box(limbs))

    for k, (cx, cy, r) in enumerate(clumps):
        def leaves(x, y, cx=cx, cy=cy, r=r, k=k):
            gaps = math.sin(2.1 * x + 1.3 * y + k + t * 2 * math.pi / 11.0) * math.sin(1.7 * y - 1.1 * x + 2 * k)
            return 0.0, (1.0 - 0.7 * smoothstep(0.35, 1.0, gaps)) * coverage(math.hypot(x - cx, y - cy) - r, soft=LEAF_SOFT)

        paint(img, leaves, (cx - r - LEAF_SOFT, cy - r - LEAF_SOFT, cx + r + LEAF_SOFT, cy + r + LEAF_SOFT))
    return img


ANIMATIONS = {"tree": tree, "potion": potion, "silhouette": silhouette}


def show(every, rng, names=sorted(ANIMATIONS)):
    current, previous, switched = rng.choice(names), None, 0.0

    def at(t):
        nonlocal current, previous, switched
        if t - switched >= every and len(names) > 1:
            previous, current = current, rng.choice([n for n in names if n != current])
            switched = t
        img = ANIMATIONS[current](t)
        mix = smoothstep(0, min(FADE, every / 2), t - switched)
        if previous is not None and mix < 1:
            old = ANIMATIONS[previous](t)
            img = [a + (b - a) * mix for a, b in zip(old, img)]
        return img

    return at


def usb_ids(node):
    path = Path(os.path.realpath(node / "device"))
    for parent in (path, *path.parents):
        try:
            return tuple((parent / f).read_text().strip() for f in ("idVendor", "idProduct"))
        except OSError:
            continue
    return None


def find_ports(transport, sys_root="/sys"):
    nodes = sorted(Path(sys_root).glob(transport.sysfs))
    return [transport.dev_dir + n.name for n in nodes if usb_ids(n) == USB_ID]


def open_serial(path):
    fd = os.open(path, os.O_RDWR | os.O_NOCTTY)
    try:
        tty.setraw(fd)
        if speaks_this_firmware(fd):
            return fd
    except OSError:
        pass
    os.close(fd)
    return None


def open_midi(path):
    """The stock firmware has no MIDI interface, so finding one stands in for the version
    check. Write-only, so a program reading the port's input side does not make it busy."""
    return os.open(path, os.O_WRONLY)


class Transport(NamedTuple):
    sysfs: str
    dev_dir: str
    open: Callable
    frame: Callable
    denied: str


SERIAL = Transport("class/tty/ttyACM*", "/dev/", open_serial, serial_frame, "")
MIDI = Transport("class/sound/midiC*D*", "/dev/snd/", open_midi, sysex, "; --serial uses the serial port instead")


def speaks_this_firmware(fd, timeout=1.0):
    """The stock firmware has the same USB id but ignores this framing, so it never answers."""
    os.write(fd, serial_frame(bytes([GET_VERSION])))
    deadline = time.monotonic() + timeout
    reply = b""
    while True:
        at = reply.find(VERSION_REPLY)
        if at >= 0 and len(reply) >= at + len(VERSION_REPLY) + 5:
            return reply[at + len(VERSION_REPLY) + 4] == BITS
        left = deadline - time.monotonic()
        if left <= 0 or not select.select([fd], [], [], left)[0]:
            return False
        reply += os.read(fd, 256)


def connect(transport, port, retrying=False):
    """Retrying after a replug skips ports it may not open yet: udev sets their access a
    moment after the node appears."""
    for path in [port] if port else find_ports(transport):
        try:
            fd = transport.open(path)
        except OSError as e:
            if retrying or e.errno not in (errno.EACCES, errno.EPERM, errno.EBUSY):
                continue
            if e.errno == errno.EBUSY:
                sys.exit(f"{path} is busy: another program is sending to it{transport.denied}")
            sys.exit(f"cannot open {path}: see \"Without root on Linux\" in the README{transport.denied}")
        if fd is not None:
            return fd
    return None


def send(fd, lightness, transport):
    data = transport.frame(draw_command(to_codes(lightness)))
    while data:
        data = data[os.write(fd, data):]


def options(argv=None):
    parser = argparse.ArgumentParser(description="Play slow greyscale animations on the LED Matrix.")
    parser.add_argument("--every", type=float, default=60.0, metavar="SECONDS",
                        help="switch to another random animation this often (default 60)")
    parser.add_argument("--only", choices=sorted(ANIMATIONS), help="play only this animation")
    parser.add_argument("--serial", dest="transport", action="store_const", const=SERIAL, default=MIDI,
                        help="use the serial port instead of MIDI")
    parser.add_argument("--port", help="the MIDI (/dev/snd/midiC*D*) or, with --serial, serial device "
                        "(default: the first LED Matrix running this firmware)")
    args = parser.parse_args(argv)
    if args.every <= 0:
        parser.error("--every must be positive")
    return args


def main():
    args = options()
    transport = args.transport

    fd = connect(transport, args.port)
    if fd is None:
        sys.exit(f"no answer from {args.port or 'any LED Matrix (USB 32ac:0020)'}: is this firmware on it?")

    stop = []
    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, lambda *_: stop.append(sig))

    at = show(args.every, random.Random(), [args.only] if args.only else sorted(ANIMATIONS))
    start = time.monotonic()
    while not stop:
        t = time.monotonic() - start
        try:
            send(fd, at(t), transport)
        except OSError:
            os.close(fd)
            print("lost the LED Matrix; waiting for it to come back", file=sys.stderr)
            fd = None
            while fd is None and not stop:
                time.sleep(1)
                fd = connect(transport, args.port, retrying=True)
            continue
        time.sleep(max(0.0, start + (math.floor(t * FPS) + 1) / FPS - time.monotonic()))
    if fd is not None:
        send(fd, canvas(), transport)


if __name__ == "__main__":
    main()
