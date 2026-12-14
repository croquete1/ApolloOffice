import hashlib
import http.client
import os
import socket
import sys
import time
import unittest
from unittest.mock import patch

from operational_peer_session import PeerReference, authorize


@unittest.skipUnless(sys.platform == "linux", "requires Linux procfs")
class PeerSessionTests(unittest.TestCase):
    def setUp(self):
        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.addCleanup(listener.close)
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        self.conn = http.client.HTTPConnection(*listener.getsockname(), timeout=2)
        self.addCleanup(self.conn.close)
        self.conn.connect()
        self.server, _ = listener.accept()
        self.addCleanup(self.server.close)
        self.server.settimeout(2)
        with open("/proc/self/exe", "rb") as stream:
            self.digest = hashlib.file_digest(stream, "sha256").hexdigest()
        self.peer = PeerReference(os.getpid(), self.digest, "0.10.16", "a" * 40)

    def authorize(self, peer):
        return authorize(self.conn, peer, time.monotonic() + 2, lambda: None)

    def test_validated_socket_can_send_fixture_cookie(self):
        self.assertEqual(self.authorize(self.peer), "accepted_socket_before_request")
        self.conn.request("GET", "/api/state", headers={"Cookie": "ao=fixture"})
        self.assertIn(b"Cookie: ao=fixture", self.server.recv(4096))

    def test_wrong_digest_prevents_send(self):
        bad = PeerReference(os.getpid(), "0" * 64, "0.10.16", "a" * 40)
        with self.assertRaises(ValueError):
            self.authorize(bad)
        self.server.setblocking(False)
        with self.assertRaises(BlockingIOError):
            self.server.recv(1)

    def test_no_implicit_reconnect_after_authorization(self):
        self.authorize(self.peer)
        self.conn.close()
        with patch.object(self.conn, "connect") as connect:
            with self.assertRaises(http.client.NotConnected):
                self.conn.request("GET", "/api/state", headers={"Cookie": "ao=fixture"})
        connect.assert_not_called()
        self.assertEqual(self.server.recv(1), b"")

    def test_changed_socket_before_request_is_rejected(self):
        original = self.conn.sock
        def swap(*args):
            self.conn.sock = None
        try:
            with patch("operational_peer_session.await_fingerprint_peer", side_effect=swap):
                with self.assertRaises(OSError):
                    self.authorize(self.peer)
        finally:
            self.conn.sock = original
        self.server.setblocking(False)
        with self.assertRaises(BlockingIOError):
            self.server.recv(1)

    def test_unverified_mode_is_explicit_in_evidence(self):
        self.assertEqual(self.authorize(None), "unverified")

    def test_invalid_reference_is_rejected(self):
        with self.assertRaises(ValueError):
            PeerReference(True, self.digest, "0.10.16", "a" * 40)
        with self.assertRaises(ValueError):
            PeerReference(os.getpid(), self.digest, "0.10.16", None)


if __name__ == "__main__":
    unittest.main()
