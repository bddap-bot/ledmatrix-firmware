#!/usr/bin/env python3
"""Plays the calibration sequence on the LED Matrix while a camera films it.

calibrate_analyze.py turns the video into the panel's light against PWM duty, a
replacement code-to-duty table and a per-LED uniformity map. The sequence lives here so
the analysis reads the same schedule the panel showed.
"""

import argparse
import json
import math
import os
import sys
import time
from pathlib import Path
from typing import NamedTuple

import animate
from animate import HEIGHT, MAX_CODE, WIDTH

VECTORS = json.loads((Path(__file__).resolve().parent.parent / "web" / "vectors.json").read_text())
PWM = VECTORS["pwm"]
SET_BRIGHTNESS = 0x01
BOOT_BRIGHTNESS = 51
STATE_SECONDS = 0.4
BRIGHTNESSES = (255, 128, 64, 32, 16, 8, 4, 2, 1)
LATTICE_BRIGHTNESSES = (64, 32, 16, 8, 4)
LATTICE_PITCH = 4
DARK_DUTIES = 12
DUTY_STEP = 1.15
WINDOW = ((2.5, 6.5), (7.5, 25.5))


class State(NamedTuple):
    name: str
    codes: tuple
    brightness: int
    seconds: float


def window_leds():
    """The LEDs inside the window the analysis reads: far enough from the panel's edges that
    the blur carries no edge into it, and a whole number of repeats of every reference
    pattern, so each lights exactly its share."""
    (x0, x1), (y0, y1) = WINDOW
    return [(x, y) for y in range(HEIGHT) for x in range(WIDTH) if x0 < x < x1 and y0 < y < y1]


def pattern(lit):
    return tuple(MAX_CODE if lit(x, y) else 0 for y in range(HEIGHT) for x in range(WIDTH))


def uniform(code):
    return (code,) * (WIDTH * HEIGHT)


DARK = uniform(0)
FULL = uniform(MAX_CODE)
HALF = pattern(lambda x, y: (x + y) % 2 == 0)
QUARTER = pattern(lambda x, y: x % 2 == 0 and y % 2 == 0)
THREE_QUARTERS = pattern(lambda x, y: not (x % 2 == 0 and y % 2 == 0))
MARKER = pattern(lambda x, y: y < 4 or (x < 3 and y < HEIGHT // 2))

REFERENCES = {"full": (FULL, 1.0), "three_quarters": (THREE_QUARTERS, 0.75),
              "half": (HALF, 0.5), "quarter": (QUARTER, 0.25)}


def sampled_duties():
    """Every duty up to DARK_DUTIES, where a step is the largest share of the light, then
    reachable duties about DUTY_STEP apart up to the last one below full."""
    reachable = sorted(set(PWM) - {0, PWM[MAX_CODE]})
    duties = [d for d in reachable if d <= DARK_DUTIES]
    while True:
        later = [d for d in reachable if d >= math.ceil(duties[-1] * DUTY_STEP)]
        if not later:
            return duties
        duties.append(later[0])


CODE_FOR = {d: PWM.index(d) for d in sampled_duties()}


def lattice(i, j):
    return pattern(lambda x, y: x % LATTICE_PITCH == i and y % LATTICE_PITCH == j)


AIM = State("aim", HALF, 4, 0.0)


def sync(lead):
    return [State("dark", DARK, 255, lead), State("sync", FULL, 255, 1.0), State("dark", DARK, 255, 1.0)]


def schedule():
    """`dark`, `sync`, `marker`, then per brightness the references (`full` is every LED at
    the top code; the others light 3/4, 1/2 and 1/4 of the LEDs in patterns that repeat every
    2 LEDs) and `duty:<d>` for each sampled duty, then `lattice:<i>,<j>` (LEDs with
    x % 4 == i and y % 4 == j), then the closing sync."""
    states = sync(2.0) + [State("marker", MARKER, 64, 1.5)]
    for b in BRIGHTNESSES:
        states += [State(name, codes, b, STATE_SECONDS) for name, (codes, _) in REFERENCES.items()]
        states += [State(f"duty:{d}", uniform(c), b, STATE_SECONDS) for d, c in sorted(CODE_FOR.items(), reverse=True)]
    for b in LATTICE_BRIGHTNESSES:
        states += [State(f"lattice:{i},{j}", lattice(i, j), b, STATE_SECONDS)
                   for j in range(LATTICE_PITCH) for i in range(LATTICE_PITCH)]
    return states + [State("dark", DARK, 255, 1.0)] + sync(1.0)[1:] + [State("dark", DARK, 255, 1.0)]


def show(fd, transport, state):
    data = transport.frame(bytes([SET_BRIGHTNESS, state.brightness]))
    while data:
        data = data[os.write(fd, data):]
    animate.send(fd, [c / MAX_CODE for c in state.codes], transport)


def options(argv=None):
    parser = argparse.ArgumentParser(description="Show the camera calibration sequence on the LED Matrix.")
    parser.add_argument("--serial", dest="transport", action="store_const", const=animate.SERIAL,
                        default=animate.MIDI, help="use the serial port instead of MIDI")
    parser.add_argument("--port", help="the MIDI (/dev/snd/midiC*D*) or, with --serial, serial device "
                        "(default: the first LED Matrix running this firmware)")
    return parser.parse_args(argv)


def main():
    args = options()
    fd = animate.connect(args.transport, args.port)
    if fd is None:
        sys.exit(f"no answer from {args.port or 'any LED Matrix (USB 32ac:0020)'}: is this firmware on it?")
    states = schedule()
    total = sum(s.seconds for s in states)
    try:
        show(fd, args.transport, AIM)
        input("The panel shows a dim checkerboard: blur it to an even glow, then lock exposure and focus.\n"
              f"Start recording, then press Enter. The sequence takes {total:.0f} s.")
        start = time.monotonic()
        at = 0.0
        for state in states:
            time.sleep(max(0.0, start + at - time.monotonic()))
            show(fd, args.transport, state)
            at += state.seconds
        time.sleep(max(0.0, start + at - time.monotonic()))
        print("Done: stop recording.")
    except KeyboardInterrupt:
        print("\nStopped: the video is incomplete.")
    finally:
        show(fd, args.transport, State("dark", DARK, BOOT_BRIGHTNESS, 0.0))


if __name__ == "__main__":
    main()
