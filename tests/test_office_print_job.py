#!/usr/bin/env python3
"""Office PDF jobs dry-run to a local CUPS result without touching hardware."""

import base64
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "printer", ROOT / "player-client/scripts/screentra-client-printer.py"
)
printer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(printer)


class OfficePrintJobTests(unittest.TestCase):
    def test_pdf_dry_run_writes_pdf_and_one_sided_result(self):
        pdf = b"%PDF-1.4 office-test"
        job = {
            "id": "job-office",
            "document_kind": "pdf",
            "pdf_base64": base64.b64encode(pdf).decode("ascii"),
            "printer_id": "printer-office",
            "printer_uri": "ipp://10.0.0.8:631/ipp/print",
            "color": True,
            "copies": 1,
            "size": {"page_size": "letter"},
            "expires_at": "2099-01-01T00:00:00+00:00",
        }
        with tempfile.TemporaryDirectory() as tmp:
            status, err, text = printer.print_job(job, Path(tmp))
            self.assertEqual(status, "printed", text)
            self.assertIsNone(err)
            self.assertEqual((Path(tmp) / "job-office.pdf").read_bytes(), pdf)
            result = json.loads((Path(tmp) / "job-office.json").read_text())
            self.assertEqual(result["sides"], "one-sided")
            self.assertTrue(result["color"])
            self.assertEqual(result["uri"], "ipp://10.0.0.8:631/ipp/print")

    def test_rejects_non_ipp_job_uri(self):
        job = {
            "id": "job-bad",
            "document_kind": "pdf",
            "pdf_base64": base64.b64encode(b"%PDF-1.4").decode("ascii"),
            "printer_uri": "file:///tmp/printer",
            "expires_at": "2099-01-01T00:00:00+00:00",
        }
        status, err, _text = printer.print_job(job, None)
        self.assertEqual(status, "failed")
        self.assertEqual(err, "printer_offline")

    def test_ql_jobs_still_require_png(self):
        job = {
            "id": "job-ql",
            "expires_at": "2099-01-01T00:00:00+00:00",
        }
        status, err, text = printer.print_job(job, None)
        self.assertEqual(status, "failed")
        self.assertEqual(err, "timeout")
        self.assertIn("image", text)


if __name__ == "__main__":
    unittest.main()
