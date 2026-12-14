"""Summarize closed phase intervals from a disposable SQLite snapshot."""
import argparse
import json
from pathlib import Path
import sqlite3
import sys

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


def summarize(conn, start, end):
    if not (type(start) is int and type(end) is int
            and 0 < start < end <= MAX_MS and end - start <= DAY_MS):
        raise ValueError("invalid phase window")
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--snapshot", type=Path, required=True)
    parser.add_argument("--from-ms", type=int, required=True)
    parser.add_argument("--to-ms", type=int, required=True)
    args = parser.parse_args()
    try:
        uri = args.snapshot.resolve(strict=True).as_uri() + "?mode=ro"
        with sqlite3.connect(uri, uri=True, timeout=5) as conn:
            conn.execute("pragma query_only=on")
            result = summarize(conn, args.from_ms, args.to_ms)
    except (OSError, sqlite3.Error, ValueError):
        print("invalid or unreadable phase snapshot/window", file=sys.stderr)
        return 2
    print(json.dumps(result, allow_nan=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
