#!/usr/bin/env python3
"""Compact Brother QL-800 raster encoder and status parser.

QL-800 does not support TIFF compression, the M compression-mode command, or
the Z zero-raster command, so every line is sent uncompressed as 90 bytes
covering the 720-pin head. The first transmitted bit is the head's right-hand
pin, so each image row is mirrored onto the printable pins.
"""

from __future__ import annotations

HEAD_PINS = 720
LINE_BYTES = 90
INVALIDATE = b"\x00" * 400

# Printable pin counts and right-margin pin offsets from the QL-800/810W/820NWB
# raster command reference (section 2.3.5). offset_r is the number of pins for
# the right margin: transmitted pins offset_r .. offset_r+printable_w-1.
# brother_ql uses the same right-margin pins for these rolls, except 60x86 mm
# where brother_ql lists 18 and the QL-800 guide lists 24.
MEDIA = {
    "dk-1201": {"kind": "die_cut", "width_mm": 29, "length_mm": 90, "printable_w": 306, "offset_r": 6, "feed": 0},
    "dk-1209": {"kind": "die_cut", "width_mm": 29, "length_mm": 62, "printable_w": 306, "offset_r": 6, "feed": 0},
    "dk-1208": {"kind": "die_cut", "width_mm": 38, "length_mm": 90, "printable_w": 413, "offset_r": 12, "feed": 0},
    "dk-1202": {"kind": "die_cut", "width_mm": 62, "length_mm": 100, "printable_w": 696, "offset_r": 12, "feed": 0},
    "dk-1204": {"kind": "die_cut", "width_mm": 17, "length_mm": 54, "printable_w": 165, "offset_r": 0, "feed": 0},
    "dk-1203": {"kind": "die_cut", "width_mm": 17, "length_mm": 87, "printable_w": 165, "offset_r": 0, "feed": 0},
    "dk-1221": {"kind": "die_cut", "width_mm": 23, "length_mm": 23, "printable_w": 236, "offset_r": 42, "feed": 0},
    "die-29x42": {"kind": "die_cut", "width_mm": 29, "length_mm": 42, "printable_w": 306, "offset_r": 6, "feed": 0},
    "die-39x48": {"kind": "die_cut", "width_mm": 39, "length_mm": 48, "printable_w": 425, "offset_r": 6, "feed": 0},
    "die-52x29": {"kind": "die_cut", "width_mm": 52, "length_mm": 29, "printable_w": 578, "offset_r": 0, "feed": 0},
    "die-54x29": {"kind": "die_cut", "width_mm": 54, "length_mm": 29, "printable_w": 602, "offset_r": 59, "feed": 0},
    "die-60x86": {"kind": "die_cut", "width_mm": 60, "length_mm": 86, "printable_w": 672, "offset_r": 24, "feed": 0},
    "die-62x29": {"kind": "die_cut", "width_mm": 62, "length_mm": 29, "printable_w": 696, "offset_r": 12, "feed": 0},
    "die-62x60": {"kind": "die_cut", "width_mm": 62, "length_mm": 60, "printable_w": 696, "offset_r": 12, "feed": 0},
    "die-62x75": {"kind": "die_cut", "width_mm": 62, "length_mm": 75, "printable_w": 696, "offset_r": 12, "feed": 0},
    "dk-1218": {"kind": "round", "width_mm": 24, "length_mm": 24, "printable_w": 236, "offset_r": 42, "feed": 0},
    "dk-1219": {"kind": "round", "width_mm": 12, "length_mm": 12, "printable_w": 94, "offset_r": 113, "feed": 35},
    "dk-1207": {"kind": "round", "width_mm": 58, "length_mm": 58, "printable_w": 618, "offset_r": 51, "feed": 0},
    "dk-2210": {"kind": "continuous", "width_mm": 29, "length_mm": 0, "printable_w": 306, "offset_r": 6, "feed": 35},
    "dk-2211": {"kind": "continuous", "width_mm": 29, "length_mm": 0, "printable_w": 306, "offset_r": 6, "feed": 35},
    "dk-2205": {"kind": "continuous", "width_mm": 62, "length_mm": 0, "printable_w": 696, "offset_r": 12, "feed": 35},
    "dk-2212": {"kind": "continuous", "width_mm": 62, "length_mm": 0, "printable_w": 696, "offset_r": 12, "feed": 35},
    "dk-2113": {"kind": "continuous", "width_mm": 62, "length_mm": 0, "printable_w": 696, "offset_r": 12, "feed": 35},
    "dk-2251": {"kind": "continuous", "width_mm": 62, "length_mm": 0, "printable_w": 696, "offset_r": 12, "feed": 35},
    "dk-2214": {"kind": "continuous", "width_mm": 12, "length_mm": 0, "printable_w": 106, "offset_r": 29, "feed": 35},
    "dk-2225": {"kind": "continuous", "width_mm": 38, "length_mm": 0, "printable_w": 413, "offset_r": 12, "feed": 35},
    "dk-2223": {"kind": "continuous", "width_mm": 50, "length_mm": 0, "printable_w": 554, "offset_r": 12, "feed": 35},
    "cont-54": {"kind": "continuous", "width_mm": 54, "length_mm": 0, "printable_w": 590, "offset_r": 0, "feed": 35},
}


