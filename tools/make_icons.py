#!/usr/bin/env python3
"""Generate the TinkerRust 3D logo and application icons.

Style follows the RustLandSweeper badge: an embossed gold heraldic shield with
crown and scrollwork on a dark-brown field. The emblem is an isometric cube with a
round hole punched through it (the app's "solid + hole" idea) and the monogram is TR.

Everything is drawn procedurally: masks -> distance-field height maps -> lit with a
metallic gold ramp. Rendered at 2048 px and downsampled.

    python tools/make_icons.py
"""
import os

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont
from scipy import ndimage

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.normpath(os.path.join(HERE, "..", "assets", "icons"))
S = 2048  # working resolution
F = S / 1024  # design units (1024 canvas) -> pixels

FONT_CANDIDATES = [
    "C:/Windows/Fonts/BOOKOSB.TTF",  # Bookman Old Style Bold
    "C:/Windows/Fonts/georgiab.ttf",
    "C:/Windows/Fonts/timesbd.ttf",
]
FONT = next(p for p in FONT_CANDIDATES if os.path.exists(p))

GOLD_STOPS = [
    (0.00, (52, 32, 6)),
    (0.30, (126, 86, 18)),
    (0.55, (186, 140, 42)),
    (0.75, (226, 188, 88)),
    (0.90, (246, 222, 150)),
    (1.00, (255, 246, 205)),
]
LIGHT = np.array([-0.5, -0.62, 0.6])
LIGHT = LIGHT / np.linalg.norm(LIGHT)
HALF = LIGHT + np.array([0.0, 0.0, 1.0])
HALF = HALF / np.linalg.norm(HALF)


# ----------------------------------------------------------------- helpers

def blank():
    return Image.new("L", (S, S), 0)


def arr(img):
    return np.asarray(img, np.float32) / 255.0


def sc(pts):
    return [(x * F, y * F) for x, y in pts]


def cubic(p0, p1, p2, p3, n=64):
    t = np.linspace(0, 1, n)[:, None]
    p0, p1, p2, p3 = map(np.array, (p0, p1, p2, p3))
    pts = (1 - t) ** 3 * p0 + 3 * (1 - t) ** 2 * t * p1 + 3 * (1 - t) * t ** 2 * p2 + t ** 3 * p3
    return [tuple(p) for p in pts]


def poly_mask(pts):
    img = blank()
    ImageDraw.Draw(img).polygon(sc(pts), fill=255)
    return arr(img)


def edt(mask):
    """Distance (design units) from each inside pixel to the mask edge."""
    return ndimage.distance_transform_edt(mask > 0.5) / F


def bevel(mask, w):
    t = np.clip(edt(mask) / w, 0, 1)
    return np.sqrt(1 - (1 - t) ** 2)


def gold(t):
    xs = [s[0] for s in GOLD_STOPS]
    return np.dstack([np.interp(t, xs, [s[1][c] for s in GOLD_STOPS]) for c in range(3)])


def shade(h, amp, tint=1.0, base=0.08):
    # smooth the distance-field height so bevels don't show stair-step noise
    h = ndimage.gaussian_filter(h.astype(np.float32), 1.6 * F)
    gy, gx = np.gradient(h * amp * F)
    n = np.dstack([-gx, -gy, np.ones_like(h)])
    n /= np.linalg.norm(n, axis=2, keepdims=True)
    diff = np.clip(n @ LIGHT, 0, 1)
    spec = np.clip(n @ HALF, 0, 1) ** 48
    t = np.clip(base + 0.88 * diff * tint, 0, 1)
    rgb = gold(t) + spec[..., None] * np.array([255, 242, 205]) * 0.6
    return np.clip(rgb, 0, 255)


class Canvas:
    def __init__(self, bg=None):
        self.rgb = np.zeros((S, S, 3), np.float32)
        self.a = np.zeros((S, S), np.float32)
        if bg is not None:
            self.rgb[:] = bg
            self.a[:] = 1.0

    def over(self, rgb, alpha):
        alpha = np.clip(alpha, 0, 1)
        out_a = alpha + self.a * (1 - alpha)
        num = rgb * alpha[..., None] + self.rgb * (self.a * (1 - alpha))[..., None]
        self.rgb = np.where(out_a[..., None] > 1e-6, num / np.maximum(out_a, 1e-6)[..., None], 0)
        self.a = out_a

    def shadow(self, mask, blur, dx, dy, strength):
        img = Image.fromarray((np.clip(mask, 0, 1) * 255).astype(np.uint8))
        img = img.filter(ImageFilter.GaussianBlur(blur * F))
        sh = np.roll(np.roll(arr(img), int(dy * F), axis=0), int(dx * F), axis=1)
        self.over(np.zeros((S, S, 3)), sh * strength)

    def gold_layer(self, mask, w, amp, tint=1.0, cast=True):
        if cast:
            self.shadow(mask, 4, 3, 5, 0.55)
        self.over(shade(bevel(mask, w), amp, tint), mask)

    def image(self, size):
        rgba = np.dstack([np.clip(self.rgb, 0, 255), self.a * 255]).astype(np.uint8)
        return Image.fromarray(rgba, "RGBA").resize((size, size), Image.LANCZOS)


