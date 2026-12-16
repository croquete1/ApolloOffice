"""Round-trip the real evidence writer and verifier; no live daemon required."""
import hashlib
import json
from pathlib import Path
import sqlite3
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from operational_run import DURATION, run
from operational_verify import verify

START = 1700000000000
COMMIT = "a" * 40
DIGEST = "b" * 64


class EvidenceVerificationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bundle = self.root / "evidence"
        self.peer = SimpleNamespace(source_commit=COMMIT, digest=DIGEST)

    def generate(self, drift=0, authentication_lost=False, elapsed_override=None):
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
                    row.update(peer_evidence="accepted_socket_before_request", source_time_ms=epoch)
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

    def test_round_trip_and_aligned_snapshot(self):
        self.assertEqual(self.generate(), 0)
        db = self.root / "snapshot.sqlite"
        with sqlite3.connect(db) as conn:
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
