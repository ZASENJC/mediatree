"""生成对照图片：原图、Python 版 covers.py / main.py 处理后的参考图和 manifest.json。

用法：python generate.py <输出目录>
"""

import io
import json
import random
import sys
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter

SIZES = [
    (500, 750),
    (501, 752),
    (780, 1170),
    (1000, 1500),
    (1920, 1080),
    (37, 51),
    (2000, 3000),
    (1333, 777),
]
# 单像素的边、奇数边、比一个 8×8 块还小的图片。
EDGES = [(1, 1), (1, 60), (60, 1), (1, 901), (901, 1), (7, 9), (17, 5), (501, 751), (999, 3)]
HIGH_BIT = ("I;16", "F")


def photo(size, seed):
    """有大块渐变、边缘和少量噪点，接近剧照。"""
    rng = random.Random(seed)
    small = Image.new("RGB", (9, 13))
    small.putdata([tuple(rng.randrange(256) for _ in range(3)) for _ in range(9 * 13)])
    picture = small.resize(size, Image.BICUBIC)
    draw = ImageDraw.Draw(picture)
    w, h = size
    for _ in range(12):
        x, y, r = rng.randrange(w), rng.randrange(h), rng.randrange(2, max(3, w // 4))
        color = tuple(rng.randrange(256) for _ in range(3))
        draw.ellipse((x - r, y - r, x + r, y + r), fill=color)
    noise = Image.merge("RGB", [Image.effect_noise(size, 14)] * 3)
    picture = picture.filter(ImageFilter.GaussianBlur(1.2))
    return ImageChops.add(picture, noise, scale=1, offset=-128)


def poster(size, seed):
    """文字和细线，接近海报。"""
    rng = random.Random(seed)
    picture = Image.linear_gradient("L").resize(size).convert("RGB")
    draw = ImageDraw.Draw(picture)
    w, h = size
    for row in range(8):
        color = tuple(rng.randrange(256) for _ in range(3))
        at = (w // 20, row * h // 8)
        draw.text(at, f"MediaTree {rng.randrange(10**6)}", fill=color, font_size=max(8, w // (6 + row)))
        draw.line((0, row * h // 8, w, h - row * h // 9), fill=color, width=max(1, w // 200))
    return picture


def fractal(size, seed):
    picture = Image.effect_mandelbrot(size, (-2 + seed % 5 / 10, -1.2, 0.8, 1.2), 100)
    return Image.merge("RGB", (picture, picture.transpose(Image.FLIP_TOP_BOTTOM), picture.rotate(180)))


def with_alpha(picture, mode):
    picture = picture.convert("RGB" if mode == "RGBA" else "L")
    picture.putalpha(Image.linear_gradient("L").resize(picture.size))
    return picture


def high_bit(picture, mode):
    wide = picture.convert("L").convert("I").point(lambda value: value * 257)
    return wide.convert(mode)


def in_mode(picture, mode):
    if mode in ("RGBA", "LA"):
        return with_alpha(picture, mode)
    if mode in HIGH_BIT:
        return high_bit(picture, mode)
    if mode == "P+t":
        picture = picture.quantize(200)
        picture.info["transparency"] = 3
        return picture
    return picture.quantize(256) if mode == "P" else picture.convert(mode)


def encodings():
    for mode in ("RGB", "L", "CMYK"):
        yield mode, "JPEG", {"quality": 90}
        yield mode, "JPEG", {"quality": 85, "progressive": True}
    for sampling in ("4:4:4", "4:2:2", "4:2:0"):
        yield "RGB", "JPEG", {"quality": 92, "subsampling": sampling}
    rotated = Image.Exif()
    rotated[0x0112] = 6
    yield "RGB", "JPEG", {"quality": 90, "exif": rotated}
    for mode in ("RGB", "RGBA", "L", "LA", "P", "P+t", "1", "I;16"):
        yield mode, "PNG", {}
    for mode in ("RGB", "RGBA"):
        yield mode, "WEBP", {"quality": 85}
        yield mode, "WEBP", {"lossless": True}
    yield "P", "GIF", {}
    yield "P+t", "GIF", {}
    for mode in ("RGB", "L", "P", "1"):
        yield mode, "BMP", {}
    for mode in ("RGB", "RGBA", "L", "CMYK", "P"):
        yield mode, "TIFF", {}
    yield "RGB", "TIFF", {"compression": "tiff_lzw"}
    yield "RGB", "PPM", {}
    yield "RGB", "AVIF", {"quality": 80}
    yield "RGBA", "AVIF", {"quality": 80}


def edge_encodings():
    for sampling in ("4:4:4", "4:2:0"):
        yield "RGB", "JPEG", {"quality": 90, "subsampling": sampling}
    for mode in ("L", "CMYK"):
        yield mode, "JPEG", {"quality": 90}
    for mode in ("RGB", "RGBA", "L", "P"):
        yield mode, "PNG", {}


def animated(picture, form):
    later = [picture.rotate(90 * turn).convert("RGB") for turn in (1, 2)]
    out = io.BytesIO()
    picture.save(out, form, save_all=True, append_images=later, duration=100)
    return out.getvalue()


def downloaded(raw, width):
    """covers.py:download_and_compress_cover / download_and_cache_still"""
    picture = Image.open(io.BytesIO(raw))
    if picture.mode in ("RGBA", "P"):
        picture = picture.convert("RGB")
    w, h = picture.size
    if w > width:
        picture = picture.resize((width, int(h * (width / w))), Image.LANCZOS)
    return picture


def uploaded(raw):
    """main.py:api_movie_change_cover"""
    return Image.open(io.BytesIO(raw)).convert("RGB")


RECIPES = {
    "cover": (lambda raw: downloaded(raw, 500), {"quality": 80, "optimize": True}),
    "still": (lambda raw: downloaded(raw, 300), {"quality": 75, "optimize": True}),
    "upload": (uploaded, {"quality": 80}),
}


def sources():
    kinds = (photo, poster, fractal)
    turn = 0
    for mode, form, options in encodings():
        for size in SIZES:
            kind = kinds[turn % 3]
            out = io.BytesIO()
            in_mode(kind(size, turn), mode).save(out, form, **options)
            turn += 1
            yield f"{form}-{mode}-{size[0]}x{size[1]}-{kind.__name__}", mode, out.getvalue()
    for form in ("GIF", "PNG", "WEBP"):
        for size in SIZES[:4]:
            turn += 1
            yield f"{form}-animated-{size[0]}x{size[1]}", "RGB", animated(photo(size, turn), form)


    for mode, form, options in edge_encodings():
        for size in EDGES:
            kind = kinds[turn % 2]
            out = io.BytesIO()
            in_mode(kind(size, turn), mode).save(out, form, **options)
            turn += 1
            yield f"{form}-{mode}-{size[0]}x{size[1]}-{kind.__name__}-edge", mode, out.getvalue()


def main():
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    manifest = []
    for number, (name, mode, raw) in enumerate(sources()):
        source = f"{number:03}.src"
        (out / source).write_bytes(raw)
        for recipe, (process, options) in RECIPES.items():
            entry = {"name": name, "mode": mode, "source": source, "recipe": recipe, "reference": None}
            reference, exact = f"{number:03}.{recipe}.jpg", f"{number:03}.{recipe}.exact.png"
            try:
                picture = process(raw)
                picture.save(out / reference, "JPEG", **options)
            except (OSError, ValueError) as error:
                entry["error"] = str(error)
            else:
                entry["reference"] = reference
                if picture.mode == "CMYK":
                    # 由 Pillow 转成 RGB 再比较；另存压缩之前的画面，用来判断哪一方更接近原样。
                    Image.open(out / reference).convert("RGB").save(out / f"{reference}.png")
                    picture.convert("RGB").save(out / exact)
                    entry |= {"reference": f"{reference}.png", "exact": exact}
            manifest.append(entry)
    (out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=1))
    print(len(manifest), "comparisons")


main()
