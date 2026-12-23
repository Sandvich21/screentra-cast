#!/usr/bin/env python3
"""Dry-run Brother QL raster checks for DK-1201, another die-cut, and continuous."""

import importlib.util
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


def make_png(width, height, black_box=True):
    pixels = bytearray([255] * (width * height))
    if black_box:
        for y in range(min(8, height)):
            for x in range(min(8, width)):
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


def parse_job(payload: bytes):
    assert payload.startswith(b"\x00" * 400)
    rest = payload[400:]
    assert rest.startswith(b"\x1b@")
    # Find print-info command.
    idx = rest.find(b"\x1biz")
    assert idx >= 0
    flags, media, width, length = rest[idx + 3], rest[idx + 4], rest[idx + 5], rest[idx + 6]
    lines = rest[idx + 7] | (rest[idx + 8] << 8) | (rest[idx + 9] << 16) | (rest[idx + 10] << 24)
    raster_lines = rest.count(b"\x67\x00\x5a")
    return {"flags": flags, "media": media, "width": width, "length": length, "lines": lines, "raster_lines": raster_lines}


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
        self.assertIn(b"\x4d\x00", payload)  # uncompressed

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
        # Unknown type byte with DK-1201 dimensions still reports a loaded die-cut roll.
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


if __name__ == "__main__":
    unittest.main()
