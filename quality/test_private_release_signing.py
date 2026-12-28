"""Negative acceptance at the offline signing boundary, before any signer runs."""
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from scripts.private_release import LINUX, WINDOWS

ROOT = Path(__file__).resolve().parents[1]


def sha(value):
    return hashlib.sha256(value).hexdigest()


@unittest.skipUnless(sys.platform == "linux", "the offline signer runs on Linux")
class PrivateSigningBoundary(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.input = self.root / "unsigned"
        self.input.mkdir()
        self.output = self.root / "signed"
        self.probe = self.root / "verifier"
        self.attempted = self.root / "attempted"
        self.probe.write_text(f'#!/bin/sh\n: > "{self.attempted}"\nexit 1\n', encoding="utf-8")
        self.probe.chmod(0o700)
        self.key = self.root / "not-a-key"
        self.key.write_bytes(b"synthetic-key-fixture")
        self.key.chmod(0o400)
        for asset in (LINUX, WINDOWS):
            (self.input / asset).write_bytes(asset.encode())
        self.args = {"directory": self.input, "destination": self.output, "verifier": self.probe,
                     "version": "0.10.17", "source-commit": "f" * 40,
                     "verifier-sha256": sha(self.probe.read_bytes()), "linux-sha256": sha(LINUX.encode()),
                     "windows-sha256": sha(WINDOWS.encode())}

    def reject(self, invoked=False, key=None, **changes):
        argv = [sys.executable, "-I", ROOT / "scripts" / "sign_private_release.py"]
        for name, value in {**self.args, **changes}.items():
            argv += ["--" + name, value]
        result = subprocess.run(argv, env={"APOLLO_SIGNING_KEY_FILE": str(key or self.key),
                                          "APOLLO_OFFICE_UPDATE_PUBKEY": "a" * 64},
                                check=False, capture_output=True, timeout=15)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn(b"synthetic-key-fixture", result.stderr + result.stdout)
        self.assertEqual(self.attempted.exists(), invoked)
        self.assertFalse(self.output.exists())
        self.assertFalse(list(self.root.glob(".apollo-sign-*")))

    def test_refuses_bad_digests_version_inventory_and_overlapping_output_before_execution(self):
        for name in ("verifier-sha256", "linux-sha256", "windows-sha256"):
            self.reject(**{name: "c" * 64})
        self.reject(version="0.10.017")
        self.reject(**{"source-commit": "0" * 40})
        self.reject(destination=self.input / "signed")
        self.reject(verifier=self.input / LINUX)
        self.reject(key=self.input / WINDOWS)
        (self.input / "extra").write_bytes(b"untrusted")
        self.reject()
        (self.input / "extra").unlink()
        # The probe marks entry before any attempted read or validation.
        self.reject(invoked=True)

    def test_rejects_replaced_or_linked_files_and_writable_verifier(self):
        artifact = self.input / WINDOWS
        hidden = self.root / "other"
        os.link(artifact, hidden)
        self.reject()
        hidden.unlink()
        artifact.rename(hidden)
        artifact.symlink_to(hidden)
        self.reject()
        artifact.unlink()
        hidden.rename(artifact)
        self.probe.chmod(0o722)
        self.reject()
        self.probe.chmod(0o700)
        self.reject(invoked=True)
