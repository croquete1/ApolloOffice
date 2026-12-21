"""Collect one verified 24-hour session into a new private evidence directory.

No deployment, release, state changes or automatic P4 acceptance. The report
describes observed coverage, not continuous uptime or authenticated offline data.
"""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import time

from operational_counters import GH_COUNTERS, MAX_U64, comparable_delta
from operational_evidence import MAX_REPORT, DigestReader, regular_file, validate_session
from operational_freshness import epoch
from operational_peer_session import resolve_peer
from operational_sample import (
    AuthenticationLost, collect, gh_observation, read_token, sample,
    valid_collection_window, validate_sample_target,
)
from operational_summary import MAX_LINE, MAX_ROWS, summarize

DURATION = 86400


def coverage_checks(summary, elapsed, exit_code, interval):
    coverage = summary["successful_observation_coverage"]
    peer = summary["peer_evidence_observations"]
    successful = summary["statuses"]["ok"]
    source = summary["source_clock_observations"]
    return {
        "collector_completed": exit_code == 0,
        "duration_reached": elapsed >= DURATION and summary["duration_reached"] is True,
        "single_ordered_session": summary["session_bound"] and summary["sequence_bound"]
                                  and summary["terminal_sample_observed"] is True,
        "successful_peer_observations": successful >= 2
            and peer["configured_reference_matches_expected"] is True
            and peer["accepted_socket_before_request_samples"] == successful,
        "successful_coverage": successful >= 2
            and coverage["start_gap_s"] is not None
            and coverage["start_gap_s"] <= 2 * interval
            and coverage["end_gap_s"] is not None
            and coverage["end_gap_s"] <= 2 * interval
            and coverage["gaps_over_twice_interval"] == 0,
        "source_clock_observed": successful >= 2
            and source["source_timestamp_samples"] == successful
            and source["age_samples"] == successful
            and source["future_source_timestamp_samples"] == 0
            and source["age_over_threshold_samples"] == 0
            and source["regressed_source_timestamp_pairs"] == 0,
    }


def _preflight_observation(row, observed, interval, peer):
    """Return bounded, non-sensitive checks and validated counters."""
    verified = (row.get("peer_evidence") == "accepted_socket_before_request"
                and row.get("daemon_version") == peer.version)
    source = row.get("source_time_ms")
    fresh = (epoch(source) and epoch(observed)
             and 0 <= observed - source <= 2 * interval * 1000)
    counters = gh_observation(row.get("gh_cli"))
    if counters is not None and any(counters[key] == MAX_U64 for key in GH_COUNTERS):
        counters = None
    return verified, fresh, counters


def preflight(port, token, interval, peer):
    """Up to two verified reads; no bundle or operational acceptance claim."""
    if not valid_collection_window(DURATION, interval):
        raise ValueError("invalid preflight interval")
    observations = []
    outcomes = []
    for index in range(2):
        if index:
            time.sleep(10)
        try:
            result = sample(port, token, peer=peer)
        except AuthenticationLost:
            outcomes.append("authentication_lost")
            break
        status = result.get("status")
        # Só publicar rótulos conhecidos, nunca detalhes da resposta.
        outcomes.append(status if status in ("ok", "http_error", "response_too_large")
                        else "unavailable")
        if status != "ok":
            break
        verified, fresh, counters = _preflight_observation(
            result, time.time_ns() // 1_000_000, interval, peer)
        observations.append((result, verified, fresh, counters))
        # A second read cannot repair a failed prerequisite of the first.
        # Retain separate first-read diagnostics rather than inventing a pair.
        if index == 0 and not (verified and fresh and counters is not None):
            break
    complete = len(observations) == 2
    checks = {
        "first_peer_and_version": bool(observations) and observations[0][1],
        "first_fresh_source_clock": bool(observations) and observations[0][2],
        "first_cli_counters_usable": bool(observations) and observations[0][3] is not None,
        "two_successful_reads": complete,
        "verified_peer_and_version": complete and all(row[1] for row in observations),
        "fresh_source_clock": complete and all(row[2] for row in observations),
        "source_clock_progress": complete and all(
            epoch(row[0].get("source_time_ms")) for row in observations)
            and observations[1][0]["source_time_ms"] > observations[0][0]["source_time_ms"],
    }
    counters = [row[3] for row in observations]
    checks["comparable_cli_counters"] = (complete and all(row is not None for row in counters)
        and comparable_delta(counters[0], counters[1], GH_COUNTERS) is not None)
    return {"scope": "readiness_probe_not_24h_acceptance", "checks": checks,
            "read_outcomes": outcomes, "ready": all(checks.values())}


def private_file(path, *, dir_fd=None):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=dir_fd)
    return os.fdopen(fd, "w", encoding="utf-8", newline="\n")


