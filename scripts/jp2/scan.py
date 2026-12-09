"""Summarise a JP2/J2K codestream's layout: tiles, progression, tile-parts, TLM/PLT.

Usage: python3 -I scripts/jp2/scan.py FILE...
"""
import struct
import sys

PROG = {0: "LRCP", 1: "RLCP", 2: "RPCL", 3: "PCRL", 4: "CPRL"}


def codestream(data):
    if data[:4] == b"\xff\x4f\xff\x51":
        return 0
    off = 0
    while off + 8 <= len(data):
        size, kind = struct.unpack(">I4s", data[off:off + 8])
        hdr = 8
        if size == 1:
            size = struct.unpack(">Q", data[off + 8:off + 16])[0]
            hdr = 16
        if kind == b"jp2c":
            return off + hdr
        if size == 0:
            break
        off += size
    raise ValueError("no jp2c box")


def scan(path):
    data = open(path, "rb").read()
    cs = codestream(data)
    p = cs + 2
    info = {"file": path.split("/")[-1], "bytes": len(data), "tlm": False, "plt": 0}
    while True:
        marker = struct.unpack(">H", data[p:p + 2])[0]
        if marker == 0xFF90:  # first SOT: end of main header
            break
        length = struct.unpack(">H", data[p + 2:p + 4])[0]
        seg = data[p + 4:p + 2 + length]
        if marker == 0xFF51:  # SIZ
            _, xs, ys, xo, yo, xt, yt, xto, yto, comps = struct.unpack(">HIIIIIIIIH", seg[:36])
            info.update(size=f"{xs - xo}x{ys - yo}", tile=f"{xt}x{yt}", comps=comps,
                        tiles=((xs - xto + xt - 1) // xt) * ((ys - yto + yt - 1) // yt))
        elif marker == 0xFF52:  # COD
            info.update(progression=PROG.get(seg[1], seg[1]), layers=struct.unpack(">H", seg[2:4])[0],
                        levels=seg[5])
        elif marker == 0xFF55:
            info["tlm"] = True
        p += 2 + length
    info["main_header"] = p - cs
    parts = {}
    empty = 0
    while p + 12 <= len(data):
        if data[p:p + 2] == b"\xff\x93":  # Kakadu: an empty tile-part's Psot (12) omits its SOD
            p += 2
            continue
        marker, _, isot, psot, tpsot, tnsot = struct.unpack(">HHHIBB", data[p:p + 12])
        if marker != 0xFF90:
            break
        if psot <= 14:
            empty += 1
        else:
            parts.setdefault(isot, []).append(psot)
        # PLT markers sit in the tile-part header, between SOT and SOD.
        q = p + 12
        while q < p + max(psot, 14) and struct.unpack(">H", data[q:q + 2])[0] != 0xFF93:
            m, ln = struct.unpack(">HH", data[q:q + 4])
            if m == 0xFF58:
                info["plt"] += 1
            q += 2 + ln
        if psot == 0:
            break
        p += psot
    info["empty_parts"] = empty
    counts = {len(v) for v in parts.values()}
    info["tile_parts_per_tile"] = "/".join(map(str, sorted(counts)))
    t0 = parts.get(0, [])
    info["tile0_parts_kb"] = " ".join(f"{s / 1024:.0f}" for s in t0)
    return info


for f in sys.argv[1:]:
    try:
        i = scan(f)
        print(f"{i['file']}: {i['bytes'] / 1e6:.2f} MB, {i.get('size')} px, {i.get('comps')} comps, "
              f"tiles {i.get('tile')} x{i.get('tiles')}, {i.get('progression')}, {i.get('levels')} levels, "
              f"{i.get('layers')} layers, main header {i['main_header']} B, TLM {i['tlm']}, PLT {i['plt']}, "
              f"tile-parts/tile {i['tile_parts_per_tile']} (+{i['empty_parts']} empty), tile 0 parts KB [{i['tile0_parts_kb']}]")
    except Exception as e:  # noqa: BLE001
        print(f"{f}: {e}")
