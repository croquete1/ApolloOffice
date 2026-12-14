import hashlib
import os
import socket
import sys
import time
import unittest
from unittest.mock import patch

from operational_peer import PeerPending, await_fingerprint_peer, fingerprint_peer


@unittest.skipUnless(sys.platform == "linux", "requires Linux procfs")
class PeerWaitTests(unittest.TestCase):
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

    def test_waits_for_accept_without_sending_data(self):
        accepted = []

        def attempt(*args):
            try:
                return fingerprint_peer(*args)
            except PeerPending:
                accepted.append(self.accept())
                raise

        with patch("operational_peer.fingerprint_peer", side_effect=attempt) as check:
            result = await_fingerprint_peer(os.getpid(), self.client, self.expected, time.monotonic() + 2)
        self.assertEqual(check.call_count, 2)
        self.assertEqual(result["status"], "match")
        accepted[0].setblocking(False)
        with self.assertRaises(BlockingIOError):
            accepted[0].recv(1)

    def test_unaccepted_connection_expires(self):
        with self.assertRaises(TimeoutError):
            await_fingerprint_peer(os.getpid(), self.client, self.expected, time.monotonic() + 0.08)
        peer = self.accept()
        peer.setblocking(False)
        with self.assertRaises(BlockingIOError):
            peer.recv(1)

    def test_digest_mismatch_is_not_retried(self):
        self.accept()
        with patch("operational_peer.fingerprint_peer", wraps=fingerprint_peer) as check:
            with self.assertRaisesRegex(ValueError, "mismatch"):
                await_fingerprint_peer(os.getpid(), self.client, "0" * 64, time.monotonic() + 2)
        self.assertEqual(check.call_count, 1)

    def test_late_success_is_rejected(self):
        with (patch("operational_peer.fingerprint_peer", return_value={"status": "match"}),
              patch("operational_peer.time.monotonic", side_effect=[0, 2])):
            with self.assertRaises(TimeoutError):
                await_fingerprint_peer(os.getpid(), self.client, self.expected, 1)

    def test_invalid_or_expired_deadline_does_not_inspect(self):
        with patch("operational_peer.fingerprint_peer") as check:
            for deadline in (True, float("nan"), float("inf")):
                with self.subTest(deadline=deadline), self.assertRaises(ValueError):
                    await_fingerprint_peer(os.getpid(), self.client, self.expected, deadline)
            with self.assertRaises(TimeoutError):
                await_fingerprint_peer(os.getpid(), self.client, self.expected, time.monotonic() - 1)
        check.assert_not_called()


if __name__ == "__main__":
    unittest.main()
