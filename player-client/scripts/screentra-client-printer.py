#!/usr/bin/env python3
"""Screentra Cast printer helper.

Runs separately from the 30-second heartbeat. Discovers Brother QL printers,
long-polls the dedicated print-job queue, prints over USB with the raster
protocol, and reports status. Dry-run writes raster bytes to a file.
"""

from __future__ import annotations

import argparse
import base64
import glob
import json
import os
import ssl
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import importlib.util

_spec = importlib.util.spec_from_file_location("screentra_ql_raster", HERE / "screentra-ql-raster.py")
raster = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(raster)

BROTHER_VID = 0x04F9
# Documented QL-800 PID; confirm on hardware.
QL_PIDS = {0x209B, 0x209C, 0x209D}


def install_dir():
    return Path(os.environ.get("RIPLEY_CLIENT_DIR") or (Path.home() / ".local/share/screentra-client"))


def read_text(path: Path, limit=4096) -> str:
    try:
        data = path.read_bytes()[:limit]
        return data.decode("utf-8").strip()
    except (OSError, UnicodeError):
        return ""


def client_token():
    env = os.environ.get("RIPLEY_CLIENT_AUTH_TOKEN", "").strip()
    if env:
        return env
    path = os.environ.get("RIPLEY_CLIENT_AUTH_TOKEN_FILE", str(install_dir() / "client-auth-token"))
    return read_text(Path(path))


def server_url():
    env = os.environ.get("RIPLEY_SERVER_URL", "").strip()
    if env:
        return env.rstrip("/")
    return read_text(install_dir() / "server").rstrip("/")


def client_id():
    env = os.environ.get("RIPLEY_CLIENT_ID", "").strip()
    if env:
        return env
    return read_text(install_dir() / "client-id")


def tls_context():
    ca = os.environ.get("RIPLEY_CA_CERT") or str(install_dir() / "screentra-cast-signage-ca.crt")
    if Path(ca).is_file():
        ctx = ssl.create_default_context(cafile=ca)
        return ctx
    return ssl.create_default_context()


def api(method, path, body=None, timeout=30):
    url = server_url() + path
    data = None if body is None else json.dumps(body).encode("utf-8")
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("X-SCREENTRA-CLIENT-TOKEN", client_token())
    if body is not None:
        req.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(req, timeout=timeout, context=tls_context()) as resp:
            raw = resp.read(8 * 1024 * 1024)
            if resp.status == 204 or not raw:
                return resp.status, None
            return resp.status, json.loads(raw.decode("utf-8"))
    except urllib.error.HTTPError as err:
        raw = err.read(64 * 1024)
        try:
            parsed = json.loads(raw.decode("utf-8"))
        except Exception:
            parsed = {"error": raw.decode("utf-8", "replace")}
        return err.code, parsed
    except Exception as err:
        return 0, {"error": str(err)}


def _read_sysfs(path: Path) -> str:
    try:
        return path.read_text().strip()
    except OSError:
        return ""


def _usb_device_for_lp(lp_name: str, usbmisc_root: Path, sysfs_root: Path):
    """Resolve /dev/usb/lpN to the parent USB device under sysfs."""
    start = usbmisc_root / lp_name / "device"
    if not start.exists():
        return None
    try:
        node = start.resolve()
    except OSError:
        return None
    for _ in range(8):
        if (node / "idVendor").is_file() and (node / "idProduct").is_file():
            return node
        if node.parent == node:
            break
        node = node.parent
    # Fallback: match a sysfs USB node whose bus path is a prefix of the lp device.
    if sysfs_root.is_dir():
        try:
            resolved = start.resolve()
        except OSError:
            return None
        for candidate in sysfs_root.iterdir():
            try:
                if resolved == candidate.resolve() or candidate.resolve() in resolved.parents:
                    if (candidate / "idVendor").is_file():
                        return candidate
            except OSError:
                continue
    return None


