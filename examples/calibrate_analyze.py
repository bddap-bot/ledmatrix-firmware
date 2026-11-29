#!/usr/bin/env python3
"""Reads a video of calibrate.py's sequence and measures the panel's light against PWM duty.

The camera's tone curve is unknown, so it is solved for, never assumed. Every brightness
step shows dithered patterns whose light is a known share of the fully lit panel (3/4, 1/2,
1/4) once the camera blurs the dots together, and every sampled duty as a uniform frame. One
curve g(pixel value) = ln(light), one exposure per step and one light per duty must explain
all of it: a duty seen at several steps ties the curve together wherever it lands, and the
references fix its scale. Needs numpy, matplotlib and ffmpeg.
"""

import argparse
import json
import math
import subprocess
import sys
from pathlib import Path
from typing import NamedTuple

import numpy as np

import calibrate
from calibrate import HEIGHT, PWM, WIDTH

LUMINANCE = calibrate.VECTORS["luminance"]
GROUPS = 3
PITCH_PX = 8.0
CLIP_VALUE = 250.0
FLOOR_COUNTS = 3.0
PIXEL_ERROR_COUNTS = 0.1
MIN_COUNTS_PER_EFOLD = 25.0
CEILING_SHARE = 0.85
SMOOTH = 0.1
KNOTS = 24
CORE_PITCHES = 1.0
RIPPLE_MAX = 0.05
ORIENTATION_MIN = 0.2
ERROR_SCALE_MAX = 3.0


def frame_times(video):
    out = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                          "frame=best_effort_timestamp_time", "-of", "csv=p=0", str(video)],
                         check=True, capture_output=True, text=True).stdout
    return np.array([float(t.strip(",")) for t in out.split() if t.strip(",") not in ("", "N/A")])


def green_frames(video, vf, limit=None):
    """Each decoded frame's green channel as 8 bits, after the ffmpeg filter `vf`
    (autorotation first), one per frame of the first video stream."""
    count = ["-frames:v", str(limit)] if limit else []
    proc = subprocess.Popen(["ffmpeg", "-v", "error", "-i", str(video), "-map", "0:v:0", "-vf", vf,
                             "-fps_mode", "passthrough", *count, "-pix_fmt", "rgb24",
                             "-f", "image2pipe", "-vcodec", "ppm", "-"], stdout=subprocess.PIPE)
    stream = proc.stdout
    try:
        while True:
            header = b""
            while header.count(b"\n") < 3:
                byte = stream.read(1)
                if not byte:
                    if proc.wait():
                        sys.exit(f"ffmpeg could not decode {video}")
                    return
                header += byte
            _, size, _ = header.split(b"\n")[:3]
            w, h = map(int, size.split())
            data = stream.read(w * h * 3)
            if len(data) < w * h * 3:
                sys.exit(f"ffmpeg stopped mid-frame decoding {video}")
            yield np.frombuffer(data, np.uint8).reshape(h, w, 3)[:, :, 1]
    finally:
        proc.kill()
        proc.wait()


def rising_edges(signal, times, threshold):
    lit = signal > threshold
    edges = []
    for i in np.flatnonzero(~lit[:-1] & lit[1:]):
        a, b = signal[i], signal[i + 1]
        edges.append(times[i] + (times[i + 1] - times[i]) * (threshold - a) / (b - a))
    return np.array(edges), lit


def run_length(lit, times, t, value, forward):
    i = np.searchsorted(times, t)
    j = i if forward else i - 1
    while 0 <= j < len(lit) and lit[j] == value:
        j += 1 if forward else -1
    end = times[min(max(j, 0), len(times) - 1)]
    return abs(end - t)


def find_sync(signal, times, states):
    """Video time of each state's start: the two sync flashes fix offset and clock rate."""
    starts = np.cumsum([0.0] + [s.seconds for s in states])
    syncs = [starts[i] for i, s in enumerate(states) if s.name == "sync"]
    span = syncs[-1] - syncs[0]
    dark, bright = np.percentile(signal, 2), signal.max()
    threshold = dark + 0.5 * (bright - dark)
    edges, lit = rising_edges(signal, times, threshold)
    flashes = [e for e in edges
               if 0.6 < run_length(lit, times, e, True, True) < 1.4
               and run_length(lit, times, e, False, False) > 0.7]
    best = None
    for a in flashes:
        for b in flashes:
            ratio = (b - a) / span
            if 0.99 < ratio < 1.01 and (best is None or abs(ratio - 1) < abs(best[2] - 1)):
                best = (a, b, ratio)
    if best is None:
        sys.exit("could not find the two sync flashes: was the whole sequence recorded?")
    a, _, rate = best
    return a + (starts - syncs[0]) * rate, rate


