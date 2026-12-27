"""Single-writer SQLite comparison using two release schemas in disposable directories.

Run python quality/benchmark_writes.py BEFORE AFTER. Only use trusted binaries.
Each timed transaction represents a synthetic job, receipt and open PR, not
the daemon's dispatch protocol. --frames counts WAL pages instead of timing.
"""
import argparse
from contextlib import ExitStack, closing
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import shutil
import sqlite3
import statistics
import subprocess
import tempfile
import time

from benchmark_queue import seed, seed_cost_history
from sqlite_integrity import require_integrity

HISTORY = 30_000
WAITING = 100
REPOS = 32
LAST_JOB = HISTORY + WAITING


def fixture(binary, root, at, day):
    root.mkdir()
    env = {key: os.environ[key] for key in ("SystemRoot", "WINDIR") if key in os.environ}
    for key in ("PATH", "HOME", "TEMP", "TMP", "APPDATA", "LOCALAPPDATA", "USERPROFILE"):
        env[key] = str(root)
    data = root / "data"
    subprocess.run([binary, "--data", data, "status"], cwd=root, env=env,
                   check=True, stdout=subprocess.DEVNULL, timeout=60)
    path = data / "office.db"
    with closing(sqlite3.connect(path)) as db, db:
        seed(db, WAITING, HISTORY, HISTORY, REPOS, day, at)
        seed_cost_history(db, WAITING, HISTORY, REPOS, at)
    return path


def write_job(db, number, stamp, day):
    repo = f"fixture/r{number % REPOS:03}"
    job = LAST_JOB + number
    db.execute("begin immediate")
    db.execute("insert into jobs(id,repo,num,kind,st,title,d,t0,t1) "
               "values(?,?,?,'fix','ready','work','{}',?,?)", (job, repo, job, stamp, stamp))
    db.execute("update jobs set st='fix' where id=?", (job,))
    db.execute("insert into cost(job,repo,t,day,w,md,sub,usd,state,usage_complete) "
               "values(?,?,?,?,'fixer','fixture',0,null,'reserved',0)", (job, repo, stamp, day))
    db.execute("update cost set state='settled',usd=0.125,usage_complete=1 "
               "where id=last_insert_rowid()")
    db.execute("update jobs set st='done',pr=? where id=?", (job, job))
    db.execute("insert into prs(repo,num,st,t0) values(?,?,'open',?)", (repo, job, stamp))
    commit_start = time.perf_counter_ns()
    db.commit()
    return time.perf_counter_ns() - commit_start


def verify(path, count):
    with closing(sqlite3.connect(path)) as db:
        db.execute("pragma trusted_schema=off")
        db.execute("pragma query_only=on")
        db.execute("begin")
        try:
            require_integrity(db)
        except ValueError as error:
            raise RuntimeError("SQLite integrity check failed") from error
        totals = db.execute(
            "select count(*),count(distinct j.id) from jobs j join cost x on x.job=j.id "
            "and x.repo=j.repo join prs p on p.repo=j.repo and p.num=j.pr "
            "where j.id>? and j.pr=j.id and j.st='done' and x.state='settled' "
            "and x.usd=.125 and x.usage_complete=1 and p.st='open'", (LAST_JOB,)
        ).fetchone()
        if totals != (count, count):
            raise RuntimeError("incomplete or duplicated fixture after reopen")