def list_usb_printers(dev_glob="/dev/usb/lp*", sysfs_root="/sys/bus/usb/devices", usbmisc_root="/sys/class/usbmisc"):
    sysfs = Path(sysfs_root)
    usbmisc = Path(usbmisc_root)
    by_key = {}

    def remember(item):
        serial = (item.get("serial") or "").strip()
        device = item.get("device") or ""
        key = serial if serial and not serial.startswith("lp") else (device or serial or item.get("model"))
        existing = by_key.get(key)
        if existing:
            if not existing.get("device") and item.get("device"):
                existing["device"] = item["device"]
            if (not existing.get("serial") or str(existing.get("serial")).startswith("lp")) and serial and not serial.startswith("lp"):
                existing["serial"] = serial
            if item.get("model"):
                existing["model"] = item["model"]
            if item.get("vendor_id"):
                existing["vendor_id"] = item["vendor_id"]
            if item.get("product_id"):
                existing["product_id"] = item["product_id"]
            return
        by_key[key] = item

    if sysfs.is_dir():
        for node in sysfs.iterdir():
            try:
                vid = int(_read_sysfs(node / "idVendor"), 16)
                pid = int(_read_sysfs(node / "idProduct"), 16)
            except ValueError:
                continue
            if vid != BROTHER_VID or pid not in QL_PIDS:
                continue
            serial = _read_sysfs(node / "serial") or node.name
            model = {0x209B: "QL-800", 0x209C: "QL-810W", 0x209D: "QL-820NWB"}.get(pid, "QL")
            remember({
                "device": None,
                "model": model,
                "serial": serial,
                "vendor_id": f"{vid:04x}",
                "product_id": f"{pid:04x}",
                "sysfs": str(node),
            })

    for path in sorted(glob.glob(dev_glob)):
        lp_name = Path(path).name
        usb = _usb_device_for_lp(lp_name, usbmisc, sysfs)
        serial = ""
        model = "QL-800"
        vid_s, pid_s = "04f9", "209b"
        if usb is not None:
            serial = _read_sysfs(usb / "serial")
            try:
                vid = int(_read_sysfs(usb / "idVendor"), 16)
                pid = int(_read_sysfs(usb / "idProduct"), 16)
                vid_s, pid_s = f"{vid:04x}", f"{pid:04x}"
                model = {0x209B: "QL-800", 0x209C: "QL-810W", 0x209D: "QL-820NWB"}.get(pid, "QL")
            except ValueError:
                pass
            # Merge onto the sysfs entry for the same USB device when present.
            for item in by_key.values():
                if item.get("sysfs") and Path(item["sysfs"]).resolve() == usb.resolve():
                    item["device"] = path
                    if serial:
                        item["serial"] = serial
                    break
            else:
                remember({
                    "device": path,
                    "model": model,
                    "serial": serial or lp_name,
                    "vendor_id": vid_s,
                    "product_id": pid_s,
                })
            continue
        remember({
            "device": path,
            "model": model,
            "serial": serial or lp_name,
            "vendor_id": vid_s,
            "product_id": pid_s,
        })

    printers = []
    for item in by_key.values():
        item.pop("sysfs", None)
        printers.append(item)
    # A leftover lpN entry and a serial entry for one physical printer: keep the serial.
    serials = [p for p in printers if p.get("serial") and not str(p["serial"]).startswith("lp")]
    leftovers = [p for p in printers if not p.get("serial") or str(p["serial"]).startswith("lp")]
    if len(serials) == 1 and leftovers:
        if not serials[0].get("device"):
            serials[0]["device"] = leftovers[0].get("device")
        printers = serials + [p for p in leftovers if p.get("device") and p.get("device") != serials[0].get("device") and not str(p.get("serial") or "").startswith("lp")]
        if not printers:
            printers = serials
    return printers


def open_device(printer):
    device = printer.get("device")
    if device and Path(device).exists():
        return open(device, "r+b", buffering=0)
    for path in sorted(glob.glob("/dev/usb/lp*")):
        try:
            return open(path, "r+b", buffering=0)
        except OSError:
            continue
    raise FileNotFoundError("printer_offline")


def query_status(handle):
    handle.write(raster.INVALIDATE + b"\x1b@")
    handle.write(raster.status_request())
    handle.flush()
    deadline = time.time() + 3
    buf = b""
    while time.time() < deadline and len(buf) < 32:
        chunk = handle.read(32 - len(buf))
        if chunk:
            buf += chunk
        else:
            time.sleep(0.05)
    parsed = raster.parse_status(buf)
    if os.environ.get("SCREENTRA_PRINTER_DEBUG"):
        sys.stderr.write("ql status raw=%s parsed=%s\n" % (buf[:32].hex(), parsed))
    return parsed


def job_expired(job) -> bool:
    raw = job.get("expires_at") or ""
    try:
        exp = datetime.fromisoformat(raw.replace("Z", "+00:00"))
        return datetime.now(timezone.utc) > exp
    except ValueError:
        return False