def panel_box(images):
    """Bounding box of what changed most during the recording: the panel goes from dark to
    fully lit and back, while a lit screen or lamp in the picture stays much the same."""
    swing = np.ptp(images, axis=0).astype(float)
    moved = swing > 0.25 * swing.max()
    ys, xs = np.nonzero(moved)
    return xs.min(), xs.max(), ys.min(), ys.max()


def accumulate(video, states, starts, crop_vf, times):
    """Per state, GROUPS mean images from the middle half of its frames."""
    windows = [(starts[i] + 0.25 * s.seconds, starts[i] + 0.75 * s.seconds) for i, s in enumerate(states)]
    order = np.argsort([w[0] for w in windows])
    sums, counts = {}, {}
    k = 0
    for n, frame in enumerate(green_frames(video, crop_vf)):
        t = times[n]
        while k < len(order) and windows[order[k]][1] < t:
            k += 1
        for i in order[k:k + 2]:
            lo, hi = windows[i]
            if lo <= t <= hi:
                key = (i, counts.get(i, 0) % GROUPS)
                total, frames = sums.get(key, (0.0, 0))
                sums[key] = (total + frame, frames + 1)
                counts[i] = counts.get(i, 0) + 1
    means = {}
    for i in range(len(states)):
        groups = [sums[(i, g)][0] / sums[(i, g)][1] for g in range(GROUPS) if (i, g) in sums]
        if groups:
            means[i] = np.array(groups)
    return means


def homography(src, dst):
    def norm(p):
        c = p.mean(axis=0)
        s = math.sqrt(2) / np.mean(np.linalg.norm(p - c, axis=1))
        return np.array([[s, 0, -s * c[0]], [0, s, -s * c[1]], [0, 0, 1]])

    ts, td = norm(src), norm(dst)
    a = np.c_[src, np.ones(len(src))] @ ts.T
    b = np.c_[dst, np.ones(len(dst))] @ td.T
    rows = []
    for (x, y, _), (u, v, _) in zip(a, b):
        rows.append([-x, -y, -1, 0, 0, 0, u * x, u * y, u])
        rows.append([0, 0, 0, -x, -y, -1, v * x, v * y, v])
    h = np.linalg.svd(np.array(rows))[2][-1].reshape(3, 3)
    h = np.linalg.inv(td) @ h @ ts
    return h / h[2, 2]


def apply(h, points):
    p = np.c_[points, np.ones(len(points))] @ h.T
    return p[:, :2] / p[:, 2:]


def jacobian(h, p, eps=1e-3):
    a = apply(h, np.array([p, p + [eps, 0], p + [0, eps]]))
    return np.c_[(a[1] - a[0]) / eps, (a[2] - a[0]) / eps]


def sample(image, points):
    x = np.clip(points[:, 0], 0, image.shape[1] - 1.001)
    y = np.clip(points[:, 1], 0, image.shape[0] - 1.001)
    x0, y0 = x.astype(int), y.astype(int)
    fx, fy = x - x0, y - y0
    return ((1 - fx) * (1 - fy) * image[y0, x0] + fx * (1 - fy) * image[y0, x0 + 1]
            + (1 - fx) * fy * image[y0 + 1, x0] + fx * fy * image[y0 + 1, x0 + 1])


REFERENCE_DITHERS = [n for n in calibrate.REFERENCES if n != "full"]
LEDS = np.array([(x, y) for y in range(HEIGHT) for x in range(WIDTH)], float)


