#!/usr/bin/env python3
"""USB printer discovery should report one QL-800 with its real serial."""

import importlib.util
import os
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "printer", ROOT / "player-client/scripts/screentra-client-printer.py"
)
printer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(printer)


def write(path: Path, text: str):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


class DiscoveryTests(unittest.TestCase):
    def test_lp_and_sysfs_collapse_to_one_serial(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            usb = root / "sys/bus/usb/devices/1-1"
            iface = root / "sys/bus/usb/devices/1-1:1.0"
            write(usb / "idVendor", "04f9\n")
            write(usb / "idProduct", "209b\n")
            write(usb / "serial", "000G6G380860\n")
            iface.mkdir(parents=True)
            usbmisc = root / "sys/class/usbmisc/lp0"
            usbmisc.mkdir(parents=True)
            os.symlink(iface, usbmisc / "device")
            dev = root / "dev/usb"
            dev.mkdir(parents=True)
            (dev / "lp0").write_bytes(b"")

            found = printer.list_usb_printers(
                dev_glob=str(dev / "lp*"),
                sysfs_root=str(root / "sys/bus/usb/devices"),
                usbmisc_root=str(root / "sys/class/usbmisc"),
            )
            self.assertEqual(len(found), 1, found)
            self.assertEqual(found[0]["serial"], "000G6G380860")
            self.assertEqual(found[0]["device"], str(dev / "lp0"))
            self.assertEqual(found[0]["model"], "QL-800")

    def test_lp_without_sysfs_keeps_device_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev = root / "dev/usb"
            dev.mkdir(parents=True)
            (dev / "lp0").write_bytes(b"")
            found = printer.list_usb_printers(
                dev_glob=str(dev / "lp*"),
                sysfs_root=str(root / "missing-sysfs"),
                usbmisc_root=str(root / "missing-usbmisc"),
            )
            self.assertEqual(len(found), 1)
            self.assertEqual(found[0]["serial"], "lp0")
            self.assertEqual(found[0]["device"], str(dev / "lp0"))


if __name__ == "__main__":
    unittest.main()
