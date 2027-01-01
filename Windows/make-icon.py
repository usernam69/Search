# The app's icon, drawn rather than exported: a magnifying glass on a plate, the
# same shape as setup's mark in src/internal.rs (64 units square).
#
# A Windows .ico holds several sizes in one file, so each is drawn at its own
# size.
#
#   python make-icon.py            writes res/search.ico

from PIL import Image, ImageDraw
import os


def draw(size):
    s = 4  # draw large, scale down: cheap antialiasing at 16 px
    W = size * s
    img = Image.new("RGBA", (W, W), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    ink, white = (10, 10, 10, 255), (255, 255, 255, 255)

    # The plate sits inside a rounded square with air around it. Windows icons
    # fill more of their box, so the air is small.
    plate = W * 0.92
    off = (W - plate) / 2
    d.rounded_rectangle([off, off, off + plate, off + plate], radius=plate * 0.22, fill=white)

    u = plate * 0.80 / 64  # one unit of the mark
    o = off + plate * 0.10
    at = lambda v: o + v * u
    stroke = 8 * u
    # The lens: Pillow draws an outline inward from the box.
    r = 18 * u + stroke / 2
    d.ellipse([at(27) - r, at(27) - r, at(27) + r, at(27) + r], outline=ink, width=round(stroke))
    # The handle, with round ends.
    d.line([at(40), at(40), at(55), at(55)], fill=ink, width=round(stroke))
    for x in (40, 55):
        d.ellipse([at(x) - stroke / 2, at(x) - stroke / 2, at(x) + stroke / 2, at(x) + stroke / 2], fill=ink)

    return img.resize((size, size), Image.LANCZOS)


if __name__ == "__main__":
    here = os.path.dirname(os.path.abspath(__file__))
    out = os.path.join(here, "res", "search.ico")
    sizes = [16, 24, 32, 48, 64, 128, 256]
    imgs = [draw(n) for n in sizes]
    imgs[-1].save(out, format="ICO", sizes=[(n, n) for n in sizes], append_images=imgs[:-1])
    print("wrote", out)
