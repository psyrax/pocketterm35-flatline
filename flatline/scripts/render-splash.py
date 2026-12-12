"""Render the images of the flatline Plymouth theme (packaging/plymouth/flatline/).

Same tokens and fonts as the UI (crates/flatline-home/ui/theme.slint, ui/fonts/). The PNGs are
committed because the container build has no Pillow; run this again after changing the look:

    /opt/miniconda3/envs/flatline/bin/python -I scripts/render-splash.py [--preview dist/splash-preview.png]


"""
import math
import pathlib
import sys

from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = pathlib.Path(__file__).resolve().parent.parent
FONTS = ROOT / "crates/flatline-home/ui/fonts"
OUT = ROOT / "packaging/plymouth/flatline"

W, H = 640, 480
VOID = (10, 12, 24)
VOID2 = (17, 20, 42)
LINE = (42, 47, 82)
LINE_DIM = (26, 29, 56)
INK = (238, 241, 251)
INK_DIM = (125, 132, 173)
INK_FAINT = (73, 79, 120)
NEON = (255, 47, 146)

# The trace strip
TRACE_W, TRACE_H = 440, 96
TRACE_X, TRACE_Y = (W - TRACE_W) // 2, 262
FRAMES = 48


def font(name, size):
    return ImageFont.truetype(str(FONTS / name), size)


def background():
    img = Image.new("RGB", (W, H), VOID)
    # Soft radial lift in the middle
    glow = Image.new("L", (W, H), 0)
    ImageDraw.Draw(glow).ellipse((W * 0.1, H * 0.05, W * 0.9, H * 0.85), fill=255)
    glow = glow.filter(ImageFilter.GaussianBlur(120))
    img = Image.composite(Image.new("RGB", (W, H), VOID2), img, glow)
    d = ImageDraw.Draw(img)

    # Static scanlines first, so the wordmark stays crisp at 228 ppi
    for sy in range(0, H, 3):
        d.line((0, sy + 2, W, sy + 2), fill=VOID)

    # Corner brackets on the screen
    arm, t, m = 26, 3, 14
    for x0, y0, sx, sy in ((m, m, 1, 1), (W - m, m, -1, 1), (m, H - m, 1, -1), (W - m, H - m, -1, -1)):
        d.rectangle(sorted_box(x0, y0, x0 + sx * arm, y0 + sy * t), fill=NEON)
        d.rectangle(sorted_box(x0, y0, x0 + sx * t, y0 + sy * arm), fill=NEON)

    # Wordmark with a restrained glow (chrome only)
    title = font("chakra_petch_700.ttf", 64)
    text = "FLATLINE"
    tw = d.textlength(text, font=title) + 12 * (len(text) - 1)
    x, y = (W - tw) / 2, 128
    halo = Image.new("L", (W, H), 0)
    hd = ImageDraw.Draw(halo)
    cx = x
    for ch in text:
        hd.text((cx, y), ch, font=title, fill=110)
        cx += d.textlength(ch, font=title) + 12
    halo = halo.filter(ImageFilter.GaussianBlur(10))
    img = Image.composite(Image.new("RGB", (W, H), NEON), img, halo)
    d = ImageDraw.Draw(img)
    cx = x
    for ch in text:
        d.text((cx, y), ch, font=title, fill=INK)
        cx += d.textlength(ch, font=title) + 12

    # Rule under the wordmark, with a neon tick
    d.line((x, 214, x + tw, 214), fill=LINE, width=1)
    d.rectangle((x, 212, x + 40, 215), fill=NEON)

    # Trace frame: a thin box with chamfered corners
    bx0, by0, bx1, by1 = TRACE_X - 10, TRACE_Y - 8, TRACE_X + TRACE_W + 10, TRACE_Y + TRACE_H + 8
    c = 10
    d.line([(bx0 + c, by0), (bx1, by0), (bx1, by1 - c), (bx1 - c, by1), (bx0, by1), (bx0, by0 + c), (bx0 + c, by0)], fill=LINE_DIM, width=1)
    # Faint grid inside, like a monitor
    for gx in range(TRACE_X, TRACE_X + TRACE_W + 1, 40):
        d.line((gx, TRACE_Y, gx, TRACE_Y + TRACE_H), fill=(20, 23, 46))
    for gy in range(TRACE_Y, TRACE_Y + TRACE_H + 1, 24):
        d.line((TRACE_X, gy, TRACE_X + TRACE_W, gy), fill=(20, 23, 46))

    # Progress track
    d.line((TRACE_X, 408, TRACE_X + TRACE_W, 408), fill=LINE_DIM, width=2)

    return img


