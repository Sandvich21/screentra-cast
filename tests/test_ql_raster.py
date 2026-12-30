#!/usr/bin/env python3
"""Dry-run Brother QL raster checks for DK-1201, another die-cut, and continuous."""

import hashlib
import importlib.util
import json
import struct
import sys
import tempfile
import unittest
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("raster", ROOT / "player-client/scripts/screentra-ql-raster.py")
raster = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(raster)

FIXTURES = ROOT / "tests/fixtures/ql_raster"
HEAD_PINS = 720
LINE_BYTES = 90

# QL-800 raster command reference §2.3.5: printable pins and right-margin pins.
# Values match brother_ql labels.py offset_r / dots_printable[0] except 60x86 mm
# (brother_ql offset_r 18; QL-800 guide 24) and 23x23 printable width
# (brother_ql 202; QL-800 guide and this catalog 236).
QL800_PINS = {
    "dk-1201": (306, 6),
    "dk-1209": (306, 6),
    "dk-1208": (413, 12),
    "dk-1202": (696, 12),
    "dk-1204": (165, 0),
    "dk-1203": (165, 0),
    "dk-1221": (236, 42),
    "die-29x42": (306, 6),
    "die-39x48": (425, 6),
    "die-52x29": (578, 0),
    "die-54x29": (602, 59),
    "die-60x86": (672, 24),
    "die-62x29": (696, 12),
    "die-62x60": (696, 12),
    "die-62x75": (696, 12),
    "dk-1218": (236, 42),
    "dk-1219": (94, 113),
    "dk-1207": (618, 51),
    "dk-2210": (306, 6),
    "dk-2211": (306, 6),
    "dk-2205": (696, 12),
    "dk-2212": (696, 12),
    "dk-2113": (696, 12),
    "dk-2251": (696, 12),
    "dk-2214": (106, 29),
    "dk-2225": (413, 12),
    "dk-2223": (554, 12),
    "cont-54": (590, 0),
}

# brother_ql Label.offset_r for identifiers that exist in that library.
BROTHER_QL_OFFSET_R = {
    "12": 29,
    "29": 6,
    "38": 12,
    "50": 12,
    "54": 0,
    "62": 12,
    "17x54": 0,
    "17x87": 0,
    "23x23": 42,
    "29x42": 6,
    "29x90": 6,
    "39x90": 12,
    "39x48": 6,
    "52x29": 0,
    "62x29": 12,
    "62x100": 12,
    "d12": 113,
    "d24": 42,
    "d58": 51,
}


