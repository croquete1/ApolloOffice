"""Exercise the guarded phase reader using disposable real SQLite files."""
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import operational_phases as phases
from operational_verify import phase_report


class SnapshotTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name) / "snapshot.sqlite"
        with closing(sqlite3.connect(self.path)) as conn:
            conn.executescript("""
                create table job_phase_log(id integer primary key,job int,st text,t int,origin text);
                insert into job_phase_log values(1,1,'ready',90,'insert'),(2,1,'fix',120,'update');
            """)
            conn.commit()

    def cli(self):
        return subprocess.run([sys.executable, phases.__file__, "--snapshot", str(self.path),
                               "--from-ms", "100", "--to-ms", "200"],
                              capture_output=True, text=True, timeout=15)

    def verify_phase(self):
        return phase_report(self.path, {"from_ms": 100, "to_ms_exclusive": 200})

    def test_missing_parent_prevents_standalone_and_bundled_phase_evidence(self):
        with closing(sqlite3.connect(self.path)) as conn:
            conn.executescript("""
                pragma foreign_keys=off;
                create table evidence(id integer primary key references job_phase_log(id));
                insert into evidence values (9);
            """)
            self.assertEqual(conn.execute("pragma integrity_check").fetchall(), [("ok",)])
        before = self.path.read_bytes()
        with self.assertRaisesRegex(ValueError, "relationship"):
            self.verify_phase()
        result = self.cli()
        self.assertEqual(result.returncode, 2)
        self.assertFalse(result.stdout)
        self.assertEqual(self.path.read_bytes(), before)
        with closing(sqlite3.connect(self.path)) as conn, conn:
            conn.execute("update evidence set id=1")
        self.assertEqual(json.loads(self.cli().stdout), self.verify_phase()["summary"])

    def test_invalid_window_fails_before_reading_input(self):
        with patch.object(phases, "snapshot_identity") as inspect:
            with self.assertRaisesRegex(ValueError, "invalid phase window"):
                phases.summarize_snapshot(self.path, 200, 100)
            inspect.assert_not_called()

    def test_hard_linked_snapshot_rejected_before_connection(self):
        os.link(self.path, self.path.with_suffix(".alias"))
        with patch.object(phases.sqlite3, "connect") as connect:
            with self.assertRaises(ValueError):
                self.verify_phase()
            connect.assert_not_called()

    @unittest.skipUnless(os.name == "posix", "requires symbolic links")
    def test_symbolic_snapshot_rejected_by_both_consumers(self):
        alias = self.path.with_suffix(".alias")
        alias.symlink_to(self.path)
        self.path = alias
        with self.assertRaises(ValueError):
            self.verify_phase()
        self.assertEqual(self.cli().returncode, 2)

    def test_positive_both_consumers_and_no_mutation(self):
        before = hashlib.sha256(self.path.read_bytes()).digest()
        expected = phases.summarize_snapshot(self.path, 100, 200)
        self.assertEqual(expected["phases"]["ready"]["total_ms"], 30)
        result = self.cli()
        self.assertEqual(result.returncode, 0)
        self.assertEqual(json.loads(result.stdout), expected)
        self.assertEqual(self.verify_phase()["summary"], expected)
        self.assertEqual(hashlib.sha256(self.path.read_bytes()).digest(), before)
        self.assertEqual(list(self.path.parent.iterdir()), [self.path])

    def test_sidecars_rejected_by_both_consumers(self):
        for suffix in ("-wal", "-shm", "-journal"):
            with self.subTest(suffix=suffix):
                side = Path(str(self.path) + suffix)
                side.touch()
                with self.assertRaises(ValueError):
                    self.verify_phase()
                self.assertEqual(self.cli().returncode, 2)
                side.unlink()

    @unittest.skipUnless(os.name == "posix", "requires symbolic links")
    def test_dangling_sidecar_rejected(self):
        side = Path(str(self.path) + "-wal")
        side.symlink_to(self.path.parent / "absent")
        with self.assertRaises(ValueError):
            phases.summarize_snapshot(self.path, 100, 200)

    def test_real_wal_rejected(self):
        with closing(sqlite3.connect(self.path)) as conn:
            self.assertEqual(conn.execute("pragma journal_mode=wal").fetchone()[0], "wal")
            conn.execute("insert into job_phase_log values(3,1,'done',160,'update')")
            conn.commit()
            self.assertTrue(Path(str(self.path) + "-wal").exists())
            self.assertEqual(self.cli().returncode, 2)
            with self.assertRaises(ValueError):
                self.verify_phase()

    def test_wal_header_without_sidecars_rejected_without_creating_them(self):
        with closing(sqlite3.connect(self.path)) as conn:
            self.assertEqual(conn.execute("pragma journal_mode=wal").fetchone()[0], "wal")
        self.assertEqual(list(self.path.parent.iterdir()), [self.path])
        self.assertEqual(self.cli().returncode, 2)
        with self.assertRaises(ValueError):
            self.verify_phase()
        self.assertEqual(list(self.path.parent.iterdir()), [self.path])

    def assert_changed_snapshot_rejected(self, change):
        original = phases.summarize

        def changed(conn, start, end):
            result = original(conn, start, end)
            change()
            return result

        with patch.object(phases, "summarize", side_effect=changed):
            with self.assertRaises(ValueError):
                self.verify_phase()

    def test_changed_timestamp_rejected(self):
        def change():
            before = self.path.stat()
            os.utime(self.path, ns=(before.st_atime_ns, before.st_mtime_ns + 2_000_000_000))
        self.assert_changed_snapshot_rejected(change)

    def test_new_sidecar_rejected(self):
        self.assert_changed_snapshot_rejected(lambda: Path(str(self.path) + "-journal").touch())

    @unittest.skipUnless(os.name == "posix", "replacement of open file requires POSIX")
    def test_replaced_snapshot_rejected(self):
        def change():
            replacement = self.path.with_suffix(".copy")
            replacement.write_bytes(self.path.read_bytes())
            replacement.replace(self.path)
        self.assert_changed_snapshot_rejected(change)


if __name__ == "__main__":
    unittest.main()