def prepare_writer(db, frames, checkpoint=1000):
    if db.execute("pragma journal_mode").fetchone() != ("wal",):
        raise RuntimeError("expected WAL")
    db.execute("pragma synchronous=FULL")
    # Both daemon versions use a 16 MiB cache. Checkpoint settings are
    # per connection, so a newly opened Python connection must set them too.
    db.execute("pragma cache_size=-16384")
    if checkpoint not in (1000, 4096):
        raise ValueError("unsupported checkpoint policy")
    page_bytes = db.execute("pragma page_size").fetchone()[0]
    target = max(1000, min(checkpoint, 16 * 1024 * 1024 // page_bytes))
    pages = 0 if frames else target
    if db.execute(f"pragma wal_autocheckpoint={pages}").fetchone() != (pages,):
        raise RuntimeError("unexpected WAL checkpoint setting")
    if db.execute("pragma wal_checkpoint(truncate)").fetchone()[0]:
        raise RuntimeError("initial checkpoint busy")
    if db.execute("pragma synchronous").fetchone() != (2,):
        raise RuntimeError("expected FULL durability")


def paired(sources, at, day, count, checkpoints=None, block=1):
    """Alternate the first writer each block of independently committed jobs. Include checkpoint stalls in commit time."""
    labels = tuple(sources)
    if not 1 <= block <= count or count % block:
        raise ValueError("expected complete blocks")
    checkpoints = checkpoints or dict.fromkeys(labels, 1000)
    final = {}
    times = {key: [] for key in labels}
    commits = {key: [] for key in labels}
    with ExitStack() as stack:
        writers = {}
        for key, path in sources.items():
            db = stack.enter_context(closing(sqlite3.connect(path, isolation_level=None)))
            prepare_writer(db, False, checkpoints[key])
            writers[key] = db
        for batch in range(count // block):
            for key in labels if batch % 2 == 0 else labels[::-1]:
                for number in range(batch * block + 1, (batch + 1) * block + 1):
                    start = time.perf_counter_ns()
                    commit = write_job(writers[key], number, at + number, day)
                    times[key].append(time.perf_counter_ns() - start)
                    commits[key].append(commit)
        for key, db in writers.items():
            start = time.perf_counter_ns()
            if db.execute("pragma wal_checkpoint(truncate)").fetchone()[0]:
                raise RuntimeError("final checkpoint busy")
            final[key] = time.perf_counter_ns() - start
    for path in sources.values():
        verify(path, count)
    for key in labels:
        elapsed = sum(times[key])
        rates = [block * 1e9 / sum(times[key][i:i + block]) for i in range(0, count, block)]
        yield {"block_cv_pct": round(100 * statistics.pstdev(rates) / statistics.mean(rates), 2),
               "slowest_block_jobs_per_s": round(min(rates), 2),
               "schema": key, "sqlite": sqlite3.sqlite_version, "jobs": count,
               "checkpoint_limit": checkpoints[key], "block": block,
               "jobs_per_s_with_final_checkpoint": round(count * 1e9 / (elapsed + final[key]), 2),
               "commit_p99_ms": round(sorted(commits[key])[math.ceil(count * .99) - 1] / 1e6, 3),
               "max_commit_ms": round(max(commits[key]) / 1e6, 3),
               "active_jobs_per_s": round(count * 1e9 / elapsed, 2),
               "commit_pct": round(100 * sum(commits[key]) / elapsed, 2),
               "commit_p95_ms": round(sorted(commits[key])[math.ceil(count * .95) - 1] / 1e6, 3),
               "precommit_mean_ms": round((elapsed - sum(commits[key])) / count / 1e6, 3)}


def sample(path, at, day, seconds, frames, checkpoint=1000):
    with closing(sqlite3.connect(path, isolation_level=None)) as db:
        prepare_writer(db, frames, checkpoint)
        latencies = []
        start = time.perf_counter()
        while len(latencies) < frames if frames else time.perf_counter() - start < seconds:
            before = time.perf_counter()
            number = len(latencies) + 1
            write_job(db, number, at + number, day)
            latencies.append((time.perf_counter() - before) * 1000)
        duration = time.perf_counter() - start
        count = len(latencies)
        if frames:
            size = Path(str(path) + "-wal").stat().st_size
            page = db.execute("pragma page_size").fetchone()[0]
            pages, remainder = divmod(size - 32, page + 24)
            if remainder or pages <= 0:
                raise RuntimeError("unexpected WAL size")
            result = {"wal_frames": pages, "page_bytes": page}
        else:
            latencies.sort()
            result = {"checkpoint_limit": checkpoint, "jobs_per_s": round(count / duration, 2),
                      "ms": {q: round(latencies[math.ceil(q * count / 100) - 1], 3)
                             for q in (50, 95, 99, 100)}}
        if db.execute("pragma wal_checkpoint(truncate)").fetchone()[0]:
            raise RuntimeError("final checkpoint busy")
    verify(path, count)
    return {"jobs": count, **result}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--seconds", type=int, default=20)
    mode.add_argument("--frames", type=int, help="fixed jobs for WAL accounting only")
    mode.add_argument("--pairs", type=int, help="alternate writers for N pairs of durable jobs")
    parser.add_argument("--block", type=int, default=1, help="jobs per turn with --pairs")
    parser.add_argument("--checkpoints", nargs=2, choices=(1000, 4096), type=int,
                        default=(1000, 1000), metavar=("BEFORE", "AFTER"),
                        help="WAL page limits of the two daemon versions")
    args = parser.parse_args()
    checkpoints = dict(zip(("before", "after"), args.checkpoints))
    if args.block != 1 and (not args.pairs or args.block < 1 or args.pairs % args.block):
        parser.error("--block must divide --pairs")
    if args.pairs is not None and not 1 <= args.pairs <= 10000:
        parser.error("use 1–10000 pairs")
    if not 1 <= args.seconds <= 600 or (args.frames is not None and not 1 <= args.frames <= 5000):
        parser.error("use 1–600 seconds or 1–5000 jobs")
    now = datetime.now(timezone.utc)
    at, day = int(now.timestamp() * 1000), now.date().isoformat()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        sources = {label: fixture(binary.resolve(strict=True), root / label, at, day)
                   for label, binary in (("before", args.before), ("after", args.after))}
        if args.pairs:
            for result in paired(sources, at, day, args.pairs, checkpoints, args.block):
                print(json.dumps(result), flush=True)
            return
        order = ["before", "after"]
        for label in order if args.frames else order + order[::-1]:
            path = root / "sample.db"
            shutil.copyfile(sources[label], path)
            results = sample(path, at, day, args.seconds, args.frames, checkpoints[label])
            print(json.dumps({"schema": label, "sqlite": sqlite3.sqlite_version, **results}), flush=True)


if __name__ == "__main__":
    main()
