"""Spike tool for docs/jp2-range-requests.md (step 3): write a JP2 holding only tiles [tx0..tx1]x[ty0..ty1], first K tile-parts each.

Usage: python3 -I scripts/jp2/subset.py IN.jp2 OUT.jp2 tx0 ty0 tx1 ty1 K MODE
MODE=rewrite: SIZ moved to the tile-aligned sub-grid, Isot renumbered.
MODE=drop:    SIZ unchanged, other tiles simply absent.
"""
import struct, sys

src, dst = sys.argv[1], sys.argv[2]
tx0, ty0, tx1, ty1, keep = map(int, sys.argv[3:8])
mode = sys.argv[8]
data = open(src, "rb").read()

off = 0
while True:
    size, kind = struct.unpack(">I4s", data[off:off + 8])
    hdr = 8
    if size == 1:
        size, hdr = struct.unpack(">Q", data[off + 8:off + 16])[0], 16
    if kind == b"jp2c":
        box_start, cs = off, off + hdr
        break
    off += size
prefix = bytearray(data[:box_start])

p = cs + 2
main = bytearray(data[cs:cs + 2])
siz = None
while struct.unpack(">H", data[p:p + 2])[0] != 0xFF90:
    marker, length = struct.unpack(">HH", data[p:p + 4])
    seg = bytearray(data[p:p + 2 + length])
    if marker == 0xFF51:
        siz = len(main)
    if marker != 0xFF55:  # drop TLM
        main += seg
    p += 2 + length

# SIZ: FF51 Lsiz Rsiz Xsiz Ysiz XOsiz YOsiz XTsiz YTsiz XTOsiz YTOsiz Csiz
_, _, rsiz, X, Y, XO, YO, XT, YT, XTO, YTO = struct.unpack(">HHHIIIIIIII", main[siz:siz + 38])
ntx = -(-(X - XTO) // XT)
nx0, ny0 = XTO + tx0 * XT, YTO + ty0 * YT
nX, nY = min(X, XTO + (tx1 + 1) * XT), min(Y, YTO + (ty1 + 1) * YT)
nw = tx1 - tx0 + 1
if mode == "rewrite":
    struct.pack_into(">IIIIIIII", main, siz + 6, nX, nY, max(XO, nx0), max(YO, ny0), XT, YT, nx0, ny0)

out = bytearray(main)
kept = 0
while p + 12 <= len(data):
    if data[p:p + 2] == b"\xff\x93":  # Kakadu: empty tile-part with Psot=12 omits its SOD
        p += 2
        continue
    if data[p:p + 2] != b"\xff\x90":
        break
    _, lsot, isot, psot, tpsot, tnsot = struct.unpack(">HHHIBB", data[p:p + 12])
    if psot == 0:
        psot = len(data) - 2 - p
    tx, ty = isot % ntx, isot // ntx
    if tx0 <= tx <= tx1 and ty0 <= ty <= ty1 and tpsot < keep:
        part = bytearray(data[p:p + psot])
        if mode == "rewrite":
            struct.pack_into(">H", part, 4, (ty - ty0) * nw + (tx - tx0))
        part[11] = keep
        out += part
        kept += psot
    p += psot
out += b"\xff\xd9"

# Keep the jp2h image header box (ihdr) consistent with the new size.
if mode == "rewrite":
    i = prefix.find(b"ihdr")
    struct.pack_into(">II", prefix, i + 4, nY - max(YO, ny0), nX - max(XO, nx0))
box = struct.pack(">I4s", 8 + len(out), b"jp2c") + out
open(dst, "wb").write(prefix + box)
print(f"{mode}: tiles x{tx0}-{tx1} y{ty0}-{ty1}, K={keep}: {kept/1024:.0f} KB of {len(data)/1024:.0f} KB; "
      f"image {nX-max(XO,nx0)}x{nY-max(YO,ny0)} at ({nx0},{ny0})" if mode=="rewrite" else
      f"{mode}: {kept/1024:.0f} KB of {len(data)/1024:.0f} KB")
