"""Prepare a new disposable rollback-journal copy of an offline SQLite backup."""
import argparse
from contextlib import closing
import os
from pathlib import Path
import sqlite3
import sys

from operational_files import regular_file
from operational_phases import snapshot_identity


def copy_exact(reader, writer, remaining):
    """Never allocate disk beyond the initially observed backup size."""
    if remaining < 0:
        raise ValueError("invalid source backup size")
    while remaining:
        chunk = reader.read(min(remaining, 1024 * 1024))
        if not chunk:
            raise ValueError("source backup shrank during copying")
        writer.write(chunk)
        remaining -= len(chunk)
    if reader.read(1):
        raise ValueError("source backup grew during copying")


def prepare(source, directory):
    source = source.parent.resolve(strict=True) / source.name
    before = snapshot_identity(source)
    with regular_file(source, before[3]) as reader:
        if snapshot_identity(source) != before:
            raise ValueError("source backup changed before copying")
        header = reader.read(100)
        if (len(header) != 100 or header[:16] != b"SQLite format 3\x00"
                or header[18:20] not in (b"\x01\x01", b"\x02\x02")):
            raise ValueError("invalid SQLite backup header")
        directory.mkdir(mode=0o700)
        pending = directory / ".snapshot.pending"
        fd = os.open(pending, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as writer:
            writer.write(header)
            copy_exact(reader, writer, before[3] - len(header))
            writer.flush()
            os.fsync(writer.fileno())
            if writer.tell() != before[3]:
                raise ValueError("source backup size changed")
            created = os.fstat(writer.fileno())
        if snapshot_identity(source) != before:
            raise ValueError("source backup changed during copying")
    # Never open the source through SQLite: a clean WAL header can cause
    # SQLite to create auxiliary files. All conversion is on the new copy.
    snapshot_identity(pending)
    if not os.path.samestat(created, pending.lstat()):
        raise ValueError("pending snapshot replaced")
    with closing(sqlite3.connect(pending.absolute().as_uri() + "?mode=rw", uri=True, timeout=5)) as conn:
        conn.execute("pragma trusted_schema=off")
        if conn.execute("pragma journal_mode=delete").fetchone() != ("delete",):
            raise ValueError("copy could not be converted to rollback journal")
        conn.execute("pragma query_only=on")
        if conn.execute("pragma quick_check").fetchall() != [("ok",)]:
            raise ValueError("invalid SQLite copy")
        conn.execute("select id,job,st,t,origin from job_phase_log limit 0")
    converted = snapshot_identity(pending)
    if not os.path.samestat(created, pending.lstat()):
        raise ValueError("converted snapshot replaced")
    with pending.open("rb+") as stream:
        if not os.path.samestat(created, os.fstat(stream.fileno())):
            raise ValueError("converted snapshot replaced")
        header = stream.read(100)
        if len(header) != 100 or header[18:20] != b"\x01\x01":
            raise ValueError("copy remains in WAL mode")
        os.fsync(stream.fileno())
    result = directory / "snapshot.sqlite"
    if snapshot_identity(pending) != converted:
        raise ValueError("converted snapshot changed")
    publish_snapshot(pending, result, created, converted)
    return result


def sync_directory(directory):
    if os.name == "posix":
        fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def publish_snapshot(pending, result, created, converted):
    """Refuse collisions, including a final name created during conversion."""
    os.link(pending, result, follow_symlinks=False)
    try:
        if not all(os.path.samestat(created, path.lstat()) for path in (pending, result)):
            raise ValueError("snapshot replaced during publication")
        pending.unlink()
        published = snapshot_identity(result)
        # Adding/removing a link can change ctime, but not data or mtime.
        if published[:-1] != converted[:-1]:
            raise ValueError("published snapshot content changed")
        sync_directory(result.parent)
        if snapshot_identity(result) != published or not os.path.samestat(created, result.lstat()):
            raise ValueError("published snapshot changed")
    except (OSError, ValueError, KeyboardInterrupt):
        # The operator must keep the directory private. Never retract a known
        # replacement when a sync or identity check fails.
        try:
            current = result.lstat()
        except FileNotFoundError:
            current = None
        if current is not None and os.path.samestat(created, current):
            result.unlink()
            sync_directory(result.parent)
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True, help="closed, operator-created standalone backup; never live DB")
    parser.add_argument("--output", type=Path, required=True, help="new private directory")
    args = parser.parse_args()
    try:
        prepare(args.source, args.output)
    except (OSError, sqlite3.Error, ValueError):
        print("snapshot preparation failed; discard any incomplete output directory", file=sys.stderr)
        return 2
    print("snapshot.sqlite prepared in output directory")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
