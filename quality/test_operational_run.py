"""Exercise the bundle writer with the actual collector envelope and summarizer."""
import copy
import hashlib
import io
import json
import os
import stat
import sys
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from operational_peer_session import PeerReference

from operational_counters import GH_COUNTERS, MAX_U64
from operational_evidence import MAX_REPORT
from operational_run import DURATION, main, preflight, publish_report, run
from operational_sample import AuthenticationLost
from operational_summary import summarize


class PreflightTests(unittest.TestCase):
    def setUp(self):
        self.peer = SimpleNamespace(version="0.10.16")
        self.at = 1700000000000
        self.first = {
            "status": "ok", "peer_evidence": "accepted_socket_before_request",
            "daemon_version": self.peer.version, "source_time_ms": self.at,
            "gh_cli": {"generation": "a" * 32, **dict.fromkeys(GH_COUNTERS, 0)},
        }
        self.second = copy.deepcopy(self.first)
        self.second["source_time_ms"] += 10000

    def execute(self, first, second, *, ready, reads=None):
        with (patch("operational_run.sample", side_effect=[first, second]) as read,
              patch("operational_run.time.sleep") as sleep,
              patch("operational_run.time.time_ns",
                    side_effect=[self.at * 1000000, (self.at + 10000) * 1000000])):
            report = preflight(1234, "fixture-secret", 60, self.peer)
        self.assertIs(report["ready"], ready)
        self.assertEqual(report["scope"], "readiness_probe_not_24h_acceptance")
        self.assertNotIn("fixture-secret", json.dumps(report))
        first_ok = isinstance(first, dict) and first.get("status") == "ok"
        expected_reads = (2 if first_ok else 1) if reads is None else reads
        self.assertEqual(read.call_count, expected_reads)
        if expected_reads == 2:
            sleep.assert_called_once_with(10)
        else:
            sleep.assert_not_called()
        return report

    def test_preflight_validates_progress_and_comparable_counters(self):
        self.assertTrue(all(self.execute(self.first, self.second, ready=True)["checks"].values()))
        for key, value in (
                ("daemon_version", "0.10.15"), ("peer_evidence", "unverified"),
                ("source_time_ms", self.at - 120001), ("source_time_ms", self.at + 10001),
                ("source_time_ms", self.at), ("source_time_ms", self.at - 1),
                ("source_time_ms", True), ("gh_cli", None),
                ("gh_cli", self.second["gh_cli"] | {"generation": "b" * 32}),
                ("gh_cli", self.second["gh_cli"] | {"attempts": MAX_U64})):
            with self.subTest(key=key, value=value):
                self.execute(self.first, self.second | {key: value}, ready=False)

    def test_preflight_skips_definitively_invalid_first_observation(self):
        for key, value, diagnostic in (
                ("daemon_version", "0.10.15", "first_peer_and_version"),
                ("peer_evidence", "unverified", "first_peer_and_version"),
                ("source_time_ms", self.at - 120001, "first_fresh_source_clock"),
                ("source_time_ms", self.at + 1, "first_fresh_source_clock"),
                ("source_time_ms", True, "first_fresh_source_clock"),
                ("gh_cli", None, "first_cli_counters_usable"),
                ("gh_cli", self.first["gh_cli"] | {"attempts": MAX_U64},
                 "first_cli_counters_usable")):
            with self.subTest(key=key, value=value):
                report = self.execute(self.first | {key: value}, self.second,
                                      ready=False, reads=1)
                self.assertIs(report["checks"][diagnostic], False)
                for pair_check in ("two_successful_reads", "verified_peer_and_version",
                                   "fresh_source_clock", "source_clock_progress",
                                   "comparable_cli_counters"):
                    self.assertIs(report["checks"][pair_check], False)
                self.assertTrue(all(type(v) is bool for v in report["checks"].values()))

    def test_preflight_stops_after_first_failed_read(self):
        for first, second in (
                ({"status": "unavailable"}, self.second),
                (AuthenticationLost(), self.second),
                (self.first, AuthenticationLost())):
            with self.subTest(first=first, second=second):
                self.execute(first, second, ready=False)

    def test_preflight_reports_bounded_read_outcomes(self):
        for first, second, outcomes in (
                (self.first, self.second, ["ok", "ok"]),
                (self.first, AuthenticationLost(), ["ok", "authentication_lost"]),
                ({"status": "http_error", "http_status": 503}, self.second, ["http_error"]),
                ({"status": "fixture-secret"}, self.second, ["unavailable"]),
                (self.first, {"status": "response_too_large"}, ["ok", "response_too_large"])):
            with self.subTest(outcomes=outcomes):
                report = self.execute(first, second, ready=outcomes == ["ok", "ok"])
                self.assertEqual(report["read_outcomes"], outcomes)

    def test_preflight_cli_does_not_collect_or_create_bundle(self):
        args = ["operational_run", "--preflight", "--port", "1234", "--peer-pid", "42",
                "--peer-metadata", "fixture.json", "--peer-public-key", "fixture-key",
                "--peer-asset", "apollo-office-linux-x64", "--peer-version", "0.10.16",
                "--peer-source-commit", "a" * 40]
        for ready in (True, False):
            with (self.subTest(ready=ready),
                    patch.object(sys, "argv", args),
                    patch("operational_run.resolve_peer", return_value=self.peer),
                    patch("operational_run.read_token", return_value="fixture-secret"),
                    patch("operational_run.preflight", return_value={"ready": ready}) as probe,
                    patch("operational_run.run") as collect_bundle,
                    patch("sys.stdout", new_callable=io.StringIO) as stdout):
                self.assertEqual(main(), 0 if ready else 1)
                probe.assert_called_once_with(1234, "fixture-secret", 60, self.peer)
                collect_bundle.assert_not_called()
                self.assertEqual(json.loads(stdout.getvalue()), {"ready": ready})


class BundleTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.directory = Path(self.temp.name) / "evidence"
        self.peer = Mock(spec=PeerReference, source_commit="a" * 40, digest="b" * 64)

    def test_invalid_target_preserves_evidence_directory(self):
        for port, token, peer in (
                (True, "fixture", self.peer), (0, "fixture", self.peer),
                (65536, "fixture", self.peer), (1234, "", self.peer),
                (1234, "bad\nheader", self.peer), (1234, None, self.peer),
                (1234, "fixture", None), (1234, "fixture", object())):
            with (self.subTest(port=port, peer_type=type(peer)),
                  patch("operational_run.collect") as collect_bundle,
                  patch.object(Path, "mkdir", side_effect=AssertionError("unexpected mkdir")) as mkdir):
                with self.assertRaises(ValueError):
                    run(self.directory, port, token, 60, peer)
                collect_bundle.assert_not_called()
                mkdir.assert_not_called()
                self.assertFalse(self.directory.exists())

    def test_invalid_window_does_not_consume_evidence_directory(self):
        for interval in (0, 9, 3601, True, 60.0):
            with (self.subTest(interval=interval),
                  patch("operational_run.collect") as collect_bundle):
                with self.assertRaisesRegex(ValueError, "interval 10"):
                    run(self.directory, 1234, "fixture-secret", interval, self.peer)
                collect_bundle.assert_not_called()
                self.assertFalse(self.directory.exists())

    def fake_collect(self, port, token, duration, interval, *, peer, output):
        self.assertEqual((port, token, duration, interval), (1234, "fixture-secret", DURATION, 3600))
        for index in range(25):
            elapsed = index * 3600
            output.write(json.dumps({
                "session_id": "c" * 32, "requested_duration_s": duration,
                "requested_interval_s": interval, "sample_index": index,
                "elapsed_s": elapsed, "completed_elapsed_s": elapsed,
                "terminal": index == 24, "status": "ok",
                "configured_source_commit": peer.source_commit,
                "configured_binary_sha256": peer.digest,
                "peer_evidence": "accepted_socket_before_request",
                "source_time_ms": 1700000000000 + elapsed * 1000,
                "observed_epoch_ms": 1700000000000 + elapsed * 1000,
            }) + "\n")
        return 0

    def execute(self, collector=None, elapsed=DURATION):
        with (patch("operational_run.collect", side_effect=collector or self.fake_collect),
              patch("operational_run.time.monotonic", side_effect=[100, 100 + elapsed])):
            return run(self.directory, 1234, "fixture-secret", 3600, self.peer)

    def test_complete_session_and_private_digest(self):
        self.assertEqual(self.execute(), 0)
        raw = (self.directory / "samples.jsonl").read_bytes()
        report = json.loads((self.directory / "report.json").read_text())
        self.assertTrue(report["coverage_complete"])
        self.assertTrue(all(report["coverage_checks"].values()))
        self.assertFalse(report["offline_authenticity_verified"])
        self.assertEqual(report["samples_sha256"], hashlib.sha256(raw).hexdigest())
        self.assertNotIn(b"fixture-secret", raw)
        self.assertNotIn("fixture-secret", json.dumps(report))
        self.assertFalse((self.directory / ".report.pending").exists())
        with self.assertRaises(FileExistsError):
            self.execute()
        self.assertEqual((self.directory / "samples.jsonl").read_bytes(), raw)

    def test_fake_duration_cannot_publish_inconsistent_report(self):
        with self.assertRaises(ValueError):
            self.execute(elapsed=1)
        self.assertTrue((self.directory / "samples.jsonl").exists())
        self.assertFalse((self.directory / "report.json").exists())

    def test_boundary_does_not_round_elapsed_into_complete_coverage(self):
        self.assertEqual(self.execute(elapsed=DURATION - 0.0004), 1)
        report = json.loads((self.directory / "report.json").read_text())
        self.assertLess(report["collection_elapsed_s"], DURATION)
        self.assertFalse(report["coverage_checks"]["duration_reached"])

    def test_exit_mismatch_does_not_publish_report(self):
        def collect(*args, **kwargs):
            self.fake_collect(*args, **kwargs)
            return 2
        with self.assertRaises(ValueError):
            self.execute(collect)
        self.assertFalse((self.directory / "report.json").exists())

    def test_mutation_after_summary_does_not_publish_report(self):
        for replace in (False, True):
            with self.subTest(replace=replace):
                self.directory = Path(self.temp.name) / str(replace)
                def mutate(reader, *args, **kwargs):
                    result = summarize(reader, *args, **kwargs)
                    path = self.directory / "samples.jsonl"
                    if replace:
                        new = self.directory / "replacement"
                        new.write_bytes(path.read_bytes())
                        new.replace(path)
                    else:
                        with path.open("ab") as stream:
                            stream.write(b"changed")
                    return result
                with patch("operational_run.summarize", side_effect=mutate):
                    with self.assertRaises(ValueError):
                        self.execute()
                self.assertFalse((self.directory / "report.json").exists())

    def test_incomplete_authentication_retains_report(self):
        def collect(*args, **kwargs):
            output = kwargs["output"]
            output.write(json.dumps({
                "session_id": "c" * 32, "requested_duration_s": DURATION,
                "requested_interval_s": 3600, "sample_index": 0,
                "elapsed_s": 0, "completed_elapsed_s": 1, "terminal": True,
                "status": "authentication_lost",
                "configured_source_commit": self.peer.source_commit,
                "configured_binary_sha256": self.peer.digest,
            }) + "\n")
            return 2
        self.assertEqual(self.execute(collect, elapsed=1), 1)
        report = json.loads((self.directory / "report.json").read_text())
        self.assertFalse(report["coverage_complete"])
        self.assertEqual(report["collector_exit"], 2)

    def test_invalid_or_interrupted_stream_has_no_final_report(self):
        for interrupt in (False, True):
            with self.subTest(interrupt=interrupt):
                self.directory = Path(self.temp.name) / str(interrupt)
                def collect(*args, **kwargs):
                    kwargs["output"].write("invalid\n")
                    if interrupt:
                        raise KeyboardInterrupt
                    return 0
                with self.assertRaises(KeyboardInterrupt if interrupt else ValueError):
                    self.execute(collect)
                self.assertEqual((self.directory / "samples.jsonl").read_text(), "invalid\n")
                self.assertFalse((self.directory / "report.json").exists())

    def test_publication_preserves_existing_report_and_allows_retry(self):
        self.directory.mkdir(mode=0o700)
        final = self.directory / "report.json"
        final.write_bytes(b"previous")
        with self.assertRaises(FileExistsError):
            publish_report(self.directory, {"new": True})
        self.assertEqual(final.read_bytes(), b"previous")
        self.assertFalse((self.directory / ".report.pending").exists())
        final.unlink()
        final.symlink_to("missing")
        with self.assertRaises(FileExistsError):
            publish_report(self.directory, {"new": True})
        self.assertTrue(final.is_symlink())
        final.unlink()
        publish_report(self.directory, {"new": True})
        self.assertEqual(json.loads(final.read_bytes()), {"new": True})

    def test_concurrent_report_survives_failed_directory_sync(self):
        self.directory.mkdir(mode=0o700)
        final = self.directory / "report.json"
        replacement = self.directory / "replacement"
        replacement.write_bytes(b"concurrent")
        sync = os.fsync

        def switch_on_sync(fd):
            if stat.S_ISDIR(os.fstat(fd).st_mode) and replacement.exists():
                replacement.replace(final)
                raise OSError("directory sync failed")
            return sync(fd)

        with patch("operational_run.os.fsync", side_effect=switch_on_sync):
            with self.assertRaisesRegex(OSError, "directory sync failed"):
                publish_report(self.directory, {"new": True})
        self.assertEqual(final.read_bytes(), b"concurrent")
        self.assertFalse((self.directory / ".report.pending").exists())

    def test_existing_pending_report_is_not_reused_or_removed(self):
        self.directory.mkdir(mode=0o700)
        pending = self.directory / ".report.pending"
        pending.write_bytes(b"other writer")
        with self.assertRaises(FileExistsError):
            publish_report(self.directory, {"new": True})
        self.assertEqual(pending.read_bytes(), b"other writer")
        self.assertFalse((self.directory / "report.json").exists())

    def test_publication_removes_own_pending_file_on_link_failure(self):
        self.directory.mkdir(mode=0o700)
        with patch("operational_run.os.link", side_effect=OSError("unsupported")):
            with self.assertRaisesRegex(OSError, "unsupported"):
                publish_report(self.directory, {"new": True})
        self.assertEqual(list(self.directory.iterdir()), [])

    def test_writer_bound_matches_verifier_after_serialization(self):
        self.directory.mkdir(mode=0o700)
        # Escaped Unicode expands to six bytes per character in JSON.
        report = {"scope": "\u00e9" * (MAX_REPORT // 6 + 1)}
        with self.assertRaises(ValueError):
            publish_report(self.directory, report)
        self.assertFalse((self.directory / "report.json").exists())
        self.assertFalse((self.directory / ".report.pending").exists())
        # Exact byte limit includes indentation and terminating newline.
        overhead = len((json.dumps({"scope": ""}, indent=2) + "\n").encode())
        publish_report(self.directory, {"scope": "x" * (MAX_REPORT - overhead)})
        self.assertEqual((self.directory / "report.json").stat().st_size, MAX_REPORT)

    def test_directory_sync_failure_retracts_final_report(self):
        sync = os.fsync
        directory_attempts = []
        def fail_first_directory_sync(fd):
            if stat.S_ISDIR(os.fstat(fd).st_mode):
                directory_attempts.append(fd)
                if len(directory_attempts) == 1:
                    raise OSError("injected directory sync failure")
            return sync(fd)
        with patch("operational_run.os.fsync", side_effect=fail_first_directory_sync):
            with self.assertRaises(OSError):
                self.execute()
        self.assertEqual(len(directory_attempts), 2)
        self.assertTrue((self.directory / "samples.jsonl").exists())
        self.assertFalse((self.directory / "report.json").exists())
        self.assertFalse((self.directory / ".report.pending").exists())
