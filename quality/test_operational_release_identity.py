import base64
from contextlib import redirect_stdout
import io
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from operational_identity import fingerprint
from operational_release_identity import EXPECTED_ASSETS, main, trusted_digest


@unittest.skipUnless(sys.platform == "linux" and shutil.which("openssl"), "requires Linux and OpenSSL")
class ReleaseIdentityTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.key = self.root / "test.pem"
        self.run_openssl("genpkey", "-algorithm", "ED25519", "-out", str(self.key))
        der = self.run_openssl("pkey", "-in", str(self.key), "-pubout", "-outform", "DER")
        self.public = der[-32:].hex()
        self.asset = "apollo-office-linux-x64"
        with open("/proc/self/exe", "rb") as stream:
            self.expected = hashlib.file_digest(stream, "sha256").hexdigest()
        self.manifest = {"v": "0.10.16", "files": dict.fromkeys(EXPECTED_ASSETS, "0" * 64)}
        self.manifest["files"][self.asset] = self.expected

    def run_openssl(self, *args):
        return subprocess.run(["openssl", *args], check=True, capture_output=True).stdout

    def sign(self, raw):
        manifest = self.root / "latest.json"
        manifest.write_bytes(raw)
        sig = self.run_openssl("pkeyutl", "-sign", "-inkey", str(self.key), "-rawin", "-in", str(manifest))
        (self.root / "latest.json.sig").write_bytes(base64.b64encode(sig))

    def digest(self, key=None, version="0.10.16"):
        return trusted_digest(self.root, self.public if key is None else key, self.asset, version)

    def test_signed_digest_matches_running_fixture(self):
        self.sign(json.dumps(self.manifest).encode())
        self.assertEqual(self.digest(), self.expected)
        self.assertEqual(fingerprint(os.getpid(), self.digest())["status"], "match")
        self.manifest["files"][self.asset] = "1" * 64
        self.sign(json.dumps(self.manifest).encode())
        self.assertEqual(fingerprint(os.getpid(), self.digest())["status"], "mismatch")

    def test_signed_fork_inventory_matches_real_publisher(self):
        # publish-signed-linux.sh signs precisely this single-asset shape.
        self.manifest["files"] = {self.asset: self.expected}
        self.sign(json.dumps(self.manifest).encode())
        self.assertEqual(self.digest(), self.expected)
        self.assertEqual(fingerprint(os.getpid(), self.digest())["status"], "match")
        with self.assertRaises(ValueError):
            trusted_digest(self.root, self.public, "apollo-office-linux-arm64", "0.10.16")

    def test_other_signed_partial_or_unknown_inventories_are_rejected(self):
        for files in ({}, {self.asset: self.expected, "unknown": "0" * 64},
                      {self.asset: self.expected, "apollo-office-linux-arm64": "0" * 64},
                      {self.asset: "invalid"}):
            with self.subTest(files=files):
                self.manifest["files"] = files
                self.sign(json.dumps(self.manifest).encode())
                with self.assertRaises(ValueError):
                    self.digest()

    def test_signed_cli_observes_real_loopback_listener(self):
        self.sign(json.dumps(self.manifest).encode())
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen()
            args = ["identity", "--pid", str(os.getpid()), "--metadata", str(self.root),
                    "--public-key", self.public, "--asset", self.asset, "--version", "0.10.16",
                    "--port", str(listener.getsockname()[1])]
            output = io.StringIO()
            with patch.object(sys, "argv", args), redirect_stdout(output):
                self.assertEqual(main(), 0)
            result = json.loads(output.getvalue())
            self.assertEqual(result["status"], "match")
            self.assertTrue(result["listener_observed"])
            self.assertFalse(result["source_commit_verified"])

    def test_tampering_and_wrong_key_rejected(self):
        self.sign(json.dumps(self.manifest).encode())
        with self.assertRaises(subprocess.CalledProcessError):
            self.digest("0" * 64)
        with (self.root / "latest.json").open("ab") as stream:
            stream.write(b" ")
        with self.assertRaises(subprocess.CalledProcessError):
            self.digest()

    def test_signed_but_invalid_schema_and_version_rejected(self):
        self.sign(json.dumps(self.manifest).encode())
        with self.assertRaises(ValueError):
            self.digest(version="0.10.17")
        duplicate = b'{"v":"0.10.16",' + json.dumps(self.manifest).encode()[1:]
        self.sign(duplicate)
        with self.assertRaises(ValueError):
            self.digest()
        del self.manifest["files"][self.asset]
        self.sign(json.dumps(self.manifest).encode())
        with self.assertRaises(ValueError):
            self.digest()

    def test_oversized_manifest_is_rejected(self):
        (self.root / "latest.json").write_bytes(b"x" * 65537)
        with self.assertRaises(ValueError):
            self.digest()


if __name__ == "__main__":
    unittest.main()
