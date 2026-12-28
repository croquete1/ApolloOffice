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

    def test_final_created_during_copy_is_preserved(self):
        final = self.output / "snapshot.sqlite"
        original = preparation.copy_exact

        def create_final(reader, writer, remaining):
            original(reader, writer, remaining)
            final.write_bytes(b"other writer")

        with patch.object(preparation, "copy_exact", side_effect=create_final):
            with self.assertRaises(FileExistsError):
                preparation.prepare(self.source, self.output)
        self.assertEqual(final.read_bytes(), b"other writer")

    def test_directory_sync_failure_retracts_only_own_snapshot(self):
        for replace in (False, True):
            with self.subTest(replace=replace):
                output = self.root / str(replace)
                final = output / "snapshot.sqlite"

                def fail_sync(directory):
                    if final.exists():
                        if replace:
                            alternate = directory / "other"
                            alternate.write_bytes(b"replacement")
                            alternate.replace(final)
                        raise OSError("sync failed")

                with patch.object(preparation, "sync_directory", side_effect=fail_sync):
                    with self.assertRaisesRegex(OSError, "sync failed"):
                        preparation.prepare(self.source, output)
                if replace:
                    self.assertEqual(final.read_bytes(), b"replacement")
                else:
                    self.assertFalse(final.exists())

    def test_hard_linked_source_refused_before_copy(self):
        alias = self.root / "alias.sqlite"
        os.link(self.source, alias)
        with self.assertRaises(ValueError):
            preparation.prepare(alias, self.output)
        self.assertFalse(self.output.exists())

    @unittest.skipUnless(os.name == "posix", "requires symbolic links")
    def test_symbolic_source_refused_before_copy(self):
        alias = self.root / "alias.sqlite"
        alias.symlink_to(self.source)
        with self.assertRaises(ValueError):
            preparation.prepare(alias, self.output)
        self.assertFalse(self.output.exists())

    def test_change_during_link_is_rejected(self):
        link = os.link

        def change_before_link(pending, result, **kwargs):
            with pending.open("ab") as output:
                output.write(b"changed")
            link(pending, result, **kwargs)

        with patch.object(preparation.os, "link", side_effect=change_before_link):
            with self.assertRaisesRegex(ValueError, "content changed"):
                preparation.prepare(self.source, self.output)
        self.assertFalse((self.output / "snapshot.sqlite").exists())

    def test_inconsistent_index_prevents_publication_until_repaired(self):
        with closing(sqlite3.connect(self.source)) as conn:
            conn.create_collation("NOCASE", lambda a, b: (a < b) - (a > b))
            conn.execute("create index fixture on job_phase_log(st collate nocase)")
        with closing(sqlite3.connect(self.source)) as conn:
            self.assertEqual(conn.execute("pragma quick_check").fetchall(), [("ok",)])
            self.assertNotEqual(conn.execute("pragma integrity_check").fetchall(), [("ok",)])
        before = self.source.read_bytes()
        with self.assertRaisesRegex(ValueError, "integrity"):
            preparation.prepare(self.source, self.output)
        self.assertEqual(self.source.read_bytes(), before)
        self.assertFalse((self.output / "snapshot.sqlite").exists())
        with closing(sqlite3.connect(self.source)) as conn:
            conn.execute("reindex fixture")
        self.output = self.root / "repaired"
        self.assert_copy(self.source)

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
