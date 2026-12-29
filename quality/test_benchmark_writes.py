from contextlib import closing
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch
import json
import hashlib

import soak_writes

from benchmark_writes import paired


class PairedWriteTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.paths = {name: Path(tmp.name) / name for name in ("before", "after")}
        for path in self.paths.values():
            with closing(sqlite3.connect(path)) as db:
                db.executescript("""
                    pragma journal_mode=wal;
                    create table jobs(id integer primary key,repo,num,kind,st,title,d,t0,t1,pr);
                    create table cost(id integer primary key,job,repo,t,day,w,md,sub,usd,state,usage_complete);
                    create table prs(repo,num,st,t0);
                """)

    def test_equal_counts_and_commit_telemetry(self):
        results = list(paired(self.paths, 1000, "2026-12-23", 4))
        self.assertEqual([r["schema"] for r in results], ["before", "after"])
        for result in results:
            self.assertEqual(result["jobs"], 4)
            self.assertTrue(0 <= result["commit_pct"] <= 100)
            self.assertGreater(result["active_jobs_per_s"], 0)

    def test_blocks_keep_independent_commits_and_charge_final_checkpoint(self):
        limits = {"before": 1000, "after": 4096}
        results = list(paired(self.paths, 1000, "2026-12-23", 8, limits, 2))
        for result in results:
            self.assertEqual(result["checkpoint_limit"], limits[result["schema"]])
            self.assertEqual(result["block"], 2)
            self.assertGreaterEqual(result["block_cv_pct"], 0)
            self.assertLessEqual(result["slowest_block_jobs_per_s"], result["active_jobs_per_s"])
            self.assertLessEqual(result["jobs_per_s_with_final_checkpoint"], result["active_jobs_per_s"])
        with self.assertRaises(ValueError):
            list(paired(self.paths, 1000, "2026-12-23", 5, limits, 2))

    def test_no_timings_before_both_receipts_verified(self):
        with closing(sqlite3.connect(self.paths["after"])) as db:
            db.execute("create trigger fault before insert on prs begin select raise(ignore); end")
        with self.assertRaisesRegex(RuntimeError, "incomplete or duplicated"):
            next(paired(self.paths, 1000, "2026-12-23", 2))

    def test_missing_relation_prevents_publishing_write_timings(self):
        with closing(sqlite3.connect(self.paths["after"])) as db:
            db.executescript("""
                pragma foreign_keys=off;
                create table fixture(id integer primary key references jobs(id));
                insert into fixture values (99);
            """)
        with self.assertRaisesRegex(RuntimeError, "integrity"):
            next(paired(self.paths, 1000, "2026-12-23", 2))

    def test_refuses_non_wal_database(self):
        with closing(sqlite3.connect(self.paths["before"])) as db:
            db.execute("pragma journal_mode=delete")
        with self.assertRaisesRegex(RuntimeError, "expected WAL"):
            next(paired(self.paths, 1000, "2026-12-23", 2))

    def test_soak_reopens_and_refuses_reuse(self):
        output = self.paths["before"].parent / "samples"
        with patch.object(soak_writes, "fixture", return_value=self.paths["before"]), \
                patch.object(soak_writes, "time") as clock:
            clock.monotonic.side_effect = [0, 0, 0, 0, 60, 60]
            clock.time.side_effect = [0, 0, 60]
            soak_writes.run(Path(__file__), output, 1)
            with self.assertRaises(FileExistsError):
                soak_writes.run(Path(__file__), output, 1)
        rows = (output / "samples.jsonl").read_text().splitlines()
        self.assertEqual(json.loads(rows[-1])["verified_jobs"], 10)

    def test_soak_gap_never_certifies(self):
        output = self.paths["before"].parent / "samples"
        with patch.object(soak_writes, "fixture", return_value=self.paths["before"]), \
                patch.object(soak_writes, "time") as clock:
            clock.monotonic.side_effect = [0, 0, 0, 0, 90]
            clock.time.side_effect = [0, 0, 90]
            with self.assertRaisesRegex(RuntimeError, "sampling gap"):
                soak_writes.run(Path(__file__), output, 1)
        self.assertNotIn("verified_jobs", (output / "samples.jsonl").read_text())

    def test_soak_digest_streams_binary_and_preserves_receipt(self):
        binary = self.paths["before"].parent / "binary"
        payload = bytes(range(256)) * 2049 + b"tail"
        binary.write_bytes(payload)
        expected = hashlib.sha256(payload).hexdigest()
        output = binary.parent / "streamed"
        # Fixture DB is disposable, and no binary is executed. Do not allow
        # whole-file materialization even for a binary spanning several chunks.
        with patch.object(soak_writes, "fixture", return_value=self.paths["before"]), \
                patch.object(soak_writes, "time") as clock, \
                patch.object(Path, "read_bytes", side_effect=AssertionError("whole-file read")):
            clock.monotonic.side_effect = [0, 0, 0, 0, 60, 60]
            clock.time.side_effect = [0, 0, 60]
            soak_writes.run(binary, output, 1)
        rows = [json.loads(line) for line in (output / "samples.jsonl").read_text().splitlines()]
        self.assertEqual(rows[0]["binary_sha256"], expected)
        self.assertEqual(rows[-1]["verified_jobs"], 10)