def text_mask(text, size, center, max_width=None):
    font = ImageFont.truetype(FONT, int(size * F))
    if max_width:
        while font.getlength(text) > max_width * F and size > 8:
            size -= 2
            font = ImageFont.truetype(FONT, int(size * F))
    img = blank()
    ImageDraw.Draw(img).text((center[0] * F, center[1] * F), text, font=font, fill=255, anchor="mm")
    return arr(img)


def stroke_mask(pts, width, end_balls=(), ball_r=0):
    img = blank()
    d = ImageDraw.Draw(img)
    d.line(sc(pts), fill=255, width=int(width * F), joint="curve")
    for x, y in [pts[0], pts[-1]]:
        r = width * F / 2
        d.ellipse([x * F - r, y * F - r, x * F + r, y * F + r], fill=255)
    for (x, y) in end_balls:
        r = ball_r * F
        d.ellipse([x * F - r, y * F - r, x * F + r, y * F + r], fill=255)
    return arr(img)


def spiral(center, r0, r1, a0, a1, n=90):
    cx, cy = center
    out = []
    for i in range(n):
        t = i / (n - 1)
        a = np.radians(a0 + (a1 - a0) * t)
        r = r0 + (r1 - r0) * t
        out.append((cx + r * np.cos(a), cy + r * np.sin(a)))
    return out


def mirror(pts):
    return [(1024 - x, y) for x, y in pts]


# ----------------------------------------------------------------- pieces

def shield_path(scale=1.0, cy=555):
    def t(p):
        return (512 + (p[0] - 512) * scale, cy + (p[1] - 555) * scale)

    TL, TR, B = (158, 178), (866, 178), (512, 932)
    top = cubic(TL, (330, 206), (694, 206), TR)
    right = cubic(TR, (880, 640), (770, 840), B)[1:]
    left = cubic(B, (254, 840), (144, 640), TL)[1:]
    return [t(p) for p in top + right + left]


def draw_shield(cv, scale=1.0, rim=30, gap=10, ring=14):
    m = poly_mask(shield_path(scale))
    d = edt(m)
    cv.shadow(m, 12, 6, 12, 0.5)
    # height map: rounded outer rim, recessed gap, rounded inner ring
    h = np.zeros_like(d)
    b1, b2, b3 = rim, rim + gap, rim + gap + ring
    band = d < b1
    h[band] = np.sin(np.pi * np.clip(d[band] / b1, 0, 1)) * 0.95 + 0.05
    band = (d >= b2) & (d < b3)
    h[band] = np.sin(np.pi * (d[band] - b2) / ring) * 0.7
    rgb = shade(h, 34)
    gap_band = (d >= b1) & (d < b2)
    rgb[gap_band] = gold(np.full(gap_band.sum(), 0.22))[0]
    cv.over(rgb, m)
    # dark field with soft radial glow and inner shadow
    field = np.clip(d - b3 + 0.5, 0, 1)
    yy, xx = np.mgrid[0:S, 0:S] / F
    r = np.sqrt((xx - 512) ** 2 + (yy - 470) ** 2) / 430
    c0, c1 = np.array([92, 58, 20]), np.array([30, 17, 5])
    frgb = c0 * (1 - np.clip(r, 0, 1))[..., None] + c1 * np.clip(r, 0, 1)[..., None]
    inner = np.exp(-np.clip(d - b3, 0, None) / 16) * 0.55
    frgb *= (1 - inner)[..., None]
    cv.over(frgb, field)
    return m


def draw_crown(cv):
    band = poly_mask([(398, 160), (626, 160), (626, 204), (398, 204)])
    spikes = poly_mask([
        (398, 168), (398, 108), (440, 152), (456, 116), (486, 150), (512, 84),
        (538, 150), (568, 116), (584, 152), (626, 108), (626, 168),
    ])
    img = blank()
    dr = ImageDraw.Draw(img)
    for (x, y, r) in [(398, 100, 13), (456, 108, 12), (512, 74, 14), (568, 108, 12), (626, 100, 13)]:
        dr.ellipse([(x - r) * F, (y - r) * F, (x + r) * F, (y + r) * F], fill=255)
    balls = arr(img)
    cv.gold_layer(np.maximum(band, spikes), 9, 14)
    cv.gold_layer(balls, 12, 14)


def draw_scrolls(cv):
    # top scrolls: rise from the shield top beside the crown and curl inward
    top = [(372, 196)] + spiral((300, 148), 62, 14, 55, -300)
    # side scrolls: leave the shield edge and curl
    side = [(178, 520), (128, 500)] + spiral((100, 548), 48, 15, -80, -440)
    for pts in (top, mirror(top), side, mirror(side)):
        m = stroke_mask(pts, 12, end_balls=[pts[-1]], ball_r=12)
        cv.gold_layer(m, 6, 10)


