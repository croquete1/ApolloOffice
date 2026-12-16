"""Use actual SQLite backup files; never touch a live Apollo database."""
from contextlib import closing
import hashlib
import io
import os
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch

import prepare_phase_snapshot as preparation


class PrepareSnapshotTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.source = self.root / "source.sqlite"
        self.output = self.root / "output"
        with closing(sqlite3.connect(self.source)) as conn:
            conn.executescript("""
                create table job_phase_log(id integer primary key,job int,st text,t int,origin text);
                insert into job_phase_log values(1,1,'ready',90,'insert'),(2,1,'fix',120,'update');
            """)
            conn.commit()

    def assert_copy(self, source):
        before = hashlib.sha256(source.read_bytes()).digest()
        result = preparation.prepare(source, self.output)
        self.assertEqual(result, self.output / "snapshot.sqlite")
        self.assertEqual(result.read_bytes()[18:20], b"\x01\x01")
        with closing(sqlite3.connect(result.as_uri() + "?mode=ro", uri=True)) as conn:
            self.assertEqual(conn.execute("select st from job_phase_log order by id").fetchall(),
                             [("ready",), ("fix",)])
        self.assertEqual(hashlib.sha256(source.read_bytes()).digest(), before)
        self.assertEqual(list(self.output.iterdir()), [result])
        self.assertFalse(any(Path(str(source) + suffix).exists()
                             for suffix in ("-wal", "-shm", "-journal")))

    def test_existing_rollback_backup(self):
        self.assert_copy(self.source)

    def test_real_wal_backup_converted_only_in_new_copy(self):
        backup = self.root / "backup.sqlite"
        with closing(sqlite3.connect(self.source)) as source:
            self.assertEqual(source.execute("pragma journal_mode=wal").fetchone(), ("wal",))
            with closing(sqlite3.connect(backup)) as target:
                source.backup(target)
        self.assertEqual(backup.read_bytes()[18:20], b"\x02\x02")
        self.assert_copy(backup)
        self.assertEqual(backup.read_bytes()[18:20], b"\x02\x02")

    def test_active_wal_rejected_without_output(self):
        with closing(sqlite3.connect(self.source)) as conn:
            conn.execute("pragma journal_mode=wal")
            conn.execute("insert into job_phase_log values(3,1,'done',180,'update')")
            conn.commit()
            self.assertTrue(Path(str(self.source) + "-wal").exists())
            with self.assertRaises(ValueError):
                preparation.prepare(self.source, self.output)
        self.assertFalse(self.output.exists())

    def test_existing_output_not_overwritten(self):
        self.output.mkdir()
        sentinel = self.output / "snapshot.sqlite"
        sentinel.write_bytes(b"sentinel")
        with self.assertRaises(FileExistsError):
            preparation.prepare(self.source, self.output)
        self.assertEqual(sentinel.read_bytes(), b"sentinel")

    def test_changed_source_not_published(self):
        original = preparation.copy_exact

        def changed(reader, writer, remaining):
            original(reader, writer, remaining)
            before = self.source.stat()
            os.utime(self.source, ns=(before.st_atime_ns, before.st_mtime_ns + 2_000_000_000))

        with patch.object(preparation, "copy_exact", side_effect=changed):
            with self.assertRaises(ValueError):
                preparation.prepare(self.source, self.output)
        self.assertFalse((self.output / "snapshot.sqlite").exists())

    def test_growing_source_cannot_extend_pending_copy(self):
        size = self.source.stat().st_size
        original = preparation.copy_exact

        def changed(reader, writer, remaining):
            with self.source.open("ab") as stream:
                stream.write(b"x" * (2 * size))
            return original(reader, writer, remaining)

        with patch.object(preparation, "copy_exact", side_effect=changed):
            with self.assertRaisesRegex(ValueError, "grew"):
                preparation.prepare(self.source, self.output)
        self.assertEqual((self.output / ".snapshot.pending").stat().st_size, size)
        self.assertFalse((self.output / "snapshot.sqlite").exists())

    def test_copy_exact_checks_short_and_long_streams(self):
        for data, size, error in ((b"ab", 3, "shrank"), (b"abcd", 3, "grew"),
                                  (b"", -1, "invalid")):
            with self.subTest(data=data, size=size):
                target = io.BytesIO()
                with self.assertRaisesRegex(ValueError, error):
                    preparation.copy_exact(io.BytesIO(data), target, size)
                self.assertLessEqual(target.tell(), max(0, size))
        target = io.BytesIO()
        preparation.copy_exact(io.BytesIO(b"abc"), target, 3)
        self.assertEqual(target.getvalue(), b"abc")

    def test_missing_phase_schema_not_published(self):
        with closing(sqlite3.connect(self.source)) as conn:
            conn.execute("drop table job_phase_log")
            conn.commit()
        with self.assertRaises(sqlite3.Error):
            preparation.prepare(self.source, self.output)
        self.assertFalse((self.output / "snapshot.sqlite").exists())

    def test_invalid_header_rejected_before_directory_creation(self):
        self.source.write_bytes(b"not a SQLite file")
        with self.assertRaises(ValueError):
            preparation.prepare(self.source, self.output)
        self.assertFalse(self.output.exists())


if __name__ == "__main__":
    unittest.main()