def sorted_box(x0, y0, x1, y1):
    return (min(x0, x1), min(y0, y1), max(x0, x1), max(y0, y1))


def subtitle(text):
    f = font("share_tech_mono_400.ttf", 16)
    probe = ImageDraw.Draw(Image.new("RGBA", (1, 1)))
    spacing = 3
    tw = int(sum(probe.textlength(ch, font=f) for ch in text) + spacing * (len(text) - 1)) + 4
    img = Image.new("RGBA", (tw, 22), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    cx = 2
    for ch in text:
        d.text((cx, 1), ch, font=f, fill=INK_DIM + (255,))
        cx += d.textlength(ch, font=f) + spacing
    return img


def ecg(u):
    """Height (-1..1) of the trace at u in 0..1: flat, one P-QRS-T beat around u=0.42, flat again."""
    def bump(c, w, a):
        return a * math.exp(-((u - c) / w) ** 2)
    return bump(0.30, 0.020, 0.12) + bump(0.40, 0.006, -0.18) + bump(0.42, 0.007, 1.0) + bump(0.44, 0.007, -0.35) + bump(0.56, 0.030, 0.22)


def trace_frame(i):
    """The sweep at step i: drawn up to the head, older parts fading, a bright head dot."""
    scale = 4  # draw big, downsample for smooth lines
    w, h = TRACE_W * scale, TRACE_H * scale
    img = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    head = (i + 1) / FRAMES
    mid = h * 0.58
    amp = h * 0.42
    pts = []
    steps = 600
    for k in range(steps + 1):
        u = k / steps
        if u > head:
            break
        pts.append((u * w, mid - ecg(u) * amp))
    for a, b in zip(pts, pts[1:]):
        age = head - b[0] / w  # 0 at the head
        alpha = max(0.0, 1.0 - age / 0.75)
        if alpha <= 0:
            continue
        d.line((a, b), fill=NEON + (int(255 * alpha),), width=2 * scale)
    if pts:
        hx, hy = pts[-1]
        r = 4 * scale
        d.ellipse((hx - r, hy - r, hx + r, hy + r), fill=INK + (255,))
    small = img.resize((TRACE_W, TRACE_H), Image.LANCZOS)
    # A little glow under the line (chrome, not data)
    glow = small.filter(ImageFilter.GaussianBlur(4))
    out = Image.alpha_composite(glow, small)
    return out


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    background().save(OUT / "background.png", optimize=True)
    subtitle("POCKETTERM // BOOT").save(OUT / "subtitle-boot.png", optimize=True)
    subtitle("POCKETTERM // SHUTTING DOWN").save(OUT / "subtitle-shutdown.png", optimize=True)
    Image.new("RGBA", (1, 2), NEON + (255,)).save(OUT / "progress.png")
    for i in range(FRAMES):
        trace_frame(i).save(OUT / f"trace-{i:02d}.png", optimize=True)
    print(f"wrote {3 + 1 + FRAMES} images to {OUT}")

    if "--preview" in sys.argv:
        path = pathlib.Path(sys.argv[sys.argv.index("--preview") + 1])
        img = Image.open(OUT / "background.png").convert("RGBA")
        sub = Image.open(OUT / "subtitle-boot.png")
        img.alpha_composite(sub, ((W - sub.width) // 2, 226))
        img.alpha_composite(Image.open(OUT / f"trace-{int(FRAMES * 0.62):02d}.png"), (TRACE_X, TRACE_Y))
        bar = Image.new("RGBA", (int(TRACE_W * 0.45), 2), NEON + (255,))
        img.alpha_composite(bar, (TRACE_X, 407))
        img.convert("RGB").save(path)
        print(f"preview: {path}")


if __name__ == "__main__":
    main()
