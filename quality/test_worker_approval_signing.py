"""An unsigned or incomplete scan cannot reach an offline private signing key."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from scripts.sign_worker_security import check_statement
from worker_approval_fixture import statement

ROOT = Path(__file__).resolve().parents[1]
IMAGE = "sha256:" + "d" * 64


class WorkerSigning(unittest.TestCase):
    def test_exact_purpose_and_verdict_required(self):
        item = statement(IMAGE)
        check_statement(json.dumps(item).encode(), IMAGE)
        for key, wrong in (
            ("format", "apollo-office.private/v1"), ("image_id", "worker:latest"),
            ("repository", "owner/other"), ("trivy", {**item["trivy"], "HIGH": 1}),
            ("trivy", {**item["trivy"], "CRITICAL": False}), ("trivy", {"LOW": 0}),
            ("unclassified", ["CVE"]), ("review_required", ["CVE-2023-5574"]),
            ("worker_security_passed", 1), ("production_authorized", True),
        ):
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_statement(json.dumps({**item, key: wrong}).encode(), IMAGE)
            incomplete = item.copy()
            del incomplete[key]
            with self.subTest(missing=key), self.assertRaises(ValueError):
                check_statement(json.dumps(incomplete).encode(), IMAGE)
        with self.assertRaises(ValueError):
            check_statement(b'{"trivy":{},' + json.dumps(item).encode()[1:], IMAGE)

    @unittest.skipUnless(sys.platform == "linux", "only the offline Linux signer invokes openssl")
    def test_wrong_report_or_verifier_cannot_dispatch_or_replace_an_approval(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            marker, verifier = root / "called", root / "verifier"
            report = root / "scan" / "report"
            report.parent.mkdir()
            dest = root / "approval"
            key = root / "empty-key"
            key.write_bytes(b"synthetic-not-a-key")
            key.chmod(0o400)
            verifier.write_text(f'#!/bin/sh\n: > "{marker}"\nexit 1\n', encoding="ascii")
            verifier.chmod(0o700)
            digest = hashlib.sha256(verifier.read_bytes()).hexdigest()
            report.write_bytes(json.dumps(statement(IMAGE)).encode())

            def reject(expected=False, verifier_digest=digest, report_digest=None):
                command = [sys.executable, "-I", ROOT / "scripts" / "sign_worker_security.py",
                           "--report", report, "--report-sha256",
                           report_digest or hashlib.sha256(report.read_bytes()).hexdigest(),
                           "--image-id", IMAGE, "--destination", dest,
                           "--verifier", verifier, "--verifier-sha256", verifier_digest]
                result = subprocess.run(command, input=b"", timeout=20, capture_output=True,
                                        env={"APOLLO_SIGNING_KEY_FILE": str(key),
                                             "APOLLO_OFFICE_UPDATE_PUBKEY": "a" * 64})
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn(key.read_bytes(), result.stdout + result.stderr)
                self.assertEqual(marker.exists(), expected)
                self.assertFalse(list(root.glob(".apollo-worker-sign-*")))

            reject(verifier_digest="1" * 64)
            reject(report_digest="2" * 64)
            verifier.chmod(0o720)
            reject()
            verifier.chmod(0o700)
            os.link(report, root / "link")
            reject()
            (root / "link").unlink()
            dest.write_bytes(b"previous")
            reject()
            self.assertEqual(dest.read_bytes(), b"previous")
            dest.unlink()
            reject(expected=True)
            self.assertFalse(dest.exists())
