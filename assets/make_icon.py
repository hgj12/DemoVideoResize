"""Draws the app icon. Needs Pillow; run from this folder."""
from PIL import Image, ImageDraw

S = 4096
img = Image.new("RGBA", (S, S))
mask = Image.new("L", (S, S))
ImageDraw.Draw(mask).rounded_rectangle((400, 400, 3696, 3696), 740, fill=255)
gradient = Image.linear_gradient("L").resize((S, S))
fill = Image.composite(Image.new("RGBA", (S, S), "#3b3fc4"), Image.new("RGBA", (S, S), "#5aa2ff"), gradient)
img.paste(fill, mask=mask)
ImageDraw.Draw(img).polygon([(1560, 1250), (1560, 2846), (2900, 2048)], fill="white")
img = img.resize((1024, 1024), Image.LANCZOS)
img.save("icon-1024.png")
img.resize((256, 256), Image.LANCZOS).save("icon-256.png")
img.save("icon.ico", sizes=[(n, n) for n in (16, 32, 48, 64, 128, 256)])
