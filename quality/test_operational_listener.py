import hashlib
import os
import socket
import subprocess
import sys
import unittest
from unittest.mock import patch

from operational_identity import fingerprint
from operational_listener import fingerprint_listener


@unittest.skipUnless(sys.platform == "linux", "requires Linux procfs")
class ListenerTests(unittest.TestCase):
    def setUp(self):
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.addCleanup(self.sock.close)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen()
        self.port = self.sock.getsockname()[1]
        with open("/proc/self/exe", "rb") as stream:
            self.expected = hashlib.file_digest(stream, "sha256").hexdigest()

    def test_running_fixture_has_listener_and_matching_digest(self):
        result = fingerprint_listener(os.getpid(), self.port, self.expected)
        self.assertEqual(result["status"], "match")
        self.assertTrue(result["listener_observed"])
        self.assertEqual(result["loopback_port"], self.port)
        self.assertEqual(fingerprint_listener(os.getpid(), self.port, "0" * 64)["status"], "mismatch")

    def test_namespace_listing_does_not_prove_process_ownership(self):
        child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
        try:
            with self.assertRaises((ValueError, OSError)):
                fingerprint_listener(child.pid, self.port, self.expected)
        finally:
            child.terminate()
            child.wait(timeout=5)

    def test_listener_closing_during_hash_fails_closed(self):
        def close_then_hash(pid, expected):
            self.sock.close()
            return fingerprint(pid, expected)
        with patch("operational_listener.fingerprint", side_effect=close_then_hash):
            with self.assertRaises(ValueError):
                fingerprint_listener(os.getpid(), self.port, self.expected)

    def test_invalid_port_or_pid_rejected(self):
        for port in (0, 65536, True):
            with self.subTest(port=port), self.assertRaises(ValueError):
                fingerprint_listener(os.getpid(), port, self.expected)
        with self.assertRaises(ValueError):
            fingerprint_listener(True, self.port, self.expected)


if __name__ == "__main__":
    unittest.main()