def publish_report(directory, report):
    # The writer must respect the same serialized byte bound as the verifier.
    encoded = json.dumps(report, allow_nan=False, indent=2) + "\n"
    if len(encoded.encode("utf-8")) > MAX_REPORT:
        raise ValueError("report exceeds verification size limit")
    pending, final = ".report.pending", "report.json"
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        with private_file(pending, dir_fd=fd) as output:
            created = os.fstat(output.fileno())

            def owns(name):
                try:
                    current = os.stat(name, dir_fd=fd, follow_symlinks=False)
                except FileNotFoundError:
                    return False
                return os.path.samestat(created, current)

            linked = False
            try:
                output.write(encoded)
                output.flush()
                os.fsync(output.fileno())
                if not owns(pending):
                    raise OSError("pending report changed")
                # Linking is atomic and refuses an existing destination, including
                # a dangling symlink. Never fall back to replacing another report.
                os.link(pending, final, src_dir_fd=fd, dst_dir_fd=fd, follow_symlinks=False)
                linked = True
                if not owns(final) or not owns(pending):
                    raise OSError("report changed during publication")
                os.unlink(pending, dir_fd=fd)
                os.fsync(fd)
                if not owns(final) or not os.path.samestat(os.fstat(fd), os.lstat(directory)):
                    raise OSError("report destination changed")
            except (OSError, KeyboardInterrupt):
                # Retract only our own entries on known failure. This does not
                # provide isolation from a writer racing the check and unlink.
                if linked and owns(final):
                    os.unlink(final, dir_fd=fd)
                if owns(pending):
                    os.unlink(pending, dir_fd=fd)
                os.fsync(fd)
                raise
    finally:
        os.close(fd)


def run(directory, port, token, interval, peer):
    # A janela inválida não pode consumir o diretório exclusivo de evidência.
    if not valid_collection_window(DURATION, interval):
        raise ValueError("duration 10..86400 and interval 10..3600 required")
    validate_sample_target(port, token, peer=peer)
    # Exclusive directory: never resume/mix sessions or overwrite evidence.
    directory.mkdir(mode=0o700)
    samples = directory / "samples.jsonl"
    started = time.monotonic()
    with private_file(samples) as output:
        try:
            exit_code = collect(port, token, DURATION, interval, peer=peer, output=output)
        finally:
            output.flush()
            os.fsync(output.fileno())
    elapsed = time.monotonic() - started
    # Bind the digest to the actual bytes analyzed, with no second pass.
    # This is integrity evidence, not an offline authenticity signature.
    with regular_file(samples, MAX_LINE * MAX_ROWS) as stream:
        reader = DigestReader(stream)
        summary = summarize(reader, interval, DURATION,
                            expected_commit=peer.source_commit, expected_digest=peer.digest)
        digest = reader.hexdigest()
    validate_session(summary, elapsed, exit_code)
    checks = coverage_checks(summary, elapsed, exit_code, interval)
    complete = all(checks.values())
    report = {
        "schema": 1, "scope": "verified_local_observation_not_production_acceptance",
        "source_commit": peer.source_commit, "binary_sha256": peer.digest,
        "samples_sha256": digest, "collector_exit": exit_code,
        "collection_elapsed_s": elapsed,
        "coverage_checks": checks, "coverage_complete": complete,
        "offline_authenticity_verified": False, "summary": summary,
    }
    # Publish a report only after the raw evidence is synced and parsed.
    # An interrupted/invalid session retains samples but has no final report.
    publish_report(directory, report)
    return 0 if complete else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--output", type=Path, help="new directory, never overwritten")
    mode.add_argument("--preflight", action="store_true",
                      help="check up to two verified reads 10 s apart; no bundle or acceptance")
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--interval-seconds", type=int, default=60)
    parser.add_argument("--peer-pid", type=int, required=True)
    parser.add_argument("--peer-metadata", type=Path, required=True)
    parser.add_argument("--peer-public-key", required=True, help="independently trusted Ed25519 public key")
    parser.add_argument("--peer-asset", choices=("apollo-office-linux-x64", "apollo-office-linux-arm64"),
                        required=True)
    parser.add_argument("--peer-version", required=True)
    parser.add_argument("--peer-source-commit", required=True)
    args = parser.parse_args()
    if sys.platform != "linux" or not 1 <= args.port <= 65535 or not valid_collection_window(DURATION, args.interval_seconds):
        parser.error("Linux, port 1..65535 and interval 10..3600 required")
    if args.output is not None and os.path.lexists(args.output):
        parser.error("output already exists")
    try:
        peer = resolve_peer(args.peer_pid, args.peer_metadata, args.peer_public_key,
                            args.peer_asset, args.peer_version, args.peer_source_commit)
    except (OSError, ValueError, subprocess.SubprocessError, RecursionError):
        parser.error("signed peer reference unavailable")
    try:
        token = read_token()
    except ValueError as error:
        parser.error(str(error))
    try:
        if args.preflight:
            report = preflight(args.port, token, args.interval_seconds, peer)
            print(json.dumps(report, allow_nan=False))
            return 0 if report["ready"] else 1
        return run(args.output, args.port, token, args.interval_seconds, peer)
    except KeyboardInterrupt:
        print("collection interrupted; no completed report", file=sys.stderr)
        return 130
    except (OSError, ValueError, RecursionError):
        print("preflight failed; no readiness claim" if args.preflight else
              "collection or evidence validation failed; inspect private output", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