def locate(mean, states, dark):
    """Homography from panel coordinates (LED centres at integers) to image pixels, and how
    much better the chosen orientation matches the marker than the runner-up (0 to 1). The
    lattice frames' spot centres refine it when the video has them."""
    full = [i for i, s in enumerate(states) if s.name == "full" and i in mean]
    peaks = {i: mean[i].mean(axis=0).max() for i in full}
    usable = [i for i in full if peaks[i] < CLIP_VALUE] or full
    img = mean[max(usable, key=lambda i: peaks[i])].mean(axis=0) - dark
    ys, xs = np.nonzero(img > 0.5 * img.max())
    pts = np.c_[xs, ys].astype(float)
    centre = pts.mean(axis=0)
    vecs = np.linalg.eigh(np.cov((pts - centre).T))[1]
    ex, ey = vecs[:, 0], vecs[:, 1]
    px = np.ptp((pts - centre) @ ex) / WIDTH
    py = np.ptp((pts - centre) @ ey) / HEIGHT

    marker_i = next(i for i, s in enumerate(states) if s.name == "marker")
    if marker_i not in mean:
        sys.exit("the marker frame is missing from the video")
    marker = mean[marker_i].mean(axis=0) - dark
    lit = np.array(calibrate.MARKER) > 0
    scores = []
    for sx in (1, -1):
        for sy in (1, -1):
            img_pts = (centre + np.outer(sx * px * (LEDS[:, 0] - (WIDTH - 1) / 2), ex)
                       + np.outer(sy * py * (LEDS[:, 1] - (HEIGHT - 1) / 2), ey))
            v = sample(marker, img_pts)
            scores.append((v[lit].mean() - v[~lit].mean(), img_pts))
    scores.sort(key=lambda s: -s[0])
    h = homography(LEDS, scores[0][1])
    margin = (scores[0][0] - scores[1][0]) / max(abs(scores[0][0]), 1e-9)

    lattice = {}
    for i, s in enumerate(states):
        if s.name.startswith("lattice") and i in mean:
            lattice.setdefault(s.brightness, []).append(i)
    if not lattice:
        return h, margin
    peak = {b: max(mean[i].mean(axis=0).max() for i in idx) for b, idx in lattice.items()}
    brightness = max([b for b in lattice if peak[b] < CLIP_VALUE] or [min(lattice)])
    images = [(np.clip(mean[i].mean(axis=0) - dark, 0, None) ** 2, np.array(states[i].codes) > 0)
              for i in lattice[brightness]]
    yy, xx = np.mgrid[0:img.shape[0], 0:img.shape[1]]
    for _ in range(30):
        pitch = math.sqrt(abs(np.linalg.det(jacobian(h, np.array([4.0, 16.5])))))
        src, dst = [], []
        for im, on in images:
            for led, p in zip(LEDS[on], apply(h, LEDS[on])):
                m = (xx - p[0]) ** 2 + (yy - p[1]) ** 2 < (1.5 * pitch) ** 2
                wsum = im[m].sum()
                if wsum > 0:
                    src.append(led)
                    dst.append([(xx[m] * im[m]).sum() / wsum, (yy[m] * im[m]).sum() / wsum])
        moved = np.abs(apply(h, np.array(src)) - np.array(dst)).max() / pitch
        h = homography(np.array(src), np.array(dst))
        if moved < 0.01:
            break
    return h, margin


def window_pixels(h, shape):
    yy, xx = np.mgrid[0:shape[0], 0:shape[1]]
    pts = apply(np.linalg.inv(h), np.c_[xx.ravel(), yy.ravel()]).reshape(shape + (2,))
    (x0, x1), (y0, y1) = calibrate.WINDOW
    return (pts[..., 0] > x0) & (pts[..., 0] < x1) & (pts[..., 1] > y0) & (pts[..., 1] < y1)


class Curve:
    """g(v) = ln(light), piecewise linear in u = ln(v - dark) between knots."""

    def __init__(self, dark, u_lo, u_hi, values=None):
        self.dark = dark
        self.knots = np.linspace(u_lo, u_hi, KNOTS)
        self.values = values

    def basis(self, v):
        u = np.log(np.maximum(np.atleast_1d(v) - self.dark, 1e-6))
        t = (u - self.knots[0]) / (self.knots[1] - self.knots[0])
        i = np.clip(np.floor(t).astype(int), 0, KNOTS - 2)
        f = t - i
        b = np.zeros((len(u), KNOTS))
        b[np.arange(len(u)), i] = 1 - f
        b[np.arange(len(u)), i + 1] = f
        return b

    def __call__(self, v):
        return self.basis(v) @ self.values

    def slope(self, v):
        """dg/dv, for turning a pixel-value uncertainty into one in ln(light)."""
        return (self(v + 0.25) - self(v - 0.25)) / 0.5

    def light(self, v):
        v = np.asarray(v, float)
        out = np.exp(self(v.ravel())).reshape(v.shape)
        return np.where(v - self.dark > FLOOR_COUNTS, out, 0.0)


class Read(NamedTuple):
    brightness: int
    name: str
    value: float
    sigma: float
    known_ln: float | None


class Solution(NamedTuple):
    curve: Curve
    exposure_ln: dict
    ln_light: dict
    readings: dict
    reference_residual_ln: np.ndarray
    error_scale: float


