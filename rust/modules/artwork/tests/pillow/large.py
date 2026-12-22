"""生成 5000 万像素的图片和一张超过上限的图片，用来测内存峰值。

用法：python large.py <输出目录>
"""

import sys
from pathlib import Path

from PIL import Image

SIZE = (8000, 6250)

out = Path(sys.argv[1])
ramp = Image.linear_gradient("L").resize(SIZE)
colour = Image.merge("RGB", (ramp, ramp.transpose(Image.FLIP_LEFT_RIGHT), ramp))
colour.save(out / "baseline.jpg", quality=90)
# 渐进式要先存下全部系数，不抽样时最多。
colour.save(out / "progressive.jpg", quality=90, progressive=True, subsampling="4:4:4")
colour.resize((4000, 3000)).save(out / "medium.jpg", quality=90, progressive=True)
colour.convert("CMYK").save(out / "cmyk.jpg", quality=90)
rgba = colour.convert("RGBA")
rgba.save(out / "rgba.png", compress_level=1)
rgba.save(out / "rgba.webp", quality=90, method=0)
rgba.save(out / "rgba.tif", compression="tiff_lzw")
colour.quantize(64).save(out / "indexed.gif")
ramp.convert("I;16").save(out / "grey16.png", compress_level=1)
Image.new("L", (40000, 40000)).save(out / "bomb.png")
