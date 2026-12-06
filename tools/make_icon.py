"""Draws the Eraseium icon (a sheet feeding into a shredder, cut into strips) with no dependencies.
Writes assets/eraseium.ico (PNG-compressed, 16-256 px) and assets/icon64.rgba (raw, for the window icon).
Run: python tools/make_icon.py"""
import struct, zlib, os

SS = 4  # supersampling per axis

def rrect(x, y, x0, y0, x1, y1, r):
    if x < x0 or x > x1 or y < y0 or y > y1:
        return False
    cx = min(max(x, x0 + r), x1 - r)
    cy = min(max(y, y0 + r), y1 - r)
    return (x - cx) ** 2 + (y - cy) ** 2 <= r * r

def lerp(a, b, t):
    t = max(0.0, min(1.0, t))
    return tuple(a[i] + (b[i] - a[i]) * t for i in range(3))

def over(dst, rgb, a):
    """Composite colour rgb with alpha a over dst = (r,g,b,A) (non-premultiplied, 0-255 / 0-1)."""
    r, g, b, A = dst
    oa = a + A * (1 - a)
    if oa <= 0:
        return (0, 0, 0, 0.0)
    return tuple((rgb[k] * a + dst[k] * A * (1 - a)) / oa for k in range(3)) + (oa,)

BLACK, RED = (10, 10, 12), (232, 69, 60)
BARS = [0.22, 0.14, 0.27, 0.10, 0.24, 0.16, 0.20]  # strips hanging below the slot
BAR_W, BAR_GAP, BAR_X0, BAR_Y0 = 0.045, 0.0142, 0.30, 0.615

def sample(x, y):
    """RGBA (r,g,b 0-255, a 0-255) at unit-square point (x,y): a glassy squircle, a sheet, strips fading away."""
    n = 5.0
    if abs(x - 0.5) ** n + abs(y - 0.5) ** n > 0.46 ** n:
        return (0, 0, 0, 0)
    px = (0, 0, 0, 0.0)
    px = over(px, BLACK, 1.0)
    # red outlined sheet with a folded top-right corner
    fold, st = 0.09, 0.014
    u, v = x - (0.70 - fold), y - 0.14
    in_corner = 0 < u <= fold and 0 <= v < fold
    outer = rrect(x, y, 0.30, 0.14, 0.70, 0.565, 0.035) and not (in_corner and u > v)
    inner = rrect(x, y, 0.30 + st, 0.14 + st, 0.70 - st, 0.565 - st, 0.022) and not (x > 0.70 - fold - 0.02 and y < 0.14 + fold + 0.02)
    if outer and not inner:
        px = over(px, RED, 1.0)
    # the fold itself: two thin lines
    if (abs(x - (0.70 - fold)) <= st / 2 and 0.14 <= y <= 0.14 + fold) or (abs(y - (0.14 + fold)) <= st / 2 and 0.70 - fold <= x <= 0.70):
        px = over(px, RED, 1.0)
    for ly, lx1 in ((0.27, 0.62), (0.35, 0.62), (0.43, 0.52)):
        if 0.37 <= x <= lx1 and ly <= y <= ly + 0.022:
            px = over(px, RED, 0.5)
    # slot: one solid red line
    if 0.20 <= x <= 0.80 and abs(y - 0.588) <= 0.008:
        px = over(px, RED, 1.0)
    # strips hanging below the slot, dissolving as they fall
    for i, ln in enumerate(BARS):
        x0 = BAR_X0 + i * (BAR_W + BAR_GAP)
        y1 = BAR_Y0 + ln
        if rrect(x, y, x0, BAR_Y0 - 0.02, x0 + BAR_W, y1, BAR_W / 2) and y >= BAR_Y0:
            fade = 1.0 - 0.95 * (y - BAR_Y0) / max(ln, 1e-6)
            px = over(px, RED, max(0.0, fade) ** 1.3)
    r, g, b, A = px
    return (r, g, b, A * 255)

def render(size):
    px = bytearray()
    n = SS * SS
    for j in range(size):
        px.append(0)  # PNG filter: none
        for i in range(size):
            r = g = b = a = 0.0
            for sj in range(SS):
                for si in range(SS):
                    cr, cg, cb, ca = sample((i + (si + 0.5) / SS) / size, (j + (sj + 0.5) / SS) / size)
                    r += cr * ca; g += cg * ca; b += cb * ca; a += ca
            if a:
                px += bytes((round(r / a), round(g / a), round(b / a), round(a / n)))
            else:
                px += b"\0\0\0\0"
    return bytes(px), size

def png(raw, size):
    def chunk(t, d):
        c = struct.pack(">I", len(d)) + t + d
        return c + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))

def main():
    out = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets")
    os.makedirs(out, exist_ok=True)
    sizes = [16, 24, 32, 48, 64, 128, 256]
    imgs = []
    for s in sizes:
        raw, _ = render(s)
        imgs.append((s, png(raw, s)))
        if s == 64:
            rgba = b"".join(raw[1 + y * (1 + 4 * s): (y + 1) * (1 + 4 * s)] for y in range(s))
            open(os.path.join(out, "icon64.rgba"), "wb").write(rgba)
    hdr = struct.pack("<HHH", 0, 1, len(imgs))
    off = 6 + 16 * len(imgs)
    ent = b""
    for s, data in imgs:
        ent += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(data), off)
        off += len(data)
    open(os.path.join(out, "eraseium.ico"), "wb").write(hdr + ent + b"".join(d for _, d in imgs))
    open(os.path.join(out, "icon256.png"), "wb").write(imgs[-1][1])

main()
