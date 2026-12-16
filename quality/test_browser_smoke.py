"""Regression coverage for fresh, complete Chromium screenshot evidence."""
import struct
import subprocess
import tempfile
import unittest
import zlib
from pathlib import Path
from unittest.mock import patch

from browser_smoke import capture_screenshot, validate_smoke_result


def chunk(kind, payload):
    return (struct.pack(">I", len(payload)) + kind + payload
            + struct.pack(">I", zlib.crc32(kind + payload)))


PNG = (b"\x89PNG\r\n\x1a\n"
       + chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0))
       + chunk(b"IDAT", zlib.compress(b"\x00\x00\x00\x00"))
       + chunk(b"IEND", b""))


class ScreenshotEvidenceTests(unittest.TestCase):
    def exercise(self, payload, returncode, succeeds, viewport="1,1"):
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
                    capture_screenshot("chromium", "http://localhost", image, viewport)
                    self.assertEqual(image.read_bytes(), payload)
                else:
                    with self.assertRaises(AssertionError):
                        capture_screenshot("chromium", "http://localhost", image, viewport)
                    self.assertEqual(image.read_bytes(), b"previous evidence")
            self.assertEqual(list(Path(directory).iterdir()), [image])

    def test_fresh_valid_png_replaces_previous_evidence(self):
        self.exercise(PNG, 0, True)

    def test_valid_png_of_wrong_dimensions_is_not_published(self):
        self.exercise(PNG, 0, False, viewport="390,844")
        width, height = 390, 844
        mobile = (b"\x89PNG\r\n\x1a\n"
                  + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
                  + chunk(b"IDAT", zlib.compress(bytes((1 + width * 3) * height)))
                  + chunk(b"IEND", b""))
        self.exercise(mobile, 0, True, viewport="390,844")
        self.exercise(mobile, 0, False, viewport="844,390")

    def test_invalid_viewport_is_rejected_before_browser(self):
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "previous.png"
            image.write_bytes(b"previous evidence")
            for viewport in ("0,844", "390x844", "390,844,1", "99999,99999"):
                with self.subTest(viewport=viewport), patch("browser_smoke.subprocess.run") as browser:
                    with self.assertRaises(AssertionError):
                        capture_screenshot("chromium", "http://localhost", image, viewport)
                    browser.assert_not_called()
                    self.assertEqual(image.read_bytes(), b"previous evidence")

    def test_success_without_fresh_output_rejects_stale_evidence(self):
        self.exercise(None, 0, False)

    def test_incomplete_or_corrupt_output_is_not_published(self):
        for payload in (b"", b"not PNG", PNG[:-1], PNG + b"extra",
                        PNG[:20] + bytes([PNG[20] ^ 1]) + PNG[21:]):
            with self.subTest(payload=payload):
                self.exercise(payload, 0, False)

    def test_valid_crc_cannot_mask_invalid_compressed_raster(self):
        header = chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0))
        for compressed in (b"not zlib", zlib.compress(b"\x00"), zlib.compress(b"\x05\x00\x00\x00"),
                           zlib.compress(b"\x00" * 100), zlib.compress(b"\x00" * 4) + b"extra"):
            with self.subTest(compressed=compressed):
                self.exercise(b"\x89PNG\r\n\x1a\n" + header + chunk(b"IDAT", compressed)
                              + chunk(b"IEND", b""), 0, False)

    def test_raster_and_file_limits_preserve_previous_evidence(self):
        for limit in ("MAX_PNG_BYTES", "MAX_RASTER_BYTES"):
            with self.subTest(limit=limit), patch("browser_smoke." + limit, 3):
                self.exercise(PNG, 0, False)

    def test_smoke_requires_one_matching_current_server_verdict(self):
        dom = '<html data-ao-smoke="PASS"></html>'
        validate_smoke_result(dom, ["PASS"])
        for value, reports in ((dom, []), (dom, ["FAIL"]), (dom, ["PASS", "PASS"]),
                               ("<html></html>", ["PASS"]), (dom + dom, ["PASS"])):
            with self.subTest(value=value, reports=reports), self.assertRaises(AssertionError):
                validate_smoke_result(value, reports)

    def test_browser_failure_does_not_publish_even_valid_output(self):
        self.exercise(PNG, 1, False)
