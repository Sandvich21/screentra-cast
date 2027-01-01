#!/usr/bin/env python3
"""IPP probe parsing and host checks for office printers."""

import importlib.util
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "printer", ROOT / "player-client/scripts/screentra-client-printer.py"
)
printer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(printer)


def ipp_response(attrs):
    body = b"\x01\x01\x00\x00\x00\x00\x00\x01\x04"
    for name, tag, value in attrs:
        body += printer._ipp_encode_attr(tag, name, value if tag != 0x22 else (b"\x01" if value else b"\x00"))
    body += b"\x03"
    return body


class IppProbeTests(unittest.TestCase):
    def test_rejects_non_printer_hosts(self):
        self.assertEqual(printer.validate_printer_host("10.1.2.3"), "10.1.2.3")
        with self.assertRaises(ValueError):
            printer.validate_printer_host("file:///tmp/x")
        with self.assertRaises(ValueError):
            printer.validate_printer_host("smb://printer/lp")
        with self.assertRaises(ValueError):
            printer.validate_printer_uri("file:///dev/usb/lp0")
        with self.assertRaises(ValueError):
            printer.validate_printer_uri("http://10.1.2.3/")

    def test_parses_color_duplex_and_media(self):
        payload = ipp_response([
            ("printer-make-and-model", 0x41, "Office Laser"),
            ("printer-uuid", 0x45, "urn:uuid:11111111-2222-3333-4444-555555555555"),
            ("color-supported", 0x22, True),
            ("sides-supported", 0x44, "one-sided"),
            ("sides-supported", 0x44, "two-sided-long-edge"),
            ("media-supported", 0x44, "na_letter_8.5x11in"),
            ("media-ready", 0x44, "iso_a4_210x297mm"),
            ("document-format-supported", 0x49, "application/pdf"),
        ])
        found = printer.capabilities_from_ipp(printer.parse_ipp_attributes(payload), "ipp://10.1.2.3:631/ipp/print")
        self.assertEqual(found["kind"], "standard")
        self.assertTrue(found["color_supported"])
        self.assertTrue(found["duplex_supported"])
        self.assertIn("na_letter_8.5x11in", found["media_supported"])
        self.assertIn("iso_a4_210x297mm", found["media_ready"])
        self.assertEqual(found["serial"], "11111111-2222-3333-4444-555555555555")

    def test_probe_host_uses_fetch(self):
        payload = ipp_response([
            ("printer-make-and-model", 0x41, "Office Laser"),
            ("color-supported", 0x22, False),
            ("media-supported", 0x44, "na_letter_8.5x11in"),
        ])
        found = printer.probe_printer_host("10.1.2.3", fetch=lambda uri, body: payload)
        self.assertEqual(found["uri"], "ipp://10.1.2.3:631/ipp/print")
        self.assertFalse(found["color_supported"])


if __name__ == "__main__":
    unittest.main()
