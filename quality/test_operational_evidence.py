"""Test byte binding and replacement detection using real disposable files."""
import hashlib
from pathlib import Path
import tempfile
import unittest

from operational_evidence import DigestReader, regular_file


class DigestReaderTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name) / "samples"
        self.raw = b'{"a":1}\n{"b":2}\n'
        self.path.write_bytes(self.raw)

    def test_digest_requires_complete_consumption(self):
        with regular_file(self.path, 1024) as stream:
            reader = DigestReader(stream)
            self.assertEqual(reader.readline(1024), b'{"a":1}\n')
            with self.assertRaises(ValueError):
                reader.hexdigest()
            self.assertEqual(reader.readline(1024), b'{"b":2}\n')
            self.assertEqual(reader.readline(1024), b"")
            self.assertEqual(reader.hexdigest(), hashlib.sha256(self.raw).hexdigest())

    def test_same_size_replacement_is_rejected(self):
        with self.assertRaises(ValueError):
            with regular_file(self.path, 1024) as stream:
                reader = DigestReader(stream)
                while reader.readline(1024):
                    pass
                replacement = self.path.with_name("new")
                replacement.write_bytes(self.raw)
                replacement.replace(self.path)
                self.assertEqual(reader.hexdigest(), hashlib.sha256(self.raw).hexdigest())

    def test_growth_is_rejected(self):
        with self.assertRaises(ValueError):
            with regular_file(self.path, 1024) as stream:
                reader = DigestReader(stream)
                while reader.readline(1024):
                    pass
                with self.path.open("ab") as output:
                    output.write(b"extra")
                reader.hexdigest()
