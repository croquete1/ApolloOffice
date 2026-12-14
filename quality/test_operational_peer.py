import hashlib
import os
import socket
import subprocess
import sys
import unittest
from unittest.mock import patch

from operational_identity import fingerprint
from operational_peer import fingerprint_peer


@unittest.skipUnless(sys.platform == "linux", "requires Linux procfs")
class PeerTests(unittest.TestCase):
    def setUp(self):
        self.listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.addCleanup(self.listener.close)
        self.listener.bind(("127.0.0.1", 0))
        self.listener.listen()
        self.client = socket.create_connection(self.listener.getsockname(), timeout=2)
        self.addCleanup(self.client.close)
        with open("/proc/self/exe", "rb") as stream:
            self.expected = hashlib.file_digest(stream, "sha256").hexdigest()

    def accept(self):
        peer, _ = self.listener.accept()
        self.addCleanup(peer.close)
        return peer

    def test_listener_without_accepted_socket_is_not_peer_evidence(self):
        with self.assertRaises(ValueError):
            fingerprint_peer(os.getpid(), self.client, self.expected)
        self.accept()
        result = fingerprint_peer(os.getpid(), self.client, self.expected)
        self.assertEqual(result["status"], "match")
        self.assertTrue(result["accepted_peer_observed"])
        self.assertEqual(set(result), {"sha256", "bytes", "status", "accepted_peer_observed"})

    def test_another_connection_to_same_listener_does_not_authorize(self):
        self.accept()
        with socket.create_connection(self.listener.getsockname(), timeout=2) as other:
            with self.assertRaises(ValueError):
                fingerprint_peer(os.getpid(), other, self.expected)

    def test_namespace_listing_does_not_prove_peer_ownership(self):
        self.accept()
        child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
        try:
            with self.assertRaises((ValueError, OSError)):
                fingerprint_peer(child.pid, self.client, self.expected)
        finally:
            child.terminate()
            child.wait(timeout=5)

    def test_closed_peer_during_hash_is_rejected(self):
        peer = self.accept()
        def close_then_hash(pid, expected):
            peer.close()
            return fingerprint(pid, expected)
        with patch("operational_peer.fingerprint", side_effect=close_then_hash):
            with self.assertRaises((ValueError, OSError)):
                fingerprint_peer(os.getpid(), self.client, self.expected)

    def test_digest_mismatch_and_absent_reference_are_rejected(self):
        self.accept()
        for expected in ("0" * 64, None, "invalid"):
            with self.subTest(expected=expected), self.assertRaises(ValueError):
                fingerprint_peer(os.getpid(), self.client, expected)

    def test_disconnected_client_is_rejected(self):
        self.accept()
        self.client.close()
        with self.assertRaises((ValueError, OSError)):
            fingerprint_peer(os.getpid(), self.client, self.expected)


if __name__ == "__main__":
    unittest.main()
