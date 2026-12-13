#!/usr/bin/env python3
"""Inspect an 8-bit RGB PNG written by `latent render`.

Stdlib only, so it can run anywhere the tests run. Used to check that a rendered fixture
actually contains the colours the fixture asked for -- i.e. that the CFA pattern was read
correctly and the colour pipeline did not rotate or collapse channels.
"""
import struct
import sys
import zlib


def read_png(path):
    with open(path, "rb") as f:
        data = f.read()
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
    pos = 8
    idat = b""
    width = height = depth = colour = None
    while pos < len(data):
        length = struct.unpack(">I", data[pos : pos + 4])[0]
        kind = data[pos + 4 : pos + 8]
        body = data[pos + 8 : pos + 8 + length]
        if kind == b"IHDR":
            width, height, depth, colour = struct.unpack(">IIBB", body[:10])
        elif kind == b"IDAT":
            idat += body
        elif kind == b"IEND":
            break
        pos += 12 + length
    assert depth == 8, f"expected 8-bit PNG, got {depth}"
    assert colour == 2, f"expected RGB, got colour type {colour}"
    raw = zlib.decompress(idat)
    stride = width * 3
    rows = []
    p = 0
    prev = bytearray(stride)
    for _ in range(height):
        filt = raw[p]
        p += 1
        line = bytearray(raw[p : p + stride])
        p += stride
        # Undo the PNG scanline filters so any writer path can be inspected.
        for i in range(stride):
            a = line[i - 3] if i >= 3 else 0
            b = prev[i]
            c = prev[i - 3] if i >= 3 else 0
            if filt == 0:
                pass
            elif filt == 1:
                line[i] = (line[i] + a) & 0xFF
            elif filt == 2:
                line[i] = (line[i] + b) & 0xFF
            elif filt == 3:
                line[i] = (line[i] + ((a + b) >> 1)) & 0xFF
            elif filt == 4:
                pp = b
                ppa = a
                ppc = c
                base = ppa + pp - ppc
                pa, pb, pc = abs(base - ppa), abs(base - pp), abs(base - ppc)
                pr = ppa if (pa <= pb and pa <= pc) else (pp if pb <= pc else ppc)
                line[i] = (line[i] + pr) & 0xFF
            else:
                raise AssertionError(f"unknown PNG filter {filt}")
        rows.append(line)
        prev = line
    assert p == len(raw), f"trailing data: consumed {p} of {len(raw)}"
    return width, height, rows


def px(rows, x, y):
    r = rows[y]
    return (r[x * 3], r[x * 3 + 1], r[x * 3 + 2])


def main():
    path = sys.argv[1]
    width, height, rows = read_png(path)
    print(f"{path}: {width}x{height} RGB8")
    third = width // 3
    probes = [
        ("left third", third // 2),
        ("middle third", third + third // 2),
        ("right third", 2 * third + third // 2),
    ]
    for name, x in probes:
        r, g, b = px(rows, x, height // 2)
        print(f"  {name:14} x={x:5}  R={r:3} G={g:3} B={b:3}")
    if len(sys.argv) > 2:
        for spec in sys.argv[2:]:
            x, y = (int(v) for v in spec.split(","))
            print(f"  ({x},{y}) -> {px(rows, x, y)}")


if __name__ == "__main__":
    main()
