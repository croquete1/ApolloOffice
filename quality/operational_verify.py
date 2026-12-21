"""Independently recompute a collected P4.3 bundle and align optional phase data.

The signed manifest identifies the expected executable, not the authenticity
of offline samples. No credentials, network, deployment or live DB writes.
"""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import sys

from operational_evidence import MAX_REPORT, DigestReader, regular_file, validate_session
from operational_freshness import epoch
from operational_json import loads
from operational_peer_evidence import reference
from operational_phases import DAY_MS, summarize_snapshot
from operational_release_identity import trusted_reference
from operational_run import DURATION, coverage_checks
from operational_sample import valid_collection_window
from operational_summary import MAX_LINE, MAX_ROWS, summarize

CLOCK_SPREAD_MS = 2000


class EvidenceReader(DigestReader):
    """Add clock alignment to the byte-bound offline summary."""

    def __init__(self, stream):
        super().__init__(stream)
        self.timings = 0
        self.unknown_clocks = 0
        self.low = self.high = None

    def observe_timing(self, observed, completed):
        """Use the exact decoded fields already checked by the summarizer."""
        self.timings += 1
        if (not epoch(observed) or type(completed) not in (int, float)
                or not 0 <= completed <= 1e15):
            self.unknown_clocks += 1
            return
        anchor = observed - round(completed * 1000)
        if not epoch(anchor):
            self.unknown_clocks += 1
            return
        self.low = anchor if self.low is None else min(self.low, anchor)
        self.high = anchor if self.high is None else max(self.high, anchor)

    def window(self, complete):
        if self.timings != self.rows:
            raise ValueError("incomplete sample timing observations")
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
    result = summarize_snapshot(snapshot, window["from_ms"], window["to_ms_exclusive"])
    return {"scope": "caller_supplied_snapshot_estimated_session_window",
            "snapshot_identity_verified": False, "summary": result}


def observed_stability(summary, coverage_complete, clock, *, expected_version=None):
    """Distinguish uninterrupted sampled evidence from mere time coverage.

    This does not establish continuous uptime, workload health or authenticity.
    Unknown generation/counter evidence is not a successful stability check.
    """
    successful = summary["statuses"]["ok"]
    generations = summary["daemon_generation_observations"]
    counters = summary["gh_cli_observed_intervals"]
    versions = summary["daemon_versions"]
    source = summary["source_clock_observations"]
    checks = {
        "coverage_complete": coverage_complete,
        "all_samples_successful": successful >= 2 and successful == summary["samples"],
        "single_observed_generation": successful >= 2
            and generations["known_samples"] == successful
            and generations["unknown_successful_samples"] == 0
            and generations["distinct"] == 1
            and generations["observed_changes"] == 0,
        "comparable_counter_intervals": successful >= 2
            and counters["valid_samples"] == successful
            and counters["comparable_intervals"] == successful - 1
            and counters["discontinuities"] == 0,
        "single_observed_version": successful >= 2
            and len(versions) == 1
            and sum(versions.values()) == successful
            and summary["daemon_version_unknown_samples"] == 0,
        "clock_aligned": clock["estimated_window"] is not None,
        # Coverage allows a bounded-age repeated timestamp. Strict sampled
        # stability additionally requires advancing source observations.
        "source_clock_progress": successful >= 2
            and source["adjacent_comparable_pairs"] == successful - 1
            and source["repeated_source_timestamp_pairs"] == 0
            and source["regressed_source_timestamp_pairs"] == 0,
    }
    # A constant but wrong version is not a successful signed-reference check.
    # Programmatic callers without a reference retain the sampled-only verdict.
    matches = None if expected_version is None else (
        successful >= 2 and versions == {expected_version: successful})
    if matches is not None:
        checks["matches_expected_version"] = matches
    return {"scope": "sampled_stability_not_continuous_uptime_or_workload_health",
            "expected_version": expected_version, "expected_version_matches": matches,
            "checks": checks, "all_checks_pass": all(checks.values())}


def verify(directory, commit, digest, *, snapshot=None, expected_version=None):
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
            or not valid_collection_window(DURATION, interval)):
        raise ValueError("invalid report timing")
    with regular_file(directory / "samples.jsonl", MAX_LINE * MAX_ROWS) as stream:
        reader = EvidenceReader(stream)
        summary = summarize(reader, interval, DURATION, expected_commit=commit,
                            expected_digest=digest, observe_timing=reader.observe_timing)
        raw_digest = reader.hexdigest()
    if report["samples_sha256"] != raw_digest:
        raise ValueError("sample digest mismatch")
    if canonical(summary) != canonical(report["summary"]):
        raise ValueError("report summary differs from samples")
    validate_session(summary, elapsed, report["collector_exit"])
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
            "observed_stability": observed_stability(
                summary, complete, clock, expected_version=expected_version),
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
    parser.add_argument("--phase-snapshot", type=Path, help="operator-created standalone disposable rollback-journal backup")
    parser.add_argument("--require-stable-observation", action="store_true",
                        help="also require all sampled stability checks; not proof of continuous uptime")
    args = parser.parse_args()
    try:
        digest, claim = trusted_reference(args.metadata, args.public_key, args.asset,
                                          args.version, args.source_commit)
        result = verify(args.bundle, claim, digest, snapshot=args.phase_snapshot,
                        expected_version=args.version)
        print(json.dumps(result, allow_nan=False))
    except (OSError, ValueError, RecursionError, sqlite3.Error, subprocess.SubprocessError):
        print("invalid or unreadable evidence; no acceptance claim", file=sys.stderr)
        return 2
    accepted = result["coverage_complete"] and (
        not args.require_stable_observation or result["observed_stability"]["all_checks_pass"])
    return 0 if accepted else 1


if __name__ == "__main__":
    raise SystemExit(main())
