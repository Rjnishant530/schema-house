"""Render the SchemaHouse app icon (original artwork) to SVG, PNG, ICO and ICNS.

The geometry below is the single source of truth: it is written out as
`icon.svg` and rasterised with Pillow (4x supersampled, then downscaled), so
the vector and bitmap icons always match. Re-run after changing the design:

    python assets/icons/render_icons.py

Requires Python 3.9+ and Pillow (`pip install pillow`). Outputs land next to
this script. The design is a house roof over two linked schema tables.
"""

from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
CANVAS = 1024  # design grid (macOS icon template: 824px body inset 100px)
SUPERSAMPLE = 4

# Palette
BG_TOP = (43, 92, 230)  # #2B5CE6
BG_BOTTOM = (23, 52, 140)  # #17348C
WHITE = (255, 255, 255)
ACCENT = (255, 181, 71)  # #FFB547
ROW = (201, 214, 245)  # #C9D6F5

# Geometry (in 1024 design units)
BODY = (100, 100, 924, 924)
BODY_RADIUS = 185
ROOF = [(250, 478), (512, 258), (774, 478)]
ROOF_WIDTH = 60
CARDS = [(272, 512, 482, 772), (542, 512, 752, 772)]
CARD_RADIUS = 30
HEADER_HEIGHT = 64
ROWS = [(612, 0.78), (668, 0.62), (724, 0.70)]  # (y, fraction of inner width)
ROW_WIDTH = 22
ROW_INSET = 34
LINK = (482, 640, 542, 640)
LINK_WIDTH = 22


def hex_rgb(c):
    return "#%02X%02X%02X" % c


def write_svg(path: Path) -> None:
    x0, y0, x1, y1 = BODY
    parts = [
        '<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">',
        "  <title>SchemaHouse</title>",
        "  <defs>",
        '    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">',
        f'      <stop offset="0" stop-color="{hex_rgb(BG_TOP)}"/>',
        f'      <stop offset="1" stop-color="{hex_rgb(BG_BOTTOM)}"/>',
        "    </linearGradient>",
        "  </defs>",
        f'  <rect x="{x0}" y="{y0}" width="{x1 - x0}" height="{y1 - y0}" rx="{BODY_RADIUS}" fill="url(#bg)"/>',
        "  <polyline points=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" "
        'stroke-linecap="round" stroke-linejoin="round"/>'.format(
            " ".join(f"{x},{y}" for x, y in ROOF), hex_rgb(WHITE), ROOF_WIDTH
        ),
        f'  <line x1="{LINK[0]}" y1="{LINK[1]}" x2="{LINK[2]}" y2="{LINK[3]}" '
        f'stroke="{hex_rgb(ACCENT)}" stroke-width="{LINK_WIDTH}"/>',
    ]
    for cx0, cy0, cx1, cy1 in CARDS:
        w, h = cx1 - cx0, cy1 - cy0
        clip = f"card{cx0}"
        parts += [
            f'  <clipPath id="{clip}"><rect x="{cx0}" y="{cy0}" width="{w}" height="{h}" rx="{CARD_RADIUS}"/></clipPath>',
            f'  <rect x="{cx0}" y="{cy0}" width="{w}" height="{h}" rx="{CARD_RADIUS}" fill="{hex_rgb(WHITE)}"/>',
            f'  <rect x="{cx0}" y="{cy0}" width="{w}" height="{HEADER_HEIGHT}" '
            f'fill="{hex_rgb(ACCENT)}" clip-path="url(#{clip})"/>',
        ]
        inner = w - 2 * ROW_INSET
        for y, frac in ROWS:
            rx0 = cx0 + ROW_INSET
            rx1 = rx0 + round(inner * frac)
            parts.append(
                f'  <line x1="{rx0}" y1="{y}" x2="{rx1}" y2="{y}" stroke="{hex_rgb(ROW)}" '
                f'stroke-width="{ROW_WIDTH}" stroke-linecap="round"/>'
            )
    parts.append("</svg>")
    path.write_text("\n".join(parts) + "\n", encoding="utf-8")


def s(v):
    return round(v * SUPERSAMPLE)


def round_line(draw, p0, p1, width, fill):
    draw.line([(s(p0[0]), s(p0[1])), (s(p1[0]), s(p1[1]))], fill=fill, width=s(width))
    r = s(width) / 2
    for x, y in (p0, p1):
        draw.ellipse([s(x) - r, s(y) - r, s(x) + r, s(y) + r], fill=fill)


def render_master() -> Image.Image:
    size = CANVAS * SUPERSAMPLE
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))

    # Background: vertical gradient masked by a rounded square.
    x0, y0, x1, y1 = BODY
    grad = Image.new("RGBA", (size, size))
    gdraw = ImageDraw.Draw(grad)
    top, bottom = s(y0), s(y1)
    for y in range(size):
        t = min(max((y - top) / (bottom - top), 0.0), 1.0)
        color = tuple(round(a + (b - a) * t) for a, b in zip(BG_TOP, BG_BOTTOM)) + (255,)
        gdraw.line([(0, y), (size, y)], fill=color)
    mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        [s(x0), s(y0), s(x1), s(y1)], radius=s(BODY_RADIUS), fill=255
    )
    img.paste(grad, (0, 0), mask)

    draw = ImageDraw.Draw(img)
    # Roof chevron with round caps and join.
    for a, b in zip(ROOF, ROOF[1:]):
        round_line(draw, a, b, ROOF_WIDTH, WHITE)
    # Relationship link between the two tables (drawn under the cards).
    draw.line([(s(LINK[0]), s(LINK[1])), (s(LINK[2]), s(LINK[3]))], fill=ACCENT, width=s(LINK_WIDTH))

    for cx0, cy0, cx1, cy1 in CARDS:
        box = [s(cx0), s(cy0), s(cx1), s(cy1)]
        draw.rounded_rectangle(box, radius=s(CARD_RADIUS), fill=WHITE)
        # Header band: rounded top corners only, clipped to the card shape.
        header = Image.new("L", (size, size), 0)
        hdraw = ImageDraw.Draw(header)
        hdraw.rounded_rectangle(box, radius=s(CARD_RADIUS), fill=255)
        hdraw.rectangle([0, s(cy0 + HEADER_HEIGHT), size, size], fill=0)
        img.paste(Image.new("RGBA", (size, size), ACCENT + (255,)), (0, 0), header)
        draw = ImageDraw.Draw(img)
        inner = (cx1 - cx0) - 2 * ROW_INSET
        for y, frac in ROWS:
            rx0 = cx0 + ROW_INSET
            rx1 = rx0 + round(inner * frac)
            round_line(draw, (rx0, y), (rx1, y), ROW_WIDTH, ROW)

    return img.resize((CANVAS, CANVAS), Image.Resampling.LANCZOS)


def main() -> None:
    write_svg(HERE / "icon.svg")
    master = render_master()

    pngs = {
        "icon.png": 1024,
        "512x512.png": 512,
        "256x256.png": 256,
        "128x128@2x.png": 256,
        "128x128.png": 128,
        "64x64.png": 64,
        "32x32.png": 32,
    }
    for name, px in pngs.items():
        out = master if px == CANVAS else master.resize((px, px), Image.Resampling.LANCZOS)
        out.save(HERE / name, optimize=True)

    master.save(
        HERE / "icon.ico",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )
    # Pillow writes PNG-based ICNS entries (16 through 1024, incl. @2x variants).
    master.save(HERE / "icon.icns")


if __name__ == "__main__":
    main()
