"""Read timings from a completed, disposable tests/e2e.rs office.db.

Pass one or more fixture paths explicitly. No server, credentials or Git calls.
Worker pickup events split queue and approval waits from checkout preparation.
The final submit interval ends at durable completion, not at PR creation.
"""
import argparse
from contextlib import closing
import json
from pathlib import Path
import sqlite3

PREFIX = ("vet", "ready", "repro", "fix", "ci", "review", "gate", "approve", "submit")
MAX_EVENTS = 100
MAX_TIMESTAMP = 253402300799999


def intervals(rows, pickup):
    """Only the known single-fix fixture has an unambiguous timing breakdown."""
    phases = tuple(row[0] for row in rows)
    tail = phases[len(PREFIX):-1]
    if (len(rows) > MAX_EVENTS or phases[:len(PREFIX)] != PREFIX
            or phases[-1] != "done" or not tail or tail != ("gate", "submit") * (len(tail) // 2)):
        raise ValueError("unexpected, incomplete or excessive phase history")
    if any(row[2] != ("insert" if i == 0 else "update") for i, row in enumerate(rows)):
        raise ValueError("phase history has no unique starting point")
    times = [row[1] for row in rows]
    if (any(type(t) is not int or not 0 < t <= MAX_TIMESTAMP for t in times)
            or times != sorted(times)):
        raise ValueError("invalid or non-monotonic timestamps")
    if (len(pickup) != 1 or type(pickup[0]) is not int
            or not times[1] <= pickup[0] < times[2]):
        raise ValueError("missing or ambiguous pickup during ready")
    durations = [end - start for start, end in zip(times, times[1:])]
    result = dict(zip(PREFIX, durations))
    del result["ready"]
    result["queue_wait"] = pickup[0] - times[1]
    result["pickup_to_repro"] = times[2] - pickup[0]
    result["submit_dispatch"] = result.pop("submit")
    result["publication_gates"] = durations[len(PREFIX)::2]
    result["publication_attempts"] = durations[len(PREFIX) + 1::2]
    result["vet_to_done"] = times[-1] - times[0]
    return result


def profile(path):
    uri = path.resolve(strict=True).as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute("pragma trusted_schema=off")
        db.execute("begin")
        jobs = db.execute("select id,repo,num,kind,st,pr from jobs limit 2").fetchall()
        if len(jobs) != 1 or jobs[0][1:] != ("o/r", 1, "fix", "done", 100):
            raise ValueError("expected one completed E2E fixture job")
        job = jobs[0][0]
        rows = db.execute(
            "select st,t,origin from job_phase_log where job=? order by id limit ?",
            (job, MAX_EVENTS + 1),
        ).fetchall()
        if len(rows) < len(PREFIX):
            raise ValueError("missing fixture history")
        def pickups(start, end):
            return [row[0] for row in db.execute(
                "select t from ev where j=? and w='repro' and m='[local] takes o/r#1' "
                "and t>=? and t<? limit 2", (job, start, end)
            )]

        result = intervals(rows, pickups(rows[1][1], rows[2][1]))
        start, end = rows[len(PREFIX) - 1][1], rows[len(PREFIX)][1]
        submitted = pickups(start, end)
        if len(submitted) != 1 or type(submitted[0]) is not int:
            raise ValueError("missing or ambiguous pickup after approval")
        result["approval_wait"] = submitted[0] - start
        result["pickup_to_gate"] = end - submitted[0]
        return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path, nargs="+")
    args = parser.parse_args()
    print(json.dumps({"milliseconds": [profile(path) for path in args.fixtures]}))
