#!/usr/bin/env python3
"""Proves calibrate_analyze.py without hardware: films calibrate.py's sequence on a simulated
panel through a simulated camera, analyses the video, and checks the recovered curve.

It runs twice: on a panel whose light is neither linear in duty nor a power law, and on a
linear one. On both, the current steps are not proportional, every LED has its own gain,
and the camera has an unknown toe-and-shoulder tone curve, a black pedestal, stray light,
vignetting, a diffuser's texture, noise, H.264 compression, a tilted view and a clock that
drifts against the script's, with one LED planted 20 % dim. Exit status 0 means the
analysis found no problem with the video, every sampled duty's light came back within three
standard errors (or, for one too dark to read, under the bound reported for it), the
verdict on the linear assumption is right, and the LED-to-LED map is within MAP_TOLERANCE
rms of the planted gains with the planted LED the dimmest. Needs numpy, matplotlib and
ffmpeg.
"""

import argparse
import math
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np

import calibrate
import calibrate_analyze as analyze
from calibrate import HEIGHT, WIDTH

W, H = 960, 540
FPS = 30
LEAD = 3.0
DRIFT = 1.0004
SHUTTER = 1 / 60
DIM_LED = 5 + WIDTH * 20
MAP_TOLERANCE = 0.015


def nonlinear_panel(d):
    d = np.asarray(d, float)
    shape = lambda x: np.maximum(x - 0.35, 0) ** 1.06 * (1 - 0.3 * np.exp(-x / 7))
    return shape(d) / shape(255.0)


def linear_panel(d):
    return np.asarray(d, float) / 255


def current(b):
    return (b / 255) ** 0.93


def tone(x):
    return 16 + 235 * np.sqrt(1 - np.exp(-2.5 * x)) ** 1.15


class Camera:
    def __init__(self, panel, rng):
        self.panel = panel
        self.rng = rng
        self.gain = rng.normal(1, 0.04, WIDTH * HEIGHT)
        self.gain[DIM_LED] = 0.8
        angle = math.radians(90 + 4)
        rot = np.array([[math.cos(angle), -math.sin(angle)], [math.sin(angle), math.cos(angle)]])
        pitch = np.diag([12.5, 12.0])
        self.affine = rot @ pitch
        self.centre = np.array([W / 2 + 20, H / 2 - 10])
        self.persp = np.array([0.0004, -0.0002])
        self.blur = 0.95
        yy, xx = np.mgrid[0:H, 0:W]
        r2 = ((xx - W / 2) ** 2 + (yy - H / 2) ** 2) / (W / 2) ** 2
        self.vignette = 1 - 0.12 * r2
        tex = rng.normal(0, 1, (H, W))
        tex = np.real(np.fft.ifft2(np.fft.fft2(tex) * self.kernel(1.5)))
        self.texture = 1 + 0.03 * tex / tex.std()
        self.exposure = 0.12 / (0.5 * current(calibrate.AIM.brightness))
        self.ambient = 0.004
        self.cache = {}

    def positions(self, leds):
        c = leds - [(WIDTH - 1) / 2, (HEIGHT - 1) / 2]
        p = c @ self.affine.T
        w = 1 + c @ self.persp
        return self.centre + p / w[:, None]

    def kernel(self, sigma_px):
        fy = np.fft.fftfreq(H)[:, None]
        fx = np.fft.fftfreq(W)[None, :]
        return np.exp(-2 * math.pi ** 2 * sigma_px ** 2 * (fx ** 2 + fy ** 2))

    def light(self, state):
        key = (state.codes, state.brightness)
        if key not in self.cache:
            duty = np.array(calibrate.PWM)[np.array(state.codes)]
            flux = self.panel(duty) * current(state.brightness) * self.gain
            canvas = np.zeros((H, W))
            p = self.positions(analyze.LEDS)
            x0, y0 = np.floor(p[:, 0]).astype(int), np.floor(p[:, 1]).astype(int)
            fx, fy = p[:, 0] - x0, p[:, 1] - y0
            for dx, dy, w in ((0, 0, (1 - fx) * (1 - fy)), (1, 0, fx * (1 - fy)),
                              (0, 1, (1 - fx) * fy), (1, 1, fx * fy)):
                np.add.at(canvas, (y0 + dy, x0 + dx), flux * w)
            canvas = np.real(np.fft.ifft2(np.fft.fft2(canvas) * self.kernel(self.blur * 12.2)))
            self.cache = {k: v for k, v in list(self.cache.items())[-2:]}
            self.cache[key] = canvas * 12.2 ** 2
        return self.cache[key]

    def photograph(self, mix):
        light = sum(w * self.light(s) for s, w in mix)
        e = self.exposure * light * self.texture * self.vignette + self.ambient
        e = np.maximum(e, 0)
        e = e + self.rng.normal(0, 1, e.shape) * np.sqrt(0.0004 * e + 1e-6)
        return np.clip(np.round(tone(np.maximum(e, 0)) + self.rng.normal(0, 0.4, e.shape)), 0, 255).astype(np.uint8)


