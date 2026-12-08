"""Test images for the thumbnail tests (src/thumbnails.rs): 640 x 400, the top left corner fully opaque red,
a semi-transparent stripe in the middle (PNG with alpha), the same image as JPEG and WebP.
Run once (needs Pillow): python tests/fixtures/make_images.py
"""
import os

from PIL import Image, ImageDraw

HERE = os.path.dirname(os.path.abspath(__file__))
W, H = 640, 400

img = Image.new("RGBA", (W, H), (40, 90, 160, 255))
d = ImageDraw.Draw(img)
d.rectangle([0, 0, 159, 99], fill=(220, 30, 30, 255))
for x in range(0, W, 40):
    d.line([(x, 100), (x, H)], fill=(240, 240, 240, 255), width=3)
d.rectangle([0, 180, W - 1, 220], fill=(255, 255, 255, 96))
img.save(os.path.join(HERE, "image.png"), optimize=True)
img.convert("RGB").save(os.path.join(HERE, "image.jpg"), quality=80)
img.save(os.path.join(HERE, "image.webp"), quality=80)
for name in ("image.png", "image.jpg", "image.webp"):
    print(name, os.path.getsize(os.path.join(HERE, name)))