def solve(reads, brightnesses, dark, sigma, smooth=SMOOTH):
    """Unknowns: the curve's knots, ln exposure per brightness (the first fixed at 0) and ln
    light of each duty, one value shared by every brightness. Standard errors come from the
    weighted least-squares covariance, scaled up by the reduced chi-square when the reads
    scatter more than their errors allow. Each duty is also read at each brightness on its
    own, so a curve whose shape changed with brightness would show."""
    u = np.log(np.array([r.value for r in reads]) - dark)
    curve = Curve(dark, u.min(), u.max())
    duties = sorted({r.name for r in reads if r.known_ln is None})
    col = {("brightness", b): KNOTS + n for n, b in enumerate(brightnesses)}
    col.update({d: KNOTS + len(brightnesses) + n for n, d in enumerate(duties)})
    rows, rhs, weights = [], [], []
    for r, s in zip(reads, sigma):
        row = np.zeros(len(col) + KNOTS)
        row[:KNOTS] = curve.basis(r.value)[0]
        row[col[("brightness", r.brightness)]] = -1
        if r.known_ln is None:
            row[col[r.name]] = -1
        rows.append(row)
        rhs.append(0.0 if r.known_ln is None else r.known_ln)
        weights.append(1.0 / s)
    for k in range(1, KNOTS - 1):
        row = np.zeros(len(col) + KNOTS)
        row[k - 1:k + 2] = [1, -2, 1]
        rows.append(row)
        rhs.append(0.0)
        weights.append(1.0 / smooth)
    row = np.zeros(len(col) + KNOTS)
    row[col[("brightness", brightnesses[0])]] = 1
    rows.append(row)
    rhs.append(0.0)
    weights.append(1e6)
    a = np.array(rows) * np.array(weights)[:, None]
    b = np.array(rhs) * np.array(weights)
    x = np.linalg.lstsq(a, b, rcond=None)[0]
    curve.values = x[:KNOTS]
    residual = (a @ x - b)[:len(reads)]
    dof = max(1, len(reads) - len(duties) - len(brightnesses) - KNOTS // 2)
    scale = max(1.0, float((residual ** 2).sum()) / dof)
    sd = np.sqrt(np.diag(np.linalg.pinv(a.T @ a)) * scale)
    exposure = {b: x[col[("brightness", b)]] for b in brightnesses}
    ln_light = {d: (x[col[d]], sd[col[d]]) for d in duties}
    readings = {(r.brightness, r.name): (curve(r.value)[0] - exposure[r.brightness], s * math.sqrt(scale))
                for r, s in zip(reads, sigma) if r.known_ln is None}
    is_ref = np.array([r.known_ln is not None for r in reads])
    return Solution(curve, exposure, ln_light, readings,
                    residual[is_ref] * np.array(sigma)[is_ref], math.sqrt(scale))


def light_mean_value(curve, pixels):
    """The pixel value whose light is the window's mean light: averaging in light rather
    than in pixel values keeps a dither's ripple from biasing it through the tone curve."""
    vs = np.linspace(curve.dark + 0.5, 255.0, 4000)
    gs = np.maximum.accumulate(curve(vs))
    return np.interp(np.log(np.exp(curve(pixels.ravel())).reshape(pixels.shape).mean(axis=-1)), gs, vs)


def window_reads(states, values, dark, curve):
    """Window reads above the dark floor and below clipping, with per-group values."""
    known = {name: math.log(q) for name, (_, q) in calibrate.REFERENCES.items()}
    out = []
    for i, s in enumerate(states):
        if i not in values or not (s.name in known or s.name.startswith("duty:")):
            continue
        pixels, peak = values[i]
        v = pixels.mean(axis=1) if curve is None else light_mean_value(curve, pixels)
        if v.mean() - dark < FLOOR_COUNTS or peak >= CLIP_VALUE:
            continue
        sv = math.hypot(v.std(ddof=1) / math.sqrt(len(v)) if len(v) > 1 else 0.0, PIXEL_ERROR_COUNTS)
        out.append((Read(s.brightness, s.name, float(v.mean()), sv, known.get(s.name)), v))
    return out


def fit_curve(states, values, dark, ceiling):
    """Alternates solving with re-reading the windows through the latest curve. Reads above
    `ceiling` are dropped from the start (near saturation the shoulder is too steep to fit),
    and once a curve exists so are reads where the camera gives fewer than
    MIN_COUNTS_PER_EFOLD pixel counts per e-fold of light, in the toe."""
    curve = None
    for _ in range(5):
        reads = [r for r, _ in window_reads(states, values, dark, curve) if r.value <= ceiling]
        if curve is not None:
            reads = [r for r in reads if 1 / max(curve.slope(np.array([r.value]))[0], 1e-9) >= MIN_COUNTS_PER_EFOLD]
        if not any(r.known_ln is not None for r in reads):
            sys.exit("no reference frame is readable: every one is too dark or clipped. "
                     "Lock the exposure on the dim checkerboard the script shows first.")
        brightnesses = [b for b in calibrate.BRIGHTNESSES if any(r.brightness == b for r in reads)]
        sigma = [0.01] * len(reads) if curve is None else [
            max(r.sigma * abs(curve.slope(np.array([r.value]))[0]), 1e-3) for r in reads]
        solution = solve(reads, brightnesses, dark, sigma)
        curve = solution.curve
    usable = (min(r.value for r in reads), max(r.value for r in reads))
    return solution, brightnesses, usable


def fit_power(duty, ln_l, sigma):
    """L = ((d - d0) / (255 - d0))^gamma, by weighted least squares in ln L on a grid: a
    two-number summary of the measured curve for the chart and the report."""
    d0s = np.arange(-6.0, 6.0, 0.01)
    gammas = np.arange(0.6, 1.6, 0.001)
    chi = np.empty((len(d0s), len(gammas)))
    for a, d0 in enumerate(d0s):
        base = np.log(np.maximum(duty - d0, 1e-9) / (255 - d0))
        model = np.outer(gammas, base)
        r = np.where(duty > d0, (ln_l - model) / sigma, 1e3)
        chi[a] = (r * r).sum(axis=1)
    a, b = np.unravel_index(chi.argmin(), chi.shape)
    ia, ib = np.nonzero(chi <= chi[a, b] + 1)
    return {"d0": d0s[a], "gamma": gammas[b], "chi2": chi[a, b],
            "d0_range": [d0s[ia.min()], d0s[ia.max()]], "gamma_range": [gammas[ib.min()], gammas[ib.max()]]}


def light_at_every_duty(duty, light, fit):
    """Light at each duty 0–255: measured duties joined by straight lines in log-log, the
    fit below the lowest measured duty."""
    d = np.arange(256, dtype=float)
    model = np.maximum(d - fit["d0"], 0) / (255 - fit["d0"])
    out = model ** fit["gamma"]
    xs, ys = np.r_[duty, 255.0], np.r_[light, 1.0]
    inside = d >= xs[0]
    out[inside] = np.exp(np.interp(np.log(d[inside]), np.log(xs), np.log(ys)))
    out[0] = 0.0
    return np.maximum.accumulate(out)


def table(light):
    """For each code, the duty whose measured light is nearest the code's target luminance,
    as the firmware's table rounds to the nearest duty under the linear assumption. Where
    several duties give the same light, a target above it takes the highest of them, so the
    top code still reaches full duty when the brightest duties read alike."""
    out = []
    for y in LUMINANCE:
        gap = np.abs(light - y)
        tied = np.flatnonzero(gap == gap.min())
        out.append(int(tied[-1] if y >= light[tied[0]] else tied[0]))
    return out


def uniformity(states, mean, h, curve, usable):
    """Each LED's light relative to the median LED: its spot's light summed within
    CORE_PITCHES of its centre, from the lattice step whose cores lie most inside the curve's
    usable range. Every spot has the same blur, so the core is the same fraction of every
    LED's light, and at four pitches apart no neighbour reaches it. The camera's vignetting
    and a diffuser's sag look like a smooth tilt or dome across the panel, so `residual`
    divides out a quadratic surface fitted to the lit LEDs and keeps the LED-to-LED part; a
    dead LED reads 0 in both."""
    shape = next(iter(mean.values())).shape[1:]
    yy, xx = np.mgrid[0:shape[0], 0:shape[1]]
    at = apply(np.linalg.inv(h), np.c_[xx.ravel(), yy.ravel()])
    lo, hi = usable
    best = None
    for brightness in sorted(calibrate.LATTICE_BRIGHTNESSES, reverse=True):
        idx = [i for i, s in enumerate(states) if s.name.startswith("lattice") and s.brightness == brightness]
        if not all(i in mean for i in idx):
            continue
        flux = np.full((GROUPS, len(LEDS)), np.nan)
        inside = []
        for i in idx:
            on = np.flatnonzero(np.array(states[i].codes) > 0)
            d2 = ((at[:, None, :] - LEDS[on][None, :, :]) ** 2).sum(axis=2)
            nearest = d2.argmin(axis=1)
            core = d2[np.arange(len(at)), nearest] < CORE_PITCHES ** 2
            img = mean[i].mean(axis=0).ravel()[core]
            inside.append(np.mean((img >= lo) & (img <= hi)))
            for g, group in enumerate(mean[i]):
                lin = curve.light(group).ravel()
                flux[g, on] = np.bincount(nearest[core], lin[core], minlength=len(on))
        if best is None or min(inside) > best[0]:
            best = (min(inside), brightness, flux)
    if best is None:
        return None
    inside, brightness, flux = best
    rel = flux / np.nanmedian(flux.mean(axis=0))
    raw = rel.mean(axis=0)
    x, y = LEDS[:, 0] - (WIDTH - 1) / 2, LEDS[:, 1] - (HEIGHT - 1) / 2
    basis = np.c_[np.ones_like(x), x, y, x * x, x * y, y * y]
    lit = raw > 0
    surface = basis @ np.linalg.lstsq(basis[lit], np.log(raw[lit]), rcond=None)[0]
    residual = raw / np.exp(surface)
    return {"brightness": brightness, "inside": inside,
            "raw": raw.reshape(HEIGHT, WIDTH), "residual": (residual / np.median(residual)).reshape(HEIGHT, WIDTH),
            "sigma": (rel.std(axis=0, ddof=1) / math.sqrt(len(rel))).reshape(HEIGHT, WIDTH)}


def ripple(states, mean, window, dark):
    """How far the dithered windows are from smooth, beyond the fully lit one's texture."""
    worst = 0.0
    for b in calibrate.BRIGHTNESSES:
        by = {s.name: i for i, s in enumerate(states) if s.brightness == b and i in mean}
        if "full" not in by:
            continue

        def cv(i):
            img = mean[i].mean(axis=0)[window]
            return img.std() / max(img.mean() - dark, 1e-9), img.max(), img.mean() - dark

        base, peak, _ = cv(by["full"])
        if peak >= CLIP_VALUE:
            continue
        for name in REFERENCE_DITHERS:
            if name in by:
                c, peak, level = cv(by[name])
                if peak < CLIP_VALUE and level > 20:
                    worst = max(worst, math.sqrt(max(c * c - base * base, 0)))
    return worst


def chart(path, duty, light, sigma, bounds, fit, uni, verdict):
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    from matplotlib.colors import LinearSegmentedColormap

    ink, muted = "#0b0b0b", "#52514e"
    fig = plt.figure(figsize=(10, 6.2), dpi=120, facecolor="#fcfcfb")
    grid = fig.add_gridspec(2, 2, width_ratios=[3.2, 1], height_ratios=[3, 1.2], wspace=0.25, hspace=0.08)
    ax = fig.add_subplot(grid[0, 0])
    res = fig.add_subplot(grid[1, 0], sharex=ax)
    d = np.geomspace(max(1.0, fit["d0"] + 0.25), 255, 400)
    model = (d - fit["d0"]) / (255 - fit["d0"])
    err = [light * (1 - np.exp(-sigma)), light * (np.exp(sigma) - 1)]
    floor = min([*light, *(b for _, b in bounds), 1 / 255]) / 3
    ax.plot([1, 255], [1 / 255, 1], "--", color=muted, lw=1.5, label="assumed: light ∝ duty")
    ax.plot(d, model ** fit["gamma"], color="#eb6834", lw=2,
            label=f"fit: ((d − {fit['d0']:.2f}) / (255 − {fit['d0']:.2f}))^{fit['gamma']:.3f}")
    ax.errorbar(duty, light, yerr=err, fmt="o", ms=5, color="#2a78d6", ecolor="#2a78d6",
                capsize=2, lw=1, label="measured")
    if bounds:
        bd, bl = zip(*bounds)
        ax.plot(bd, bl, "v", ms=6, color="#2a78d6", label="too dark to read: below this")
    ax.set(xscale="log", yscale="log", ylim=(floor, 1.5), ylabel="light / light at duty 255")
    ax.legend(frameon=False, loc="upper left", fontsize=9)
    ax.set_title(verdict, loc="left", fontsize=11, color=ink)
    ax.tick_params(labelbottom=False)
    ratio = light / (duty / 255)
    res.axhline(1, color=muted, lw=1, ls="--")
    res.set_xlim(0.8, 300)
    res.errorbar(duty, ratio, yerr=[ratio * (1 - np.exp(-sigma)), ratio * (np.exp(sigma) - 1)], fmt="o",
                 ms=4, color="#2a78d6", capsize=2, lw=1)
    res.plot(d, model ** fit["gamma"] / (d / 255), color="#eb6834", lw=2)
    res.set_ylim(bottom=0)
    res.set(xlabel="PWM duty (0–255)", ylabel="measured / assumed")
    for a in (ax, res):
        a.set_facecolor("#fcfcfb")
        for side in ("top", "right"):
            a.spines[side].set_visible(False)
    um = fig.add_subplot(grid[:, 1])
    if uni is not None:
        dev = 100 * (uni["residual"] - 1)
        span = max(5.0, np.nanmax(np.abs(dev)))
        cmap = LinearSegmentedColormap.from_list("div", ["#2a78d6", "#f0efec", "#e34948"])
        im = um.imshow(dev, cmap=cmap, vmin=-span, vmax=span, aspect="equal")
        fig.colorbar(im, ax=um, fraction=0.08, label="LED light vs its neighbourhood, %")
        um.set_title(f"per LED, brightness {uni['brightness']}\nspread {np.nanstd(dev):.1f} % rms",
                     fontsize=9, color=ink)
        um.set_xticks([0, WIDTH - 1])
        um.set_yticks([0, HEIGHT - 1])
        um.set_xlabel("x (column)")
        um.set_ylabel("y (row)")
    else:
        um.axis("off")
        um.text(0.5, 0.5, "no lattice frames\nin the video", ha="center", va="center")
    fig.savefig(path, facecolor=fig.get_facecolor(), bbox_inches="tight")
    plt.close(fig)


def analyze(video, out):
    out.mkdir(parents=True, exist_ok=True)
    states = calibrate.schedule()
    times = frame_times(video)
    small = np.array(list(green_frames(video, "scale='if(gt(iw,ih),320,-2)':'if(gt(iw,ih),-2,320)'")))
    if len(times) != len(small):
        sys.exit(f"ffprobe lists {len(times)} frame times but ffmpeg decoded {len(small)} frames")
    x0, x1, y0, y1 = panel_box(small)
    pad = 0.15 * max(x1 - x0, y1 - y0)
    x0, x1 = max(0, x0 - pad), min(small.shape[2], x1 + pad)
    y0, y1 = max(0, y0 - pad), min(small.shape[1], y1 + pad)
    signal = small[:, int(y0):int(y1), int(x0):int(x1)].reshape(len(small), -1).mean(axis=1)
    starts, rate = find_sync(signal, times, states)

    full_h, full_w = next(green_frames(video, "null", limit=1)).shape
    sx, sy = full_w / small.shape[2], full_h / small.shape[1]
    long_px = max((x1 - x0) * sx, (y1 - y0) * sy) / 1.3
    shrink = min(1.0, PITCH_PX * HEIGHT / long_px)
    cx, cy = int(x0 * sx), int(y0 * sy)
    cw, ch = min(int((x1 - x0) * sx), full_w - cx), min(int((y1 - y0) * sy), full_h - cy)
    vf = f"crop={cw}:{ch}:{cx}:{cy},scale={max(2, int(cw * shrink))}:{max(2, int(ch * shrink))}:flags=area"
    mean = accumulate(video, states, starts, vf, times)

    darks = [mean[i].mean(axis=0) for i, s in enumerate(states) if s.name == "dark" and i in mean]
    if not darks:
        sys.exit("no dark frame was recorded")
    dark_img = np.mean(darks, axis=0)
    h, orientation = locate(mean, states, dark_img)
    window = window_pixels(h, dark_img.shape)
    dark = float(dark_img[window].mean())
    values = {i: (groups[:, window], groups.mean(axis=0)[window].max()) for i, groups in mean.items()}
    brightest = max(pixels.mean() for pixels, _ in values.values())
    ceiling = dark + CEILING_SHARE * (brightest - dark)
    solution, brightnesses, usable = fit_curve(states, values, dark, ceiling)
    curve = solution.curve
    systematic = float(np.sqrt(np.mean(solution.reference_residual_ln ** 2)))

    lowest = {}
    for i, s in enumerate(states):
        if s.name.startswith("duty:") and i in values and s.brightness in solution.exposure_ln:
            v = values[i][0].mean()
            if v < usable[0]:
                bound = math.exp(curve(np.array([usable[0]]))[0] - solution.exposure_ln[s.brightness])
                lowest[s.name] = min(lowest.get(s.name, math.inf), bound)
    rows = []
    for d in calibrate.sampled_duties():
        name = f"duty:{d}"
        base = {"duty": d, "code": calibrate.CODE_FOR[d], "codes": [c for c, p in enumerate(PWM) if p == d]}
        if name not in solution.ln_light:
            rows.append({**base, "measured": False, "below": lowest.get(name)})
            continue
        value, sd = solution.ln_light[name]
        sd = math.hypot(sd, systematic)
        per = {b: solution.readings[(b, n)] for b, n in solution.readings if n == name}
        chi2 = float(sum(((r - value) / e) ** 2 for r, e in per.values()))
        rows.append({**base, "measured": True, "light": math.exp(value), "sigma_ln": sd,
                     "per_brightness": {int(b): [round(math.exp(r), 6), round(e, 5)] for b, (r, e) in per.items()},
                     "separability_chi2": chi2, "dof": len(per) - 1})
    good = [r for r in rows if r["measured"]]
    if len(good) < 3:
        sys.exit("fewer than three duties were readable: is the exposure locked and the panel in frame?")
    duty = np.array([r["duty"] for r in good], float)
    ln_l = np.log([r["light"] for r in good])
    sig = np.array([r["sigma_ln"] for r in good])
    fit = fit_power(duty, ln_l, sig)
    chi_lin = float((((ln_l - np.log(duty / 255)) / sig) ** 2).sum())
    dof = len(good)
    linear_holds = chi_lin <= dof + 3 * math.sqrt(2 * dof)
    separability = sum(r["separability_chi2"] for r in good)
    separability_dof = sum(r["dof"] for r in good)

    uni = uniformity(states, mean, h, curve, usable)
    rip = ripple(states, mean, window, dark)
    problems = []
    if rip > RIPPLE_MAX:
        problems.append(f"the dithered frames ripple {100 * rip:.0f} %: blur the panel more and record again")
    if orientation < ORIENTATION_MIN:
        problems.append("the orientation marker is ambiguous: is the whole panel in frame?")
    if solution.error_scale > ERROR_SCALE_MAX:
        problems.append(f"the reads scatter {solution.error_scale:.1f}× their noise: exposure, focus or "
                        "tone mapping changed during the recording")
    if problems:
        verdict = "video unusable: " + "; ".join(problems)
    elif linear_holds:
        verdict = "light is linear in duty within the uncertainty: keep the table"
    else:
        verdict = f"light is not linear in duty (χ² {chi_lin:.0f} for {dof} duties): replace the table"
    new_table = None if problems or linear_holds else table(light_at_every_duty(duty, np.exp(ln_l), fit))
    bounds = [(r["duty"], r["below"]) for r in rows if not r["measured"] and r["below"] is not None]
    chart(out / "chart.png", duty, np.exp(ln_l), sig, bounds, fit, uni, verdict)
    if new_table is not None:
        (out / "pwm.rs").write_text("pub const PWM: [u8; 256] = [\n    "
                                    + ",\n    ".join(", ".join(str(d) for d in new_table[k:k + 16])
                                                     for k in range(0, 256, 16)) + ",\n];\n")
    report = {
        "video": str(video), "verdict": verdict, "problems": problems, "clock_rate": rate,
        "orientation_margin": orientation, "dither_ripple": rip, "usable_pixel_values": usable,
        "brightnesses_used": brightnesses, "exposure_ln": {int(k): v for k, v in solution.exposure_ln.items()},
        "reference_residual_rms_ln": systematic, "error_scale": solution.error_scale, "duties": rows,
        "fit": fit, "chi2_linear": chi_lin, "dof": dof, "linear_holds": linear_holds,
        "separability_chi2": separability, "separability_dof": separability_dof, "table": new_table,
        "camera_curve": {"dark": dark, "knots_ln_v_minus_dark": curve.knots.tolist(),
                         "ln_light": curve.values.tolist()},
        "uniformity": None if uni is None else {
            "brightness": uni["brightness"], "raw": np.round(uni["raw"], 5).tolist(),
            "residual": np.round(uni["residual"], 5).tolist(), "sigma": np.round(uni["sigma"], 5).tolist()},
    }
    (out / "report.json").write_text(json.dumps(report, indent=1, default=float) + "\n")
    lines = [verdict,
             f"fit: d0 {fit['d0']:.2f} [{fit['d0_range'][0]:.2f}, {fit['d0_range'][1]:.2f}], "
             f"gamma {fit['gamma']:.3f} [{fit['gamma_range'][0]:.3f}, {fit['gamma_range'][1]:.3f}], "
             f"chi2 {fit['chi2']:.1f} for {dof - 2} dof",
             f"same curve at every brightness: chi2 {separability:.1f} for {separability_dof} dof",
             f"usable pixel values {usable[0]:.0f}–{usable[1]:.0f}, dither ripple {100 * rip:.1f} %, "
             f"reference fit {100 * systematic:.2f} % rms, read scatter {solution.error_scale:.2f}× noise, "
             f"orientation margin {orientation:.2f}",
             "duty codes     light/light(255)  ±%    assumed"]
    for r in rows:
        codes = f"{r['codes'][0]}–{r['codes'][-1]}" if len(r["codes"]) > 1 else f"{r['codes'][0]}"
        if r["measured"]:
            lines.append(f"{r['duty']:4d} {codes:>8}  {r['light']:.5f}  {100 * r['sigma_ln']:6.2f}  {r['duty'] / 255:.5f}")
        elif r["below"] is not None:
            lines.append(f"{r['duty']:4d} {codes:>8}  below {r['below']:.5f}: too dark for the camera at every brightness")
        else:
            lines.append(f"{r['duty']:4d} {codes:>8}  not measured: never inside the camera's usable range")
    if uni is not None:
        for key, label in (("residual", "LED to LED"), ("raw", "including vignetting")):
            m = uni[key]
            k = np.unravel_index(np.nanargmin(m), m.shape)
            lines.append(f"LEDs, {label}: {100 * np.nanstd(m):.1f} % rms, dimmest x={k[1]} y={k[0]} "
                         f"at {100 * m[k]:.1f} %, brightest {100 * np.nanmax(m):.1f} %")
    lines.append(f"replacement table: {out / 'pwm.rs'}" if new_table is not None else "table: unchanged")
    (out / "report.txt").write_text("\n".join(lines) + "\n")
    return report, "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description="Measure the LED Matrix's light against PWM duty from a video.")
    parser.add_argument("video", type=Path)
    parser.add_argument("--out", type=Path, help="output directory (default: <video>.calibration)")
    args = parser.parse_args()
    _, text = analyze(args.video, args.out or args.video.with_suffix(".calibration"))
    print(text)


if __name__ == "__main__":
    main()
