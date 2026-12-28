"""Summarize closed phase intervals from a disposable SQLite snapshot."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import stat
import sys

from operational_files import identity, regular_file
from sqlite_integrity import require_integrity

DAY_MS = 86_400_000
MAX_MS = 253_402_300_799_999
# Parked jobs are a known non-executing state, not an unknown or terminal phase.
PHASES = ("vet", "approve", "park", "hunt", "ready", "repro", "fix", "ci", "review", "gate", "submit")
TERMINAL = ("done", "drop", "x")

# Seek the preceding row by job and id, not by timestamp: clock rollback
# must remain detectable. Only closing transitions in the selected window
# are counted. The existing job_phase_log_job index supports each seek.
QUERY = """
select e.t, e.st, p.t, p.st, p.origin
from job_phase_log e
left join job_phase_log p on p.id=(
    select prior.id from job_phase_log prior
    where prior.job=e.job and prior.id<e.id order by prior.id desc limit 1
)
where e.origin='update' and typeof(e.t)='integer' and e.t>=? and e.t<?
"""


def validate_window(start, end):
    if not (type(start) is int and type(end) is int
            and 0 < start < end <= MAX_MS and end - start <= DAY_MS):
        raise ValueError("invalid phase window")


def summarize(conn, start, end):
    validate_window(start, end)
    phases = {phase: {"samples": 0, "min_ms": None, "max_ms": None, "total_ms": None}
              for phase in PHASES}
    excluded = dict.fromkeys(("missing_predecessor", "invalid_predecessor",
                              "unknown_phase", "terminal_predecessor"), 0)
    observed = 0
    for closed, target, opened, phase, origin in conn.execute(QUERY, (start, end)):
        observed += 1
        if origin is None:
            excluded["missing_predecessor"] += 1
        elif (origin not in ("insert", "update") or type(opened) is not int
              or not 0 < opened <= closed or phase == target):
            excluded["invalid_predecessor"] += 1
        elif phase not in PHASES + TERMINAL or target not in PHASES + TERMINAL:
            excluded["unknown_phase"] += 1
        elif phase in TERMINAL:
            excluded["terminal_predecessor"] += 1
        else:
            duration = closed - opened
            row = phases[phase]
            row["min_ms"] = duration if row["samples"] == 0 else min(row["min_ms"], duration)
            row["max_ms"] = duration if row["samples"] == 0 else max(row["max_ms"], duration)
            row["total_ms"] = (row["total_ms"] or 0) + duration
            row["samples"] += 1
    return {"from_ms": start, "to_ms_exclusive": end, "closing_transitions": observed,
            "excluded": excluded, "phases": phases}


def snapshot_identity(snapshot):
    info = snapshot.lstat()
    if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size <= 0
            or any(os.path.lexists(str(snapshot) + suffix)
                   for suffix in ("-wal", "-shm", "-journal"))):
        raise ValueError("use a standalone disposable SQLite backup, not a live database")
    return identity(info)


def summarize_snapshot(snapshot, start, end):
    """Use the same guarded read for standalone and bundled observations."""
    validate_window(start, end)
    snapshot = snapshot.parent.resolve(strict=True) / snapshot.name
    before = snapshot_identity(snapshot)
    # A clean WAL-mode database can have no sidecars until SQLite opens it.
    # Reject that format before opening a connection; use a rollback-journal
    # backup for offline inspection so the reader cannot create WAL/SHM files.
    with regular_file(snapshot, before[3]) as stream:
        header = stream.read(100)
    if (len(header) != 100 or header[:16] != b"SQLite format 3\x00"
            or header[18:20] != b"\x01\x01" or snapshot_identity(snapshot) != before):
        raise ValueError("use a stable rollback-journal SQLite backup")
    with closing(sqlite3.connect(snapshot.as_uri() + "?mode=ro", uri=True, timeout=5)) as conn:
        conn.execute("pragma query_only=on")
        conn.execute("pragma trusted_schema=off")
        conn.execute("begin")
        require_integrity(conn)
        result = summarize(conn, start, end)
        if snapshot_identity(snapshot) != before:
            raise ValueError("phase snapshot changed while reading")
    if snapshot_identity(snapshot) != before:
        raise ValueError("phase snapshot changed while reading")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--snapshot", type=Path, required=True,
                        help="standalone disposable rollback-journal SQLite backup")
    parser.add_argument("--from-ms", type=int, required=True)
    parser.add_argument("--to-ms", type=int, required=True)
    args = parser.parse_args()
    try:
        result = summarize_snapshot(args.snapshot, args.from_ms, args.to_ms)
    except (OSError, sqlite3.Error, ValueError):
        print("invalid or unreadable phase snapshot/window", file=sys.stderr)
        return 2
    print(json.dumps(result, allow_nan=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