def make_png(width, height, black_box=True, marker=None):
    pixels = bytearray([255] * (width * height))
    if black_box:
        for y in range(min(8, height)):
            for x in range(min(8, width)):
                pixels[y * width + x] = 0
    if marker:
        for x, y in marker:
            if 0 <= x < width and 0 <= y < height:
                pixels[y * width + x] = 0
    row_bytes = (width + 7) // 8
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        for xb in range(row_bytes):
            byte = 0
            for bit in range(8):
                x = xb * 8 + bit
                white = True if x >= width else pixels[y * width + x] != 0
                if white:
                    byte |= 0x80 >> bit
            raw.append(byte)
    compressed = zlib.compress(bytes(raw), 9)

    def chunk(kind, data):
        crc = zlib.crc32(kind + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 1, 0, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", compressed) + chunk(b"IEND", b"")


def decode_png_rows(data: bytes):
    width, height, pixels = raster.decode_png_1bit(data)
    return width, height, pixels


def parse_job(payload: bytes):
    assert payload.startswith(b"\x00" * 400)
    rest = payload[400:]
    assert rest.startswith(b"\x1b@")
    idx = rest.find(b"\x1biz")
    assert idx >= 0
    flags, media, width, length = rest[idx + 3], rest[idx + 4], rest[idx + 5], rest[idx + 6]
    lines = rest[idx + 7] | (rest[idx + 8] << 8) | (rest[idx + 9] << 16) | (rest[idx + 10] << 24)
    raster_lines = rest.count(b"\x67\x00\x5a")
    return {"flags": flags, "media": media, "width": width, "length": length, "lines": lines, "raster_lines": raster_lines}


def raster_payloads(payload: bytes):
    """Return the 90-byte body of every uncompressed raster graphics transfer."""
    lines = []
    start = 0
    marker = b"\x67\x00\x5a"
    while True:
        idx = payload.find(marker, start)
        if idx < 0:
            break
        body = payload[idx + 3:idx + 3 + LINE_BYTES]
        if len(body) != LINE_BYTES:
            raise AssertionError("truncated raster line")
        lines.append(body)
        start = idx + 3 + LINE_BYTES
    return lines


def black_pins(line: bytes):
    pins = []
    for i in range(HEAD_PINS):
        if line[i // 8] & (0x80 >> (i % 8)):
            pins.append(i)
    return pins


def brother_ql_equivalent_line(pixels_row, printable_w, offset_r):
    """Pack one row the way brother_ql does: paste on the right, flip, MSB first.

    Independent of brother_ql source (GPL-3). brother_ql is not vendored.
    """
    canvas = [255] * HEAD_PINS
    paste_x = HEAD_PINS - printable_w - offset_r
    for x in range(min(printable_w, len(pixels_row))):
        canvas[paste_x + x] = pixels_row[x]
    flipped = list(reversed(canvas))
    out = bytearray(LINE_BYTES)
    for i, value in enumerate(flipped):
        if value < 128:
            out[i // 8] |= 0x80 >> (i % 8)
    return bytes(out)


def asymmetric_marker(width):
    """L-shaped mark on the left plus a single pixel on the right edge."""
    points = [(0, 0), (1, 0), (2, 0), (0, 1), (0, 2), (width - 1, 0)]
    return points


def dk1201_test_label_png():
    """306x991 DK-1201 label with an asymmetric marker and a text-like bar."""
    width, height = 306, 991
    pixels = bytearray([255] * (width * height))
    for x, y in asymmetric_marker(width):
        pixels[y * width + x] = 0
    # Horizontal bar near the top, inset from both edges.
    for y in range(40, 56):
        for x in range(24, 282):
            pixels[y * width + x] = 0
    # Vertical stem on the left so orientation is obvious.
    for y in range(40, 200):
        for x in range(24, 36):
            pixels[y * width + x] = 0
    row_bytes = (width + 7) // 8
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        for xb in range(row_bytes):
            byte = 0
            for bit in range(8):
                x = xb * 8 + bit
                white = True if x >= width else pixels[y * width + x] != 0
                if white:
                    byte |= 0x80 >> bit
            raw.append(byte)
    compressed = zlib.compress(bytes(raw), 9)

    def chunk(kind, data):
        crc = zlib.crc32(kind + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 1, 0, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", compressed) + chunk(b"IEND", b"")
    black = sum(1 for p in pixels if p == 0)
    return png, black


class RasterTests(unittest.TestCase):
    def test_dk1201_media_header_and_line_count(self):
        png = make_png(306, 991)
        payload, meta = raster.build_raster(png, size_id="dk-1201")
        info = parse_job(payload)
        self.assertEqual(info["media"], 0x0B)
        self.assertEqual(info["width"], 29)
        self.assertEqual(info["length"], 90)
        self.assertEqual(info["lines"], 991)
        self.assertEqual(info["raster_lines"], 991)
        self.assertEqual(meta["media"]["printable_w"], 306)
        self.assertTrue(payload.endswith(b"\x1a"))
        # QL-800 does not support M; the first raster line follows the margin command.
        margin = payload.find(b"\x1bid")
        self.assertGreaterEqual(margin, 0)
        after_margin = payload[margin + 5:]
        self.assertTrue(after_margin.startswith(b"\x67\x00\x5a"))
        self.assertNotIn(b"\x4d\x00\x67", payload)

    def test_dk1202_die_cut(self):
        png = make_png(696, 1109)
        payload, _ = raster.build_raster(png, size_id="dk-1202")
        info = parse_job(payload)
        self.assertEqual(info["media"], 0x0B)
        self.assertEqual(info["width"], 62)
        self.assertEqual(info["length"], 100)
        self.assertEqual(info["raster_lines"], 1109)

    def test_continuous_29mm(self):
        png = make_png(306, 400)
        payload, meta = raster.build_raster(png, size_id="dk-2210")
        info = parse_job(payload)
        self.assertEqual(info["media"], 0x0A)
        self.assertEqual(info["width"], 29)
        self.assertEqual(info["length"], 0)
        self.assertEqual(info["raster_lines"], 400)
        self.assertEqual(meta["media"]["feed"], 35)

    def test_continuous_62mm(self):
        png = make_png(696, 200)
        payload, meta = raster.build_raster(png, size_id="dk-2205")
        info = parse_job(payload)
        self.assertEqual(info["media"], 0x0A)
        self.assertEqual(info["width"], 62)
        self.assertEqual(info["raster_lines"], 200)
        self.assertEqual(meta["media"]["printable_w"], 696)
        self.assertEqual(meta["media"]["offset_r"], 12)

    def test_status_errors(self):
        buf = bytearray(32)
        buf[0] = 0x80
        buf[1] = 0x20
        buf[4] = 0x38
        buf[8] = 0x01  # no media
        buf[10] = 29
        buf[11] = 0x4B
        buf[17] = 90
        parsed = raster.parse_status(bytes(buf))
        self.assertEqual(parsed["error"], "no_media")
        self.assertEqual(parsed["model"], "QL-800")
        empty = raster.parse_status(b"")
        self.assertEqual(empty["error"], "editor_lite_on")

    def _status(self, media_type, width=29, length=90):
        buf = bytearray(32)
        buf[0] = 0x80
        buf[1] = 0x20
        buf[4] = 0x38
        buf[10] = width
        buf[11] = media_type
        buf[17] = length
        return raster.parse_status(bytes(buf))

    def test_status_media_type_accepts_print_and_legacy_bytes(self):
        self.assertEqual(self._status(0x0B)["media_type"], "die_cut")
        self.assertEqual(self._status(0x4B)["media_type"], "die_cut")
        self.assertEqual(self._status(0x0A, length=0)["media_type"], "continuous")
        self.assertEqual(self._status(0x4A, length=0)["media_type"], "continuous")
        none = self._status(0x00, width=0, length=0)
        self.assertEqual(none["media_type"], "none")
        inferred = self._status(0x00, width=29, length=90)
        self.assertEqual(inferred["media_type"], "die_cut")
        self.assertEqual(inferred["media_type_byte"], 0x00)

    def test_dry_run_writes_file(self):
        png = make_png(306, 40)
        payload, _ = raster.build_raster(png, size_id="dk-1201")
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "job.bin"
            path.write_bytes(payload)
            self.assertGreater(path.stat().st_size, 400)

    def test_media_table_matches_ql800_pin_map(self):
        self.assertEqual(set(raster.MEDIA), set(QL800_PINS))
        for size_id, (printable_w, offset_r) in QL800_PINS.items():
            spec = raster.MEDIA[size_id]
            self.assertEqual(spec["printable_w"], printable_w, size_id)
            self.assertEqual(spec["offset_r"], offset_r, size_id)
            self.assertLessEqual(offset_r + printable_w, HEAD_PINS, size_id)
            left = HEAD_PINS - printable_w - offset_r
            self.assertGreaterEqual(left, 0, size_id)

    def test_brother_ql_right_margins_for_shared_rolls(self):
        mapping = {
            "dk-2214": "12",
            "dk-2210": "29",
            "dk-2225": "38",
            "dk-2223": "50",
            "cont-54": "54",
            "dk-2205": "62",
            "dk-1204": "17x54",
            "dk-1203": "17x87",
            "dk-1221": "23x23",
            "die-29x42": "29x42",
            "dk-1201": "29x90",
            "dk-1208": "39x90",
            "die-39x48": "39x48",
            "die-52x29": "52x29",
            "die-62x29": "62x29",
            "dk-1202": "62x100",
            "dk-1219": "d12",
            "dk-1218": "d24",
            "dk-1207": "d58",
        }
        for size_id, ident in mapping.items():
            self.assertEqual(raster.MEDIA[size_id]["offset_r"], BROTHER_QL_OFFSET_R[ident], size_id)

    def test_dk1201_asymmetric_marker_is_mirrored_onto_printable_pins(self):
        width, height = 306, 8
        png = make_png(width, height, black_box=False, marker=asymmetric_marker(width))
        payload, meta = raster.build_raster(png, size_id="dk-1201")
        lines = raster_payloads(payload)
        self.assertEqual(len(lines), height)
        pins = black_pins(lines[0])
        # Left image pixels x=0,1,2 land on the last printable pins 311,310,309.
        # Right-edge pixel x=305 lands on the first printable pin 6.
        self.assertEqual(pins, [6, 309, 310, 311])
        for pin in pins:
            self.assertGreaterEqual(pin, meta["media"]["offset_r"])
            self.assertLess(pin, meta["media"]["offset_r"] + meta["media"]["printable_w"])
        expected = brother_ql_equivalent_line(
            [0, 0, 0] + [255] * (width - 4) + [0],
            306,
            6,
        )
        self.assertEqual(lines[0], expected)
        fixture = json.loads((FIXTURES / "expected.json").read_text())
        self.assertEqual(lines[0].hex(), fixture["dk1201_asymmetric_line0"])

    def test_dk1201_306x991_label_matches_brother_ql_equivalent_bytes(self):
        png = (FIXTURES / "dk1201_306x991.png").read_bytes()
        generated, black = dk1201_test_label_png()
        self.assertEqual(png, generated)
        self.assertGreater(black, 1500)
        width, height, rows = decode_png_rows(png)
        self.assertEqual((width, height), (306, 991))
        payload, meta = raster.build_raster(png, size_id="dk-1201")
        lines = raster_payloads(payload)
        self.assertEqual(len(lines), 991)
        packed = b"".join(lines)
        expected = b"".join(brother_ql_equivalent_line(row, 306, 6) for row in rows)
        self.assertEqual(packed, expected)
        fixture = json.loads((FIXTURES / "expected.json").read_text())
        self.assertEqual(hashlib.sha256(packed).hexdigest(), fixture["dk1201_306x991_raster_sha256"])
        self.assertEqual(black, fixture["dk1201_306x991_black_pixels"])
        printable = range(meta["media"]["offset_r"], meta["media"]["offset_r"] + meta["media"]["printable_w"])
        black_count = 0
        for line in lines:
            for pin in black_pins(line):
                black_count += 1
                self.assertIn(pin, printable)
        self.assertEqual(black_count, black)

    def test_representative_sizes_keep_black_pixels_inside_printable_pins(self):
        cases = [
            ("dk-1201", 306, 12),
            ("dk-1202", 696, 12),
            ("dk-2205", 696, 12),
            ("dk-2214", 106, 8),
            ("dk-1204", 165, 8),
            ("die-60x86", 672, 8),
            ("dk-1219", 94, 8),
        ]
        for size_id, width, height in cases:
            png = make_png(width, height, black_box=False, marker=asymmetric_marker(width))
            payload, meta = raster.build_raster(png, size_id=size_id)
            spec = meta["media"]
            lines = raster_payloads(payload)
            _, _, rows = decode_png_rows(png)
            expected = [brother_ql_equivalent_line(row, spec["printable_w"], spec["offset_r"]) for row in rows]
            self.assertEqual(lines, expected, size_id)
            lo = spec["offset_r"]
            hi = spec["offset_r"] + spec["printable_w"]
            first = black_pins(lines[0])
            self.assertTrue(first, size_id)
            for pin in first:
                self.assertGreaterEqual(pin, lo, size_id)
                self.assertLess(pin, hi, size_id)
            # Left marker pixels occupy the high end of the printable range.
            self.assertIn(hi - 1, first, size_id)
            self.assertIn(lo, first, size_id)

    def test_stamped_installer_embeds_fixed_raster_script(self):
        source = (ROOT / "player-client/scripts/screentra-ql-raster.py").read_text()
        self.assertIn("pin = offset_r + (printable_w - 1 - x)", source)
        self.assertNotIn('out += b"\\x4d\\x00"', source)
        stamped = ROOT / "static/install/player-client.sh"
        self.assertTrue(stamped.is_file(), "stamp-player-installer.py must generate the served installer")
        body = stamped.read_text()
        self.assertIn("pin = offset_r + (printable_w - 1 - x)", body)
        self.assertIn("QL-800 does not support the M compression-mode command", body)
        self.assertNotIn('out += b"\\x4d\\x00"', body)


if __name__ == "__main__":
    unittest.main()
