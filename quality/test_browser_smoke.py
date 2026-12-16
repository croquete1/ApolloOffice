"""Regression coverage for fresh, complete Chromium screenshot evidence."""
import struct
import subprocess
import tempfile
import unittest
import zlib
from pathlib import Path
from unittest.mock import patch

from browser_smoke import capture_screenshot


def chunk(kind, payload):
    return (struct.pack(">I", len(payload)) + kind + payload
            + struct.pack(">I", zlib.crc32(kind + payload)))


PNG = (b"\x89PNG\r\n\x1a\n"
       + chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0))
       + chunk(b"IDAT", zlib.compress(b"\x00\x00\x00\x00"))
       + chunk(b"IEND", b""))


class ScreenshotEvidenceTests(unittest.TestCase):
    def exercise(self, payload, returncode, succeeds):
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "previous.png"
            image.write_bytes(b"previous evidence")

            def browser(command, **kwargs):
                target = Path(next(arg.split("=", 1)[1] for arg in command
                                   if arg.startswith("--screenshot=")))
                self.assertNotEqual(target, image)
                self.assertFalse(target.exists())
                if payload is not None:
                    target.write_bytes(payload)
                return subprocess.CompletedProcess(command, returncode, "", "")

            with patch("browser_smoke.subprocess.run", side_effect=browser):
                if succeeds:
                    capture_screenshot("chromium", "http://localhost", image, "390,844")
                    self.assertEqual(image.read_bytes(), payload)
                else:
                    with self.assertRaises(AssertionError):
                        capture_screenshot("chromium", "http://localhost", image, "390,844")
                    self.assertEqual(image.read_bytes(), b"previous evidence")
            self.assertEqual(list(Path(directory).iterdir()), [image])

    def test_fresh_valid_png_replaces_previous_evidence(self):
        self.exercise(PNG, 0, True)

    def test_success_without_fresh_output_rejects_stale_evidence(self):
        self.exercise(None, 0, False)

    def test_incomplete_or_corrupt_output_is_not_published(self):
        for payload in (b"", b"not PNG", PNG[:-1], PNG + b"extra",
                        PNG[:20] + bytes([PNG[20] ^ 1]) + PNG[21:]):
            with self.subTest(payload=payload):
                self.exercise(payload, 0, False)

    def test_browser_failure_does_not_publish_even_valid_output(self):
        self.exercise(PNG, 1, False)