def print_job(job, dry_run_dir: Path | None):
    if job_expired(job):
        return "failed", "expired", "Print job expired before it finished"
    png_b64 = job.get("png_base64")
    if not png_b64:
        return "failed", "timeout", "Print image was missing"
    png = base64.b64decode(png_b64)
    size_id = job.get("size_id") or "dk-1201"
    payload, meta = raster.build_raster(
        png,
        size_id=size_id,
        size=job.get("size") or {},
        auto_cut=bool(job.get("auto_cut", True)),
        cut_every=int(job.get("cut_every") or 1),
        copies=int(job.get("copies") or 1),
    )
    if dry_run_dir:
        dry_run_dir.mkdir(parents=True, exist_ok=True)
        out = dry_run_dir / f"{job.get('id', 'job')}.bin"
        out.write_bytes(payload)
        (dry_run_dir / f"{job.get('id', 'job')}.json").write_text(json.dumps(meta, indent=2))
        return "printed", None, None
    printers = list_usb_printers()
    if not printers:
        return "failed", "printer_offline", "Printer is unplugged"
    try:
        handle = open_device(printers[0])
    except OSError:
        return "failed", "printer_offline", "Printer is unplugged"
    try:
        status = query_status(handle)
        if status.get("error"):
            return "failed", status["error"], status.get("hint") or status["error"]
        handle.write(payload)
        handle.flush()
        deadline = time.time() + 30
        while time.time() < deadline:
            chunk = handle.read(32)
            parsed = raster.parse_status(chunk) if chunk and len(chunk) >= 32 else None
            if parsed and parsed.get("error"):
                return "failed", parsed["error"], parsed["error"]
            if parsed and parsed.get("printing_done"):
                return "printed", None, None
            time.sleep(0.1)
        return "failed", "timeout", "Printer did not finish in time"
    finally:
        handle.close()


def report_printers(printers, statuses):
    body = {"printers": []}
    for printer, status in zip(printers, statuses):
        item = dict(printer)
        item.update({
            "status": "ready" if status.get("ok") else (status.get("error") or "offline"),
            "media_width_mm": status.get("media_width_mm"),
            "media_length_mm": status.get("media_length_mm"),
            "media_type": status.get("media_type"),
            "error": status.get("error"),
            "editor_lite": status.get("error") == "editor_lite_on",
        })
        body["printers"].append(item)
    api("POST", f"/api/clients/{client_id()}/printers/report", body, timeout=10)


def scan_and_report(dry_run=False):
    printers = [] if dry_run else list_usb_printers()
    statuses = []
    for printer in printers:
        try:
            handle = open_device(printer)
            try:
                statuses.append(query_status(handle))
            finally:
                handle.close()
        except Exception:
            statuses.append({"ok": False, "error": "printer_offline"})
    if dry_run:
        printers = [{"model": "QL-800", "serial": "DRYRUN", "vendor_id": "04f9", "product_id": "209b"}]
        statuses = [{"ok": True, "media_width_mm": 29, "media_length_mm": 90, "media_type": "die_cut"}]
    report_printers(printers, statuses)
    return printers


def loop(args):
    dry_dir = Path(args.dry_run) if args.dry_run else None
    last_report = 0
    while True:
        now = time.time()
        code, requests = api("GET", f"/api/clients/{client_id()}/print-requests", timeout=10)
        if code == 200 and requests and requests.get("scan"):
            scan_and_report(dry_run=bool(dry_dir))
        elif now - last_report > 120:
            scan_and_report(dry_run=bool(dry_dir))
            last_report = now
        code, job = api("GET", f"/api/clients/{client_id()}/print-jobs/next?wait=20", timeout=30)
        if code == 200 and job:
            api("POST", f"/api/clients/{client_id()}/print-jobs/{job['id']}/status", {"status": "printing"}, timeout=10)
            status, err, text = print_job(job, dry_dir)
            api("POST", f"/api/clients/{client_id()}/print-jobs/{job['id']}/status", {
                "status": status, "error_code": err, "error_text": text,
            }, timeout=10)
        elif args.once:
            break
        if args.once:
            break
        time.sleep(0.5)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--once", action="store_true")
    parser.add_argument("--dry-run", default=os.environ.get("SCREENTRA_PRINTER_DRY_RUN", ""))
    parser.add_argument("--encode-png")
    parser.add_argument("--size", default="dk-1201")
    parser.add_argument("--out")
    args = parser.parse_args()
    if args.encode_png:
        png = Path(args.encode_png).read_bytes()
        payload, meta = raster.build_raster(png, size_id=args.size)
        out = Path(args.out or "label.bin")
        out.write_bytes(payload)
        print(json.dumps(meta))
        return
    if not server_url() or not client_id() or not client_token():
        print("printer helper waiting for client identity", file=sys.stderr)
        if args.once:
            return
    loop(args)


if __name__ == "__main__":
    main()
