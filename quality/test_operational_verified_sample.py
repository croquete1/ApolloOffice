import base64
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import socketserver
import subprocess
import sys
import threading
import tempfile
import time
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

    def test_stale_process_instance_sends_no_bytes(self):
        port, received, thread = self.serve()
        actual = self.reference.instance
        # Simulate the captured instance of an earlier process with the same PID.
        # The real /proc comparison, socket ownership and hash are not mocked.
        with patch("operational_peer_session.selected_instance", return_value=(actual[0] + 1, *actual[1:])):
            stale = PeerReference(os.getpid(), self.digest, "0.10.16", "a" * 40)
        self.assertEqual(sample(port, "fixture-token", peer=stale), {"status": "unavailable"})
        thread.join(4)
        self.assertFalse(thread.is_alive())
        self.assertEqual(received, [b""])

    def signed_metadata(self):
        from scripts.fork_release_manifest import fork_manifest

        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        key = root / "test.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(key)],
                       check=True, capture_output=True)
        public = subprocess.check_output(["openssl", "pkey", "-in", str(key),
                                          "-pubout", "-outform", "DER"])[-32:].hex()
        shutil.copyfile("/proc/self/exe", root / "apollo-office-linux-x64")
        raw = root / "latest.json"
        raw.write_bytes(json.dumps(fork_manifest(root, "0.10.16", "a" * 40)).encode())
        sig = subprocess.check_output(["openssl", "pkeyutl", "-sign", "-inkey", str(key),
                                       "-rawin", "-in", str(raw)])
        (root / "latest.json.sig").write_bytes(base64.b64encode(sig))
        return root, public

    def cli_args(self, root, public, port, commit="a" * 40):
        return ["sampler", "--port", str(port), "--duration-seconds", "10",
                "--peer-pid", str(os.getpid()), "--peer-metadata", str(root),
                "--peer-public-key", public, "--peer-asset", "apollo-office-linux-x64",
                "--peer-version", "0.10.16", "--peer-source-commit", commit]

    @unittest.skipUnless(shutil.which("openssl"), "requires OpenSSL")
    def test_signed_manifest_to_real_cli_observation(self):
        root, public = self.signed_metadata()
        port, received, thread = self.serve()
        output = io.StringIO()
        completed = []
        def run_sample(*args, **kwargs):
            result = sample(*args, **kwargs)
            completed.append(True)
            return result
        # Advance only the collector's outer observation clock after the
        # actual request. The socket watchdog and identity use real deadlines.
        with (patch.object(sys, "argv", self.cli_args(root, public, port)),
              patch("operational_sample.sys.stdin.isatty", return_value=True),
              patch("operational_sample.getpass.getpass", return_value="fixture-token"),
              patch("operational_sample.sample", side_effect=run_sample),
              patch("operational_sample.time", wraps=time) as clock,
              contextlib.redirect_stdout(output)):
            clock.monotonic.side_effect = lambda: time.monotonic() + (10 if completed else 0)
            self.assertEqual(main(), 0)
        thread.join(4)
        self.assertFalse(thread.is_alive())
        row = json.loads(output.getvalue())
        self.assertEqual(row["status"], "ok")
        self.assertTrue(row["terminal"])
        self.assertEqual(row["sample_index"], 0)
        self.assertEqual(row["configured_source_commit"], "a" * 40)
        self.assertEqual(row["configured_binary_sha256"], self.digest)
        self.assertEqual(row["peer_evidence"], "accepted_socket_before_request")
        self.assertEqual(len(received), 1)
        self.assertIn(b"Cookie: ao=fixture-token\r\n", received[0])
        self.assertNotIn("fixture-token", output.getvalue())

        # Consume the exact serialized observation emitted by the real CLI.
        # Only the fixture's duration clock was simulated; signature, procfs,
        # socket, HTTP and JSONL serialization were exercised above.
        from operational_summary import summarize

        raw = output.getvalue().encode()
        summary = summarize(io.BytesIO(raw), 60, 10,
                            expected_commit="a" * 40, expected_digest=self.digest)
        evidence = summary["peer_evidence_observations"]
        self.assertTrue(summary["sequence_bound"])
        self.assertTrue(summary["duration_reached"])
        self.assertEqual(summary["statuses"]["ok"], 1)
        self.assertEqual(summary["successful_observation_coverage"]["span_s"], 0)
        self.assertEqual(evidence["accepted_socket_before_request_samples"], 1)
        self.assertEqual(evidence["explicit_unverified_successful_samples"], 0)
        self.assertEqual(evidence["legacy_unknown_successful_samples"], 0)
        self.assertTrue(evidence["configured_reference_matches_expected"])
        self.assertFalse(evidence["offline_authenticity_verified"])
        self.assertNotIn(self.digest, json.dumps(summary))
        self.assertNotIn("a" * 40, json.dumps(summary))
        self.assertNotIn("fixture-token", json.dumps(summary))
        with self.assertRaises(ValueError):
            summarize(io.BytesIO(raw), 60, 10,
                      expected_commit="b" * 40, expected_digest=self.digest)
        row["peer_evidence"] = "unverified"
        with self.assertRaises(ValueError):
            summarize(io.BytesIO(json.dumps(row).encode() + b"\n"), 60, 10)

    @unittest.skipUnless(shutil.which("openssl"), "requires OpenSSL")
    def test_wrong_commit_and_tampered_signature_stop_before_prompt(self):
        root, public = self.signed_metadata()
        for commit, tamper in (("b" * 40, False), ("a" * 40, True)):
            if tamper:
                with (root / "latest.json").open("ab") as stream:
                    stream.write(b" ")
            with (self.subTest(tamper=tamper), patch.object(sys, "argv", self.cli_args(root, public, 1, commit)),
                  patch("operational_sample.getpass.getpass") as prompt,
                  patch("operational_sample.http.client.HTTPConnection") as connect,
                  contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as stopped):
                main()
            self.assertEqual(stopped.exception.code, 2)
            prompt.assert_not_called()
            connect.assert_not_called()

    def test_reported_version_mismatch_is_not_success(self):
        port, received, thread = self.serve("0.10.17")
        self.assertEqual(sample(port, "fixture-token", peer=self.reference), {"status": "unavailable"})
        thread.join(4)
        self.assertFalse(thread.is_alive())
        self.assertEqual(len(received), 1)
        self.assertIn(b"Cookie: ao=fixture-token\r\n", received[0])


if __name__ == "__main__":
    unittest.main()
