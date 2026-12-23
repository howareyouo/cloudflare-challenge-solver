"""生成 cf-serve 托盘图标 images/cf-serve.ico (多尺寸 PNG 压缩 ico).

视觉沿用 autoalow-proxy/hub/web/favicon.svg 的语言: 深色圆角底 + 琥珀色图形,
这里换成云朵 + 对勾, 对应 cf-serve 的 Cloudflare 挑战求解.
"""
import io
import struct
from pathlib import Path

from PIL import Image, ImageDraw

UNIT = 16
SIZES = (16, 20, 24, 32, 48, 64, 256)
BG = (0x17, 0x16, 0x15, 255)
FG = (0xE8, 0xA6, 0x56, 255)
BORDER = (0xFF, 0xF1, 0xE0, 41)


def draw_icon(canvas=64 * UNIT):
    s = canvas / 64
    image = Image.new("RGBA", (canvas, canvas), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)

    def rect(x, y, w, h):
        return [x * s, y * s, (x + w) * s, (y + h) * s]

    draw.rounded_rectangle(rect(0, 0, 64, 64), radius=14 * s, fill=BG)
    draw.rounded_rectangle(rect(0.8, 0.8, 62.4, 62.4), radius=13.2 * s, outline=BORDER, width=round(1.2 * s))

    cloud = Image.new("L", (canvas, canvas), 0)
    cdraw = ImageDraw.Draw(cloud)
    cdraw.rounded_rectangle(rect(10, 30, 44, 16), radius=8 * s, fill=255)
    for cx, cy, r in ((19, 34, 9), (31, 27, 12.5), (44, 35, 9.5)):
        cdraw.ellipse([(cx - r) * s, (cy - r) * s, (cx + r) * s, (cy + r) * s], fill=255)
    image.paste(FG, mask=cloud)

    check = Image.new("L", (canvas, canvas), 0)
    kdraw = ImageDraw.Draw(check)
    points = [(22, 33), (29, 40), (42, 24)]
    width = round(5.2 * s)
    kdraw.line([(x * s, y * s) for x, y in points], fill=255, width=width, joint="curve")
    for x, y in points:
        kdraw.ellipse([(x * s - width / 2), (y * s - width / 2), (x * s + width / 2), (y * s + width / 2)], fill=255)
    image.paste(BG, mask=check)
    return image


def pack_ico(images, path):
    blobs = []
    for image in images:
        stream = io.BytesIO()
        image.save(stream, format="PNG", optimize=True)
        blobs.append((image.width, stream.getvalue()))
    header = struct.pack("<HHH", 0, 1, len(blobs))
    offset = 6 + 16 * len(blobs)
    entries = b""
    data = b""
    for size, blob in blobs:
        dimension = 0 if size >= 256 else size
        entries += struct.pack("<BBBBHHII", dimension, dimension, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
        data += blob
    path.write_bytes(header + entries + data)


def main():
    root = Path(__file__).resolve().parent.parent
    master = draw_icon()
    images = [master.resize((size, size), Image.Resampling.LANCZOS) for size in SIZES]
    target = root / "images" / "cf-serve.ico"
    pack_ico(images, target)
    print(f"wrote {target} ({target.stat().st_size} bytes, sizes {SIZES})")
    preview = root / "target" / "cf-serve-icon-preview.png"
    preview.parent.mkdir(exist_ok=True)
    strip = Image.new("RGBA", (16 + 32 + 64 + 24, 72), (240, 240, 240, 255))
    x = 4
    for size in (16, 32, 64):
        tile = master.resize((size, size), Image.Resampling.LANCZOS)
        strip.paste(tile, (x, 72 - size - 4), tile)
        x += size + 6
    strip.save(preview)


if __name__ == "__main__":
    main()