def film(camera, path):
    states = calibrate.schedule()
    starts = np.cumsum([0.0] + [s.seconds for s in states])
    end = LEAD + starts[-1] * DRIFT + 2.0
    tail = calibrate.State("dark", calibrate.DARK, 51, math.inf)
    timeline = [(-math.inf, calibrate.AIM)] + [(LEAD + a * DRIFT, s) for a, s in zip(starts, states)]
    timeline.append((LEAD + starts[-1] * DRIFT, tail))
    begins = np.array([t for t, _ in timeline])
    enc = subprocess.Popen(["ffmpeg", "-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s",
                            f"{W}x{H}", "-r", str(FPS), "-i", "-", "-c:v", "libx264", "-crf", "16",
                            "-pix_fmt", "yuv420p", str(path)], stdin=subprocess.PIPE)
    for n in range(int(end * FPS)):
        t0, t1 = n / FPS, n / FPS + SHUTTER
        i0 = np.searchsorted(begins, t0, side="right") - 1
        i1 = np.searchsorted(begins, t1, side="right") - 1
        if i0 == i1:
            mix = [(timeline[i0][1], 1.0)]
        else:
            cut = begins[i1]
            mix = [(timeline[i0][1], (cut - t0) / SHUTTER), (timeline[i1][1], (t1 - cut) / SHUTTER)]
        v = camera.photograph(mix)
        enc.stdin.write(np.repeat(v[:, :, None], 3, axis=2).tobytes())
    enc.stdin.close()
    if enc.wait():
        sys.exit("ffmpeg failed")


def check(camera, report):
    ok = not report["problems"]
    worst = 0.0
    for row in report["duties"]:
        truth = float(camera.panel(row["duty"]))
        if not row["measured"]:
            bound = row["below"]
            if bound is None or truth > bound:
                print(f"duty {row['duty']}: not measured, bound {bound}, true {truth:.5f}")
                ok = False
            continue
        err = math.log(row["light"] / truth)
        worst = max(worst, abs(err))
        if abs(err) > 3 * row["sigma_ln"]:
            print(f"duty {row['duty']}: measured {row['light']:.5f}, true {truth:.5f} "
                  f"({100 * err:+.2f} %, {err / row['sigma_ln']:+.1f} sigma)")
            ok = False
    x = analyze.LEDS[:, 0] - (WIDTH - 1) / 2
    y = analyze.LEDS[:, 1] - (HEIGHT - 1) / 2
    basis = np.c_[np.ones_like(x), x, y, x * x, x * y, y * y]
    truth = camera.gain / np.exp(basis @ np.linalg.lstsq(basis, np.log(camera.gain), rcond=None)[0])
    truth /= np.median(truth)
    got = np.array(report["uniformity"]["residual"]).ravel()
    map_err = float(np.sqrt(np.mean((got - truth) ** 2)))
    if not (map_err < MAP_TOLERANCE and np.argmin(got) == DIM_LED):
        ok = False
    print(f"worst duty error {100 * worst:.2f} %, LED-to-LED map error {100 * map_err:.2f} % rms, "
          f"dimmest LED found: {np.argmin(got) == DIM_LED}, linear verdict {report['linear_holds']}, "
          f"problems {report['problems']}")
    return ok


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, help="keep the videos and reports here (default: a temporary directory)")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        out = args.out or Path(tmp)
        out.mkdir(parents=True, exist_ok=True)
        ok = True
        for name, panel, linear in (("nonlinear", nonlinear_panel, False), ("linear", linear_panel, True)):
            camera = Camera(panel, np.random.default_rng(7))
            video = out / f"{name}.mp4"
            film(camera, video)
            report, text = analyze.analyze(video, out / name)
            print(f"== {name} panel\n{text}")
            ok &= check(camera, report) and report["linear_holds"] == linear
        print("recovered" if ok else "NOT recovered")
        sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
