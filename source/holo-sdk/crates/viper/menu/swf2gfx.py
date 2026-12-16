"""Turns an uncompressed SWF into the GFX file the game loads: signature "GFX", an ExporterInfo tag
(code 1000) right after the header, as the game's own movies have, and no SetBackgroundColor tag
(the movie is drawn over the game). Usage: python3 swf2gfx.py in.swf out.gfx"""
import sys

def main(src, dst):
    d = open(src, "rb").read()
    if d[:3] != b"FWS":
        sys.exit("expected an uncompressed SWF (FWS)")
    nbits = d[8] >> 3
    header_end = 8 + (5 + 4 * nbits + 7) // 8 + 4  # RECT, frame rate, frame count
    # ExporterInfo: tag 1000, length 10: u16 version 0x010A, u32 flags 0, u16 bitmap format 0,
    # two empty strings.
    exporter = (1000 << 6 | 10).to_bytes(2, "little") + bytes([0x0A, 0x01, 0, 0, 0, 0, 0, 0, 0, 0])
    tags, o = [], header_end
    while o < len(d):
        start = o
        h = int.from_bytes(d[o:o + 2], "little")
        code, length = h >> 6, h & 63
        o += 2
        if length == 63:
            length = int.from_bytes(d[o:o + 4], "little")
            o += 4
        o += length
        if code != 9:  # SetBackgroundColor
            tags.append(d[start:o])
        if code == 0:
            break
    body = d[8:header_end] + exporter + b"".join(tags)
    out = b"GFX" + d[3:4] + (8 + len(body)).to_bytes(4, "little") + body
    open(dst, "wb").write(out)

if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
