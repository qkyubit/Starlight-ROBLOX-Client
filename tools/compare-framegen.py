"""Checks a frame dump taken with frame generation on (STARLIGHT_DUMP_AT): compare-framegen.py <X.ppm> <out-prefix>
How much of the frame equals the scene picture DLSS was given (everything but the interface should, with no whole-frame
effects profile on), and how far the made-up picture is from the frame. Writes <out-prefix>-frame/-made/-diff.png at half size."""
import sys, zlib, struct
base, out = sys.argv[1], sys.argv[2]
def load(p):
    d = open(p, "rb").read().split(b"\n", 3); w, h = map(int, d[1].split()); px = d[3]
    rows = []
    for y in range(0, h, 2):
        r = px[y*w*3:(y+1)*w*3]; o = bytearray(w // 2 * 3)
        for c in range(3): o[c::3] = r[c::6][:w // 2]
        rows.append(bytes(o))
    return w // 2, len(rows), b"".join(rows)
def save(p, w, h, a, n=3):
    raw = b"".join(b"\0" + a[y*w*n:(y+1)*w*n] for y in range(h)); c = lambda t, x: struct.pack(">I", len(x)) + t + x + struct.pack(">I", zlib.crc32(t + x))
    open(p, "wb").write(b"\x89PNG\r\n\x1a\n" + c(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2 if n == 3 else 0, 0, 0, 0)) + c(b"IDAT", zlib.compress(raw, 1)) + c(b"IEND", b""))
(w, h, f), (_, _, m), (_, _, s) = (load(base + e) for e in ("", ".made.ppm", ".world.ppm"))
def diff(a, b):
    d = bytes(map(abs, map(int.__sub__, a, b))); return bytes(map(max, d[0::3], d[1::3], d[2::3]))
d, e = diff(f, s), diff(m, f); n = len(d)
share = lambda t: 100 * sum(1 for x in d if x <= t) / n
print("frame vs world, pixels within 0/1/2/8: %.1f %.1f %.1f %.1f %%" % (share(0), share(1), share(2), share(8)))
q = lambda v, p: sorted(v)[int((len(v) - 1) * p)] if v else -1
ui = [y for x, y in zip(d, e) if x > 24]; rest = [y for x, y in zip(d, e) if x <= 24]
print("UI pixels %.2f%%: made vs frame median %d, 95%% %d; elsewhere median %d, 95%% %d" % (100 * len(ui) / n, q(ui, .5), q(ui, .95), q(rest, .5), q(rest, .95)))
save(out + "-frame.png", w, h, f); save(out + "-made.png", w, h, m); save(out + "-diff.png", w, h, bytes(min(255, x * 16) for x in d), 1)
