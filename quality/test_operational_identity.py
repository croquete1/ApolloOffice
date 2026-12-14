import hashlib
import os
import sys
import unittest
from unittest.mock import patch

from operational_identity import fingerprint


@unittest.skipUnless(sys.platform == "linux", "requires Linux procfs")
class IdentityTests(unittest.TestCase):
    def test_running_executable_and_trusted_digest(self):
        with open("/proc/self/exe", "rb") as stream:
            expected = hashlib.file_digest(stream, "sha256").hexdigest()
        observed = fingerprint(os.getpid())
        self.assertEqual(observed["sha256"], expected)
        self.assertGreater(observed["bytes"], 0)
        self.assertEqual(observed["status"], "fingerprinted")
        self.assertEqual(fingerprint(os.getpid(), expected)["status"], "match")
        self.assertEqual(fingerprint(os.getpid(), "0" * 64)["status"], "mismatch")
        self.assertEqual(set(observed), {"sha256", "bytes", "status"})

    def test_invalid_identity_is_not_success(self):
        for pid in (0, -1, True, 2**31):
            with self.subTest(pid=pid), self.assertRaises(ValueError):
                fingerprint(pid)
        with self.assertRaises(ValueError):
            fingerprint(os.getpid(), "private")
        with self.assertRaises(OSError):
            fingerprint(2**31 - 1)

    def test_generation_change_and_size_limit_fail_closed(self):
        with patch("operational_identity.start_ticks", side_effect=[1, 2]), self.assertRaises(ValueError):
            fingerprint(os.getpid())
        with patch("operational_identity.MAX_BYTES", 1), self.assertRaises(ValueError):
            fingerprint(os.getpid())


if __name__ == "__main__":
    unittest.main()
