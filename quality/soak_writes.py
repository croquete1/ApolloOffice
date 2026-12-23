"""Synthetic WAL soak only. Never accepts an existing database or P4.3 evidence."""
import argparse
from contextlib import closing
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import time

from benchmark_writes import fixture, prepare_writer, verify, write_job


def run(binary, output, minutes):
    output.mkdir(mode=0o700)
    now = datetime.now(timezone.utc)
    path = fixture(binary, output / "fixture", int(now.timestamp() * 1000), now.date().isoformat())
    with (output / "samples.jsonl").open("x", encoding="utf-8") as log:
        def record(**fields):
            print(json.dumps(dict(utc=datetime.now(timezone.utc).isoformat(), **fields)), file=log, flush=True)
            os.fsync(log.fileno())

        record(kind="synthetic-writes", minutes=minutes, sqlite=sqlite3.sqlite_version,
               binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest())
        start = time.monotonic()
        wall = time.time()
        count = 0

        def wait_for(minute):
            deadline = start + minute * 60
            time.sleep(max(0, deadline - time.monotonic()))
            if max(time.monotonic() - deadline, abs(time.time() - wall - minute * 60)) > 10:
                raise RuntimeError("sampling gap or clock discontinuity")

        with closing(sqlite3.connect(path, isolation_level=None)) as writer:
            prepare_writer(writer, False, 4096)
            for minute in range(minutes):
                wait_for(minute)
                at = datetime.now(timezone.utc)
                commits = []
                for _ in range(10):
                    count += 1
                    commits.append(write_job(writer, count, int(at.timestamp() * 1000), at.date().isoformat()))
                if minute % 60 == 0:
                    verify(path, count)
                record(minute=minute, jobs=count, commit_ns=commits)
            wait_for(minutes)
        verify(path, count)
        record(verified_jobs=count, elapsed_seconds=time.monotonic() - start)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--minutes", type=int, default=1440)
    args = parser.parse_args()
    if not 1 <= args.minutes <= 1440:
        parser.error("expected 1 to 1440 minutes")
    run(args.binary.resolve(strict=True), args.output.resolve(), args.minutes)