def iso_cube(center, s):
    cx, cy = center
    v = [(cx + s * np.cos(np.radians(a)), cy + s * np.sin(np.radians(a))) for a in (-90, -30, 30, 90, 150, 210)]
    c = (cx, cy)
    top = [v[0], v[1], c, v[5]]
    right = [v[1], v[2], v[3], c]
    left = [v[5], c, v[3], v[4]]
    return top, right, left


def shrink(face, k):
    c = np.mean(face, axis=0)
    return [tuple(c + (np.array(p) - c) * k) for p in face]


def ellipse_mask(cx, cy, rx, ry):
    img = blank()
    ImageDraw.Draw(img).ellipse([(cx - rx) * F, (cy - ry) * F, (cx + rx) * F, (cy + ry) * F], fill=255)
    return arr(img)


def draw_cube(cv, center, s, with_hole=True):
    top, right, left = iso_cube(center, s)
    whole = poly_mask(top + right[1:3] + left[2:])
    cv.shadow(whole, 5, 4, 7, 0.6)
    tc = np.mean(top, axis=0)
    hole = ellipse_mask(tc[0], tc[1], s * 0.40, s * 0.23) if with_hole else 0
    for face, tint in ((top, 1.18), (left, 0.92), (right, 0.66)):
        m = poly_mask(shrink(face, 0.90))
        if face is top and with_hole:
            m = np.clip(m - hole, 0, 1)
        cv.over(shade(bevel(m, s * 0.07), s * 0.10, tint), m)
    if with_hole:
        # visible far wall of the cylindrical hole (upper crescent), then the floor shadow
        far_wall = np.clip(hole - ellipse_mask(tc[0], tc[1] + s * 0.16, s * 0.40, s * 0.23), 0, 1)
        floor = np.clip(hole - far_wall, 0, 1)
        cv.over(np.full((S, S, 3), (28, 16, 5), np.float32), floor)
        cv.over(gold(np.full((S, S), 0.30)), far_wall)


# ----------------------------------------------------------------- designs

def badge(cv, content):
    draw_scrolls(cv)
    draw_crown(cv)
    draw_shield(cv)
    content(cv)


def monogram(cv):
    m = text_mask("TR", 300, (470, 570))
    cv.gold_layer(m, 9, 22)
    draw_cube(cv, (700, 466), 56)


def wordmark(cv):
    cv.gold_layer(text_mask("TINKER", 104, (512, 352), max_width=530), 6, 12)
    cv.gold_layer(text_mask("RUST 3D", 104, (512, 462), max_width=530), 6, 12)
    cv.gold_layer(text_mask("SOLID  MODELER", 36, (512, 544), max_width=430), 3, 6)
    draw_cube(cv, (512, 680), 72)


def small_icon(cv):
    """Simplified badge for 16-32 px: chunky shield + cube, no ornaments."""
    m = poly_mask(shield_path(1.17, cy=520))
    d = edt(m)
    h = np.where(d < 70, np.sin(np.pi * np.clip(d / 70, 0, 1)), 0)
    cv.over(shade(h, 60), m)
    field = np.clip(d - 70 + 0.5, 0, 1)
    cv.over(np.full((S, S, 3), (52, 30, 8), np.float32), field)
    draw_cube(cv, (512, 520), 215, with_hole=True)


def main():
    os.makedirs(OUT, exist_ok=True)

    yy, xx = np.mgrid[0:S, 0:S] / F
    r = np.clip(np.sqrt((xx - 512) ** 2 + (yy - 430) ** 2) / 760, 0, 1)[..., None]
    bg = np.array([156, 124, 44]) * (1 - r) + np.array([46, 34, 10]) * r

    logo = Canvas(bg)
    badge(logo, wordmark)
    logo.image(1024).convert("RGB").save(os.path.join(OUT, "tinkerrust-logo.png"))

    icon = Canvas()
    badge(icon, monogram)
    big = icon.image(1024)
    big.save(os.path.join(OUT, "tinkerrust-icon.png"))
    big.resize((256, 256), Image.LANCZOS).save(os.path.join(OUT, "tinkerrust-256.png"))

    small = Canvas()
    small_icon(small)
    small_img = small.image(1024)

    frames = []
    for sz in (256, 128, 64, 48, 32, 24, 16):
        src = big if sz >= 48 else small_img
        im = src.resize((sz, sz), Image.LANCZOS)
        if sz <= 64:
            im = im.filter(ImageFilter.UnsharpMask(radius=0.6, percent=60, threshold=1))
        frames.append(im)
    frames[0].save(
        os.path.join(OUT, "tinkerrust.ico"),
        sizes=[f.size for f in frames],
        append_images=frames[1:],
    )
    small_img.resize((64, 64), Image.LANCZOS).save(os.path.join(OUT, "tinkerrust-small.png"))
    print("wrote", OUT)


if __name__ == "__main__":
    main()
