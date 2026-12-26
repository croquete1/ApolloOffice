"""Round-trip the real evidence writer and verifier; no live daemon required."""
from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import Mock, patch

from operational_peer_session import PeerReference

from operational_run import DURATION, run
from operational_verify import verify
from operational_counters import GH_COUNTERS, MAX_U64

START = 1700000000000
COMMIT = "a" * 40
DIGEST = "b" * 64


class EvidenceVerificationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bundle = self.root / "evidence"
        self.peer = Mock(spec=PeerReference, source_commit=COMMIT, digest=DIGEST)

    def generate(self, drift=0, authentication_lost=False, elapsed_override=None,
                 telemetry=None, source_timestamp=None):
        def collector(port, token, duration, interval, *, peer, output):
            for i in range(25 if not authentication_lost else 2):
                elapsed = i * 3600
                epoch = START + elapsed * 1000 + (drift if i >= 12 else 0)
                final = i == (1 if authentication_lost else 24)
                status = "authentication_lost" if final and authentication_lost else "ok"
                row = {"session_id": "c" * 32, "requested_duration_s": duration,
                       "requested_interval_s": interval, "sample_index": i,
                       "elapsed_s": elapsed, "completed_elapsed_s": elapsed,
                       "terminal": final, "status": status,
                       "configured_source_commit": peer.source_commit,
                       "configured_binary_sha256": peer.digest,
                       "observed_epoch_ms": epoch}
                if status == "ok":
                    row.update(peer_evidence="accepted_socket_before_request",
                               source_time_ms=epoch if source_timestamp is None
                               else source_timestamp(i, epoch))
                    if telemetry is not None:
                        row.update(telemetry(i))
                output.write(json.dumps(row) + "\n")
            return 2 if authentication_lost else 0
        with (patch("operational_run.collect", side_effect=collector),
              patch("operational_run.time.monotonic",
                    side_effect=[100, 100 + (elapsed_override if elapsed_override is not None
                                             else (3600 if authentication_lost else DURATION))])):
            return run(self.bundle, 1234, "fixture-secret", 3600, self.peer)

    def change_report(self, update):
        path = self.bundle / "report.json"
        value = json.loads(path.read_text())
        update(value)
        path.write_text(json.dumps(value))

    @staticmethod
    def telemetry(index, *, generation="d", attempts=None, version="1.2.3"):
        value = index if attempts is None else attempts
        return {"daemon_version": version, "gh_cli": {
            "generation": generation * 32, **dict.fromkeys(GH_COUNTERS, value)}}

    def test_verify_decodes_each_line_once_and_keeps_clock_alignment(self):
        self.assertEqual(self.generate(telemetry=self.telemetry), 0)
        with patch("operational_json.json.loads", wraps=json.loads) as decode:
            result = verify(self.bundle, COMMIT, DIGEST)
        self.assertEqual(decode.call_count, 26)  # 25 samples and one report
        self.assertEqual(result["clock_alignment"]["observed_offsets"], 25)
        self.assertEqual(result["clock_alignment"]["offset_spread_ms"], 0)
        self.assertTrue(result["observed_stability"]["all_checks_pass"])

    def test_stability_positive_and_legacy_unknown(self):
        self.assertEqual(self.generate(telemetry=self.telemetry), 0)
        stable = verify(self.bundle, COMMIT, DIGEST)["observed_stability"]
        self.assertTrue(stable["all_checks_pass"])
        self.assertTrue(all(stable["checks"].values()))
        self.bundle = self.root / "legacy"
        self.assertEqual(self.generate(), 0)
        legacy = verify(self.bundle, COMMIT, DIGEST)
        self.assertTrue(legacy["coverage_complete"])
        self.assertFalse(legacy["observed_stability"]["all_checks_pass"])
        self.assertFalse(legacy["observed_stability"]["checks"]["single_observed_generation"])

    def test_coverage_cannot_mask_generation_counter_or_version_changes(self):
        cases = {
            "single_observed_generation": lambda i: self.telemetry(i, generation="e" if i >= 12 else "d"),
            "comparable_counter_intervals": lambda i: self.telemetry(i, attempts=MAX_U64 if i >= 12 else i),
            "single_observed_version": lambda i: self.telemetry(i, version="1.2.4" if i >= 12 else "1.2.3"),
        }
        for check, telemetry in cases.items():
            with self.subTest(check=check):
                self.bundle = self.root / check
                self.assertEqual(self.generate(telemetry=telemetry), 0)
                result = verify(self.bundle, COMMIT, DIGEST)
                self.assertTrue(result["coverage_complete"])
                self.assertFalse(result["observed_stability"]["checks"][check])
                self.assertFalse(result["observed_stability"]["all_checks_pass"])

    def test_stability_requires_aligned_clock_and_complete_coverage(self):
        self.assertEqual(self.generate(drift=3000, telemetry=self.telemetry), 0)
        result = verify(self.bundle, COMMIT, DIGEST)
        self.assertTrue(result["coverage_complete"])
        self.assertFalse(result["observed_stability"]["checks"]["clock_aligned"])
        self.bundle = self.root / "auth-lost"
        self.assertEqual(self.generate(authentication_lost=True, telemetry=self.telemetry), 1)
        result = verify(self.bundle, COMMIT, DIGEST)
        self.assertFalse(result["observed_stability"]["checks"]["all_samples_successful"])
        self.assertFalse(result["observed_stability"]["all_checks_pass"])

    def test_repeated_source_timestamp_is_coverage_not_strict_stability(self):
        def repeated(i, epoch):
            return epoch - 3600 * 1000 if i == 12 else epoch
        self.assertEqual(self.generate(telemetry=self.telemetry,
                                       source_timestamp=repeated), 0)
        result = verify(self.bundle, COMMIT, DIGEST, expected_version="1.2.3")
        self.assertTrue(result["coverage_complete"])
        self.assertEqual(result["summary"]["source_clock_observations"]
                         ["repeated_source_timestamp_pairs"], 1)
        stable = result["observed_stability"]
        self.assertFalse(stable["checks"]["source_clock_progress"])
        self.assertTrue(all(v for k, v in stable["checks"].items()
                            if k != "source_clock_progress"))
        self.assertFalse(stable["all_checks_pass"])
        self.bundle = self.root / "advancing"
        self.assertEqual(self.generate(telemetry=self.telemetry), 0)
        self.assertTrue(verify(self.bundle, COMMIT, DIGEST, expected_version="1.2.3")
                        ["observed_stability"]["all_checks_pass"])

    def test_constant_wrong_version_is_not_signed_reference_stability(self):
        self.assertEqual(self.generate(telemetry=self.telemetry), 0)
        sampled = verify(self.bundle, COMMIT, DIGEST)["observed_stability"]
        self.assertTrue(sampled["all_checks_pass"])
        self.assertIsNone(sampled["expected_version_matches"])
        wrong = verify(self.bundle, COMMIT, DIGEST,
                       expected_version="1.2.4")["observed_stability"]
        self.assertTrue(wrong["checks"]["single_observed_version"])
        self.assertFalse(wrong["checks"]["matches_expected_version"])
        self.assertFalse(wrong["all_checks_pass"])
        right = verify(self.bundle, COMMIT, DIGEST,
                       expected_version="1.2.3")["observed_stability"]
        self.assertTrue(right["expected_version_matches"])
        self.assertTrue(right["all_checks_pass"])

    def test_strict_cli_status_is_opt_in(self):
        from operational_verify import main
        self.assertEqual(self.generate(), 0)
        args = ["operational_verify.py", "--bundle", str(self.bundle),
                "--metadata", "unused", "--public-key", "unused",
                "--asset", "apollo-office-linux-x64", "--version", "1.2.3",
                "--source-commit", COMMIT]
        with patch("operational_verify.trusted_reference", return_value=(DIGEST, COMMIT)), \
                patch("builtins.print"):
            with patch("sys.argv", args):
                self.assertEqual(main(), 0)
            with patch("sys.argv", args + ["--require-stable-observation"]):
                self.assertEqual(main(), 1)
            self.bundle = self.root / "stable"
            self.assertEqual(self.generate(telemetry=self.telemetry), 0)
            with patch("sys.argv", args[:2] + [str(self.bundle)] + args[3:] +
                       ["--require-stable-observation"]):
                self.assertEqual(main(), 0)
            wrong_version = args[:2] + [str(self.bundle)] + args[3:]
            wrong_version[wrong_version.index("--version") + 1] = "1.2.4"
            with patch("sys.argv", wrong_version):
                self.assertEqual(main(), 0)
            with patch("sys.argv", wrong_version + ["--require-stable-observation"]):
                self.assertEqual(main(), 1)

    def test_round_trip_and_aligned_snapshot(self):
        self.assertEqual(self.generate(), 0)
        db = self.root / "snapshot.sqlite"
        with closing(sqlite3.connect(db)) as conn, conn:
            conn.execute("create table job_phase_log(id integer primary key,job integer,st text,t integer,origin text)")
            conn.executemany("insert into job_phase_log values(?,?,?,?,?)", [
                (1,1,"ready",START-20,"insert"), (2,1,"fix",START+10,"update"),
                (3,1,"done",START+100,"update"),
                (4,2,"ready",START+DURATION*1000-10,"insert"),
                (5,2,"fix",START+DURATION*1000,"update")])
        result = verify(self.bundle, COMMIT, DIGEST, snapshot=db)
        self.assertTrue(result["coverage_complete"])
        self.assertTrue(result["report_matches_samples"])
        self.assertFalse(result["offline_authenticity_verified"])
        self.assertEqual(result["clock_alignment"]["estimated_window"],
                         {"from_ms": START, "to_ms_exclusive": START+DURATION*1000})
        phase = result["phase_observations"]
        self.assertFalse(phase["snapshot_identity_verified"])
        self.assertEqual(phase["summary"]["closing_transitions"], 2)
        self.assertEqual(phase["summary"]["phases"]["ready"]["total_ms"], 30)
        self.assertEqual(phase["summary"]["phases"]["fix"]["total_ms"], 90)
        self.assertNotIn("fixture-secret", json.dumps(result))
        self.assertEqual(result["samples_sha256"], hashlib.sha256(
            (self.bundle / "samples.jsonl").read_bytes()).hexdigest())

    def test_near_duration_boundary_round_trips_as_incomplete(self):
        self.assertEqual(self.generate(elapsed_override=DURATION - 0.0004), 1)
        result = verify(self.bundle, COMMIT, DIGEST)
        self.assertTrue(result["report_matches_samples"])
        self.assertFalse(result["coverage_complete"])
        self.assertFalse(result["coverage_checks"]["duration_reached"])

    def test_independent_identity_and_report_tampering(self):
        self.generate()
        with self.assertRaises(ValueError):
            verify(self.bundle, "d" * 40, DIGEST)
        original = (self.bundle / "report.json").read_bytes()
        for update in (lambda r: r["summary"].update(samples=999),
                       lambda r: r.update(coverage_complete=False),
                       lambda r: r["coverage_checks"].update(collector_completed=1),
                       lambda r: r.update(offline_authenticity_verified=True),
                       lambda r: r.update(collection_elapsed_s=1)):
            with self.subTest(update=update):
                (self.bundle / "report.json").write_bytes(original)
                self.change_report(update)
                with self.assertRaises(ValueError):
                    verify(self.bundle, COMMIT, DIGEST)

    def test_changed_stream_and_rehashed_report_rejected(self):
        self.generate()
        path = self.bundle / "samples.jsonl"
        rows = path.read_text().splitlines()
        sample = json.loads(rows[0])
        sample["waiting"] = 123
        rows[0] = json.dumps(sample)
        path.write_text("\n".join(rows) + "\n")
        with self.assertRaises(ValueError):
            verify(self.bundle, COMMIT, DIGEST)
        self.change_report(lambda r: r.update(samples_sha256=hashlib.sha256(path.read_bytes()).hexdigest()))
        with self.assertRaises(ValueError):
            verify(self.bundle, COMMIT, DIGEST)

    def test_clock_drift_blocks_phase_alignment_not_sample_recomputation(self):
        self.generate(drift=3000)
        result = verify(self.bundle, COMMIT, DIGEST)
        self.assertTrue(result["coverage_complete"])
        self.assertEqual(result["clock_alignment"]["offset_spread_ms"], 3000)
        self.assertIsNone(result["clock_alignment"]["estimated_window"])
        with self.assertRaises(ValueError):
            verify(self.bundle, COMMIT, DIGEST, snapshot=self.root / "missing.sqlite")

    def test_authentication_loss_is_not_complete(self):
        self.assertEqual(self.generate(authentication_lost=True), 1)
        result = verify(self.bundle, COMMIT, DIGEST)
        self.assertFalse(result["coverage_complete"])
        self.assertIsNone(result["clock_alignment"]["estimated_window"])

    def test_disposable_snapshot_sidecar_rejected(self):
        self.generate()
        db = self.root / "snapshot.sqlite"
        db.touch()
        Path(str(db) + "-wal").touch()
        with self.assertRaises(ValueError):
            verify(self.bundle, COMMIT, DIGEST, snapshot=db)
