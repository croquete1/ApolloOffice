import contextlib
import hashlib
import io
import json
import os
import socketserver
import sys
import threading
import unittest
from unittest.mock import patch

from operational_peer_session import PeerReference
from operational_sample import main, sample


class PeerSelectionTests(unittest.TestCase):
    def test_missing_identity_requires_explicit_legacy_mode(self):
        with patch("operational_sample.http.client.HTTPConnection") as connect:
            with self.assertRaises(ValueError):
                sample(1, "fixture")
        connect.assert_not_called()

    def test_cli_rejects_missing_or_mixed_identity_before_prompt(self):
        base = ["sampler", "--port", "1", "--duration-seconds", "10"]
        for extra in ([], ["--allow-unverified-peer", "--peer-pid", "1"]):
            with (self.subTest(extra=extra), patch.object(sys, "argv", base + extra),
                  patch("operational_sample.getpass.getpass") as prompt,
                  contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as stopped):
                main()
            self.assertEqual(stopped.exception.code, 2)
            prompt.assert_not_called()

    def test_invalid_signed_reference_stops_before_prompt(self):
        args = ["sampler", "--port", "1", "--duration-seconds", "10",
                "--peer-pid", "1", "--peer-metadata", "fixture", "--peer-public-key", "a" * 64,
                "--peer-asset", "apollo-office-linux-x64", "--peer-version", "0.10.16",
                "--peer-source-commit", "b" * 40]
        with (patch.object(sys, "argv", args),
              patch("operational_sample.resolve_peer", side_effect=ValueError("invalid")),
              patch("operational_sample.getpass.getpass") as prompt,
              contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as stopped):
            main()
        self.assertEqual(stopped.exception.code, 2)
        prompt.assert_not_called()


@unittest.skipUnless(sys.platform == "linux", "requires Linux procfs")
class VerifiedSamplerTests(unittest.TestCase):
    def setUp(self):
        with open("/proc/self/exe", "rb") as stream:
            self.digest = hashlib.file_digest(stream, "sha256").hexdigest()
        self.reference = PeerReference(os.getpid(), self.digest, "0.10.16", "a" * 40)

    def serve(self, version="0.10.16"):
        received = []
        payload = json.dumps({"t": 123, "v": version, "ops": {"waiting": 4}}).encode()

        class Handler(socketserver.BaseRequestHandler):
            def handle(self):
                self.request.settimeout(3)
                raw = b""
                try:
                    while b"\r\n\r\n" not in raw and len(raw) < 8192:
                        part = self.request.recv(4096)
                        if not part:
                            break
                        raw += part
                    if raw:
                        self.request.sendall(b"HTTP/1.0 200 OK\r\nContent-Length: "
                                             + str(len(payload)).encode() + b"\r\n\r\n" + payload)
                finally:
                    received.append(raw)

        server = socketserver.TCPServer(("127.0.0.1", 0), Handler)
        server.timeout = 3
        thread = threading.Thread(target=server.handle_request, daemon=True)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(thread.join, 4)
        return server.server_address[1], received, thread

    def test_real_sampler_sends_cookie_after_peer_validation(self):
        port, received, thread = self.serve()
        result = sample(port, "fixture-token", peer=self.reference)
        thread.join(4)
        self.assertFalse(thread.is_alive())
        self.assertEqual(result["status"], "ok")
        self.assertEqual(result["peer_evidence"], "accepted_socket_before_request")
        self.assertEqual(result["waiting"], 4)
        self.assertEqual(len(received), 1)
        self.assertIn(b"Cookie: ao=fixture-token\r\n", received[0])
        self.assertNotIn("fixture-token", json.dumps(result))

    def test_real_sampler_sends_no_bytes_on_digest_mismatch(self):
        port, received, thread = self.serve()
        bad = PeerReference(os.getpid(), "0" * 64, "0.10.16", "a" * 40)
        self.assertEqual(sample(port, "fixture-token", peer=bad), {"status": "unavailable"})
        thread.join(4)
        self.assertFalse(thread.is_alive())
        self.assertEqual(received, [b""])

    def test_reported_version_mismatch_is_not_success(self):
        port, received, thread = self.serve("0.10.17")
        self.assertEqual(sample(port, "fixture-token", peer=self.reference), {"status": "unavailable"})
        thread.join(4)
        self.assertFalse(thread.is_alive())
        self.assertEqual(len(received), 1)
        self.assertIn(b"Cookie: ao=fixture-token\r\n", received[0])


if __name__ == "__main__":
    unittest.main()