def media_for(size_id, size=None):
    if size_id in MEDIA:
        return dict(MEDIA[size_id])
    size = size or {}
    kind = size.get("kind") or "die_cut"
    width = int(round(float(size.get("width_mm") or 29)))
    length = 0 if kind == "continuous" else int(round(float(size.get("length_mm") or 90)))
    printable = int(size.get("printable_w") or 306)
    offset_r = max(0, (HEAD_PINS - printable) // 2)
    # Prefer known offsets when the printable width matches a catalog roll.
    for spec in MEDIA.values():
        if spec["printable_w"] == printable:
            offset_r = spec["offset_r"]
            break
    feed = 35 if kind == "continuous" else 0
    return {"kind": kind, "width_mm": width, "length_mm": length, "printable_w": printable, "offset_r": offset_r, "feed": feed}


def decode_png_1bit(data: bytes):
    """Decode a 1-bit or 8-bit grayscale/RGB PNG into (width, height, rows of 0/255)."""
    import struct
    import zlib

    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("not a PNG")
    offset = 8
    width = height = bit_depth = color = None
    idat = b""
    while offset + 8 <= len(data):
        length = struct.unpack(">I", data[offset:offset + 4])[0]
        kind = data[offset + 4:offset + 8]
        chunk = data[offset + 8:offset + 8 + length]
        if kind == b"IHDR":
            width, height, bit_depth, color = struct.unpack(">IIBB", chunk[:10])
        elif kind == b"IDAT":
            idat += chunk
        elif kind == b"IEND":
            break
        offset += 12 + length
    raw = zlib.decompress(idat)
    pixels = []
    if bit_depth == 1 and color == 0:
        row_bytes = (width + 7) // 8
        stride = row_bytes + 1
        for y in range(height):
            row = raw[y * stride + 1:y * stride + 1 + row_bytes]
            line = []
            for x in range(width):
                white = row[x // 8] & (0x80 >> (x % 8))
                line.append(0 if not white else 255)
            pixels.append(line)
    elif bit_depth == 8 and color == 0:
        stride = width + 1
        for y in range(height):
            pixels.append(list(raw[y * stride + 1:y * stride + 1 + width]))
    else:
        raise ValueError(f"unsupported PNG depth={bit_depth} color={color}")
    return width, height, pixels


def pack_line(pixels_row, printable_w, offset_r):
    """Pack one image row onto the 720-pin head.

    QL-800 raster bytes are transmitted from the right margin: pin 0 is the
    first bit of the first byte. Image x=0 (left) maps to the last printable
    pin, matching brother_ql's left-right flip before packing.
    """
    bits = [0] * HEAD_PINS
    for x in range(min(printable_w, len(pixels_row))):
        if pixels_row[x] < 128:
            pin = offset_r + (printable_w - 1 - x)
            if 0 <= pin < HEAD_PINS:
                bits[pin] = 1
    out = bytearray(LINE_BYTES)
    for i, bit in enumerate(bits):
        if bit:
            out[i // 8] |= 0x80 >> (i % 8)
    return bytes(out)


def build_raster(png_bytes, size_id="dk-1201", size=None, auto_cut=True, cut_every=1, copies=1):
    spec = media_for(size_id, size)
    width, height, pixels = decode_png_1bit(png_bytes)
    if width != spec["printable_w"]:
        # Scale nearest-neighbour onto the printable width if the server PNG
        # was produced for a different roll and scale-to-fit is in effect.
        scaled = []
        for y in range(height):
            row = []
            src = pixels[y]
            for x in range(spec["printable_w"]):
                sx = min(width - 1, x * width // spec["printable_w"])
                row.append(src[sx])
            scaled.append(row)
        pixels = scaled
        width = spec["printable_w"]
    copies = max(1, min(int(copies or 1), 5))
    out = bytearray()
    out += INVALIDATE
    out += b"\x1b@"  # initialize
    for page in range(copies):
        out += b"\x1bia\x01"  # raster mode
        out += b"\x1bi!\x00"  # auto status on
        media_type = 0x0A if spec["kind"] == "continuous" else 0x0B
        flags = 0x80 | 0x0E  # recover + type + width + length
        n = height
        out += bytes([
            0x1B, 0x69, 0x7A, flags, media_type, spec["width_mm"] & 0xFF, spec["length_mm"] & 0xFF,
            n & 0xFF, (n >> 8) & 0xFF, (n >> 16) & 0xFF, (n >> 24) & 0xFF,
            0 if page == 0 else 1, 0,
        ])
        out += bytes([0x1B, 0x69, 0x4D, 0x40 if auto_cut else 0x00])
        out += bytes([0x1B, 0x69, 0x41, max(1, min(int(cut_every or 1), 255))])
        out += bytes([0x1B, 0x69, 0x4B, 0x08])  # cut at end
        feed = spec["feed"] if spec["kind"] == "continuous" else 0
        out += bytes([0x1B, 0x69, 0x64, feed & 0xFF, (feed >> 8) & 0xFF])
        # QL-800 does not support the M compression-mode command; brother_ql
        # omits it for this model. Lines are always 90 uncompressed bytes.
        for row in pixels:
            packed = pack_line(row, spec["printable_w"], spec["offset_r"])
            out += b"\x67\x00\x5a" + packed
        out += b"\x1a" if page == copies - 1 else b"\x0c"
    return bytes(out), {"width": width, "height": height, "lines": height * copies, "media": spec}


def parse_status(buf: bytes):
    if not buf or len(buf) < 32:
        return {"ok": False, "error": "editor_lite_on", "hint": "Check Editor Lite is off"}
    if buf[0] != 0x80 or buf[1] != 0x20:
        return {"ok": False, "error": "editor_lite_on", "hint": "Check Editor Lite is off"}
    err1, err2 = buf[8], buf[9]
    width, media_type, length = buf[10], buf[11], buf[17]
    status_type = buf[18]
    errors = []
    if err1 & 0x01:
        errors.append("no_media")
    if err1 & 0x02:
        errors.append("media_end")
    if err1 & 0x04:
        errors.append("cutter_jam")
    if err2 & 0x01:
        errors.append("wrong_media")
    if err2 & 0x10:
        errors.append("cover_open")
    if err2 & 0x40:
        errors.append("media_end")
    # Print commands write 0x0A/0x0B. Some Brother docs and older firmware also
    # report 0x4A/0x4B. 0x00 means no media. Live QL-800 status bytes were not
    # captured in this change; both encodings are accepted.
    if media_type in (0x0A, 0x4A):
        kind = "continuous"
    elif media_type in (0x0B, 0x4B):
        kind = "die_cut"
    else:
        kind = "none"
        # Display-only fallback: a known die-cut width/length with an unknown
        # type byte is still a loaded roll, not "none".
        if width and length:
            kind = "die_cut"
        elif width and not length:
            kind = "continuous"
    model = {0x38: "QL-800", 0x39: "QL-810W", 0x41: "QL-820NWB"}.get(buf[4], "QL")
    return {
        "ok": not errors,
        "error": errors[0] if errors else None,
        "errors": errors,
        "model": model,
        "media_width_mm": width,
        "media_length_mm": length,
        "media_type": kind,
        "media_type_byte": media_type,
        "status_type": status_type,
        "printing_done": status_type == 0x01,
        "raw_status": buf[:32].hex(),
    }


def status_request():
    return b"\x1b\x69\x53"
