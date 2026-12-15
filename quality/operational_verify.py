"""Independently recompute a collected P4.3 bundle and align optional phase data.

The signed manifest identifies the expected executable, not the authenticity
of offline samples. No credentials, network, deployment or live DB writes.
"""
import argparse
from contextlib import contextmanager, closing
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import stat
import subprocess
import sys

from operational_freshness import epoch
from operational_json import loads
from operational_peer_evidence import reference
from operational_phases import DAY_MS, summarize as summarize_phases
from operational_release_identity import trusted_reference
from operational_run import DURATION, coverage_checks
from operational_summary import MAX_LINE, MAX_ROWS, summarize

MAX_REPORT = 1024 * 1024
CLOCK_SPREAD_MS = 2000


@contextmanager
def regular_file(path, maximum):
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_NONBLOCK", 0)
                 | getattr(os, "O_NOFOLLOW", 0))
    with os.fdopen(fd, "rb") as stream:
        before = os.fstat(stream.fileno())
        if not stat.S_ISREG(before.st_mode) or not 0 < before.st_size <= maximum:
            raise ValueError("invalid evidence file")
        yield stream
        after = os.fstat(stream.fileno())
        if (before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (
                after.st_size, after.st_mtime_ns, after.st_ctime_ns):
            raise ValueError("evidence changed while reading")


class EvidenceReader:
    """Hash the actual bytes consumed by the summary, not a second read."""

    def __init__(self, stream):
        self.stream = stream
        self.digest = hashlib.sha256()
        self.rows = 0
        self.unknown_clocks = 0
        self.low = self.high = None

    def readline(self, limit):
        raw = self.stream.readline(limit)
        if not raw:
            return raw
        self.rows += 1
        if len(raw) > MAX_LINE or self.rows > MAX_ROWS:
            raise ValueError("sample bounds exceeded")
        self.digest.update(raw)
        item = loads(raw)
        if not isinstance(item, dict):
            raise ValueError("invalid sample")
        observed = item.get("observed_epoch_ms")
        completed = item.get("completed_elapsed_s")
        if (not epoch(observed) or type(completed) not in (int, float)
                or not 0 <= completed <= 1e15):
            self.unknown_clocks += 1
            return raw
        anchor = observed - round(completed * 1000)
        if not epoch(anchor):
            self.unknown_clocks += 1
            return raw
        self.low = anchor if self.low is None else min(self.low, anchor)
        self.high = anchor if self.high is None else max(self.high, anchor)
        return raw

    def window(self, complete):
        spread = None if self.low is None else self.high - self.low
        # These are observed wall/monotonic offsets, not an attested clock.
        # Intersect the estimated 24h windows instead of extrapolating beyond
        # the known duration. Unstable or unknown clocks prevent alignment.
        result = {"observed_offsets": self.rows - self.unknown_clocks,
                  "unknown_offsets": self.unknown_clocks, "offset_spread_ms": spread,
                  "max_allowed_spread_ms": CLOCK_SPREAD_MS,
                  "estimated_window": None}
        if (complete and self.rows >= 2 and self.unknown_clocks == 0
                and spread is not None and spread <= CLOCK_SPREAD_MS
                and epoch(self.low + DAY_MS) and self.high < self.low + DAY_MS):
            result["estimated_window"] = {"from_ms": self.high,
                                          "to_ms_exclusive": self.low + DAY_MS}
        return result


def canonical(value):
    # JSON comparison distinguishes booleans from numeric fields and refuses
    # nonfinite numbers even if the Python parser accepted them.
    return json.dumps(value, sort_keys=True, allow_nan=False, separators=(",", ":"))


def phase_report(snapshot, window):
    if window is None:
        raise ValueError("phase snapshot requires complete coverage and aligned clocks")
    snapshot = snapshot.resolve(strict=True)
    if not snapshot.is_file() or any(Path(str(snapshot) + suffix).exists()
                                     for suffix in ("-wal", "-shm", "-journal")):
        raise ValueError("use a standalone disposable SQLite backup, not a live database")
    before = snapshot.stat()
    with closing(sqlite3.connect(snapshot.as_uri() + "?mode=ro", uri=True, timeout=5)) as conn:
        conn.execute("pragma query_only=on")
        conn.execute("pragma trusted_schema=off")
        conn.execute("begin")
        result = summarize_phases(conn, window["from_ms"], window["to_ms_exclusive"])
    after = snapshot.stat()
    if (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (
            after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns, after.st_ctime_ns):
        raise ValueError("phase snapshot changed while reading")
    return {"scope": "caller_supplied_snapshot_estimated_session_window",
            "snapshot_identity_verified": False, "summary": result}


def verify(directory, commit, digest, *, snapshot=None):
    reference(commit, digest)
    with regular_file(directory / "report.json", MAX_REPORT) as stream:
        report = loads(stream.read(MAX_REPORT + 1))
    keys = {"schema", "scope", "source_commit", "binary_sha256", "samples_sha256",
            "collector_exit", "collection_elapsed_s", "coverage_checks", "coverage_complete",
            "offline_authenticity_verified", "summary"}
    if (not isinstance(report, dict) or set(report) != keys
            or type(report["schema"]) is not int or report["schema"] != 1
            or report["scope"] != "verified_local_observation_not_production_acceptance"
            or report["source_commit"] != commit or report["binary_sha256"] != digest
            or report["offline_authenticity_verified"] is not False
            or type(report["collector_exit"]) is not int or report["collector_exit"] not in (0, 2)
            or not isinstance(report["summary"], dict)):
        raise ValueError("invalid or mismatched report envelope")
    elapsed = report["collection_elapsed_s"]
    interval = report["summary"].get("requested_interval_s")
    if (type(elapsed) not in (int, float) or not 0 <= elapsed <= 1e15
            or type(interval) is not int or not 10 <= interval <= 3600):
        raise ValueError("invalid report timing")
    with regular_file(directory / "samples.jsonl", MAX_LINE * MAX_ROWS) as stream:
        reader = EvidenceReader(stream)
        summary = summarize(reader, interval, DURATION, expected_commit=commit, expected_digest=digest)
        raw_digest = reader.digest.hexdigest()
    if report["samples_sha256"] != raw_digest:
        raise ValueError("sample digest mismatch")
    if canonical(summary) != canonical(report["summary"]):
        raise ValueError("report summary differs from samples")
    last = summary["last_completed_elapsed_s"]
    if (last is None or elapsed + 0.002 < last
            or not summary["session_bound"] or not summary["sequence_bound"]
            or summary["terminal_sample_observed"] is not True):
        raise ValueError("collection envelope does not match terminal session")
    if ((report["collector_exit"] == 2) != (summary["statuses"]["authentication_lost"] == 1)
            or (report["collector_exit"] == 0 and summary["duration_reached"] is not True)):
        raise ValueError("collector exit does not match session")
    checks = coverage_checks(summary, elapsed, report["collector_exit"], interval)
    complete = all(checks.values())
    if (canonical(checks) != canonical(report["coverage_checks"])
            or report["coverage_complete"] is not complete):
        raise ValueError("coverage decision mismatch")
    clock = reader.window(complete)
    phases = phase_report(snapshot, clock["estimated_window"]) if snapshot is not None else None
    return {"scope": "offline_recomputation_not_production_acceptance",
            "source_commit": commit, "binary_sha256": digest,
            "samples_sha256": raw_digest, "report_matches_samples": True,
            "coverage_complete": complete, "coverage_checks": checks,
            "offline_authenticity_verified": False, "clock_alignment": clock,
            "phase_observations": phases, "summary": summary}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", type=Path, required=True)
    parser.add_argument("--metadata", type=Path, required=True)
    parser.add_argument("--public-key", required=True, help="independently trusted Ed25519 public key")
    parser.add_argument("--asset", choices=("apollo-office-linux-x64", "apollo-office-linux-arm64"),
                        required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--source-commit", required=True)
    parser.add_argument("--phase-snapshot", type=Path, help="operator-created standalone disposable backup")
    args = parser.parse_args()
    try:
        digest, claim = trusted_reference(args.metadata, args.public_key, args.asset,
                                          args.version, args.source_commit)
        result = verify(args.bundle, claim, digest, snapshot=args.phase_snapshot)
        print(json.dumps(result, allow_nan=False))
    except (OSError, ValueError, RecursionError, sqlite3.Error, subprocess.SubprocessError):
        print("invalid or unreadable evidence; no acceptance claim", file=sys.stderr)
        return 2
    return 0 if result["coverage_complete"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
