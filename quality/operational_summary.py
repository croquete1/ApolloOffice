"""Summarize sanitized operational samples offline; never infer continuous uptime."""
import argparse
import json
import math
import re
import sys

from operational_counters import comparable_delta
from operational_json import loads
from operational_freshness import SourceClock
from operational_peer_evidence import PeerEvidence
from operational_pagination import PaginationObservations
from operational_sample import (
    BLOCKS, GH_COUNTERS, ROLES, gh_observation, queue_counts, valid_collection_window, version,
)

STATUSES = ("ok", "unavailable", "http_error", "response_too_large", "authentication_lost")
MAX_LINE = 64 * 1024
MAX_ROWS = 9000  # 24 h at the sampler's minimum 10 s interval, plus endpoints.


def number(value):
    return type(value) in (int, float) and 0 <= value <= 1e15


def count(value):
    return type(value) is int and value >= 0


def host_observations(value):
    """Reject contradictory host counts and ratios; preserve known inventory."""
    if not isinstance(value, dict):
        return {}
    fresh = value.get("fresh")
    if not count(fresh):
        return {}
    result = {"fresh": fresh}
    for key, ratio, maximum in (
            ("cpu_samples", "cpu_load_ratio_max", 1e9),
            ("memory_samples", "memory_free_ratio_min", 1)):
        samples, measured = value.get(key), value.get(ratio)
        if not count(samples) or samples > fresh:
            continue
        if samples == 0 and measured is None:
            result[key] = 0
        elif samples > 0 and number(measured) and measured <= maximum:
            result[key] = samples
            result[ratio] = measured
    return result


class ObservedRange:
    """Keep only the range and count of already validated observations."""

    __slots__ = ("samples", "minimum", "maximum")

    def __init__(self):
        self.samples = 0
        self.minimum = self.maximum = None

    def observe(self, value):
        # Like min/max over the old lists, retain the first equal value.
        if self.samples == 0:
            self.minimum = self.maximum = value
        elif value < self.minimum:
            self.minimum = value
        elif value > self.maximum:
            self.maximum = value
        self.samples += 1

    def report(self):
        return {"samples": self.samples, "min": self.minimum, "max": self.maximum}

    def report_max(self):
        return {"samples": self.samples, "max": self.maximum}


def summarize(stream, interval, duration, *, expected_commit=None, expected_digest=None,
              observe_timing=None):
    if not valid_collection_window(duration, interval):
        raise ValueError("invalid observation settings")
    counts = dict.fromkeys(STATUSES, 0)
    source_clock = SourceClock(interval)
    peer_evidence = PeerEvidence(expected_commit, expected_digest)
    pagination = PaginationObservations()
    role_idle = dict.fromkeys(ROLES, 0)
    role_known = dict.fromkeys(ROLES, 0)
    hold_known = dict.fromkeys(ROLES, 0)
    unheld_idle = dict.fromkeys(ROLES, 0)
    versions = {}
    gh_previous = None
    gh_samples = gh_intervals = gh_discontinuities = 0
    gh_delta = dict.fromkeys(GH_COUNTERS, 0)
    age_known, oldest_age = ObservedRange(), ObservedRange()
    latencies = []
    waiting, eligible = ObservedRange(), ObservedRange()
    pre_request_latencies, exchange_latencies = [], []
    block_values = {key: ObservedRange() for key in BLOCKS}
    delivery_values = {key: ObservedRange() for key in ("published_fixes", "open_fixes", "merged_fixes")}
    hosts = {key: ObservedRange() for key in ("fresh", "cpu_load_ratio_max", "memory_free_ratio_min",
                                 "cpu_samples", "memory_samples")}
    done_rolling = ObservedRange()
    first = previous = None
    max_gap = gaps = known_eligibility = 0
    rows = 0
    session_id = None
    session_bound = None
    sequenced = None
    terminal = False
    last_completed = None
    first_ok = last_ok = None
    successful_gaps = 0
    largest_success_gap = None
    generations = set()
    generation_changes = 0
    last_generation = None
    while True:
        line = stream.readline(MAX_LINE + 1)
        if not line:
            break
        rows += 1
        if len(line) > MAX_LINE or rows > MAX_ROWS:
            raise ValueError("observation limit exceeded")
        item = loads(line)
        if not isinstance(item, dict):
            raise ValueError("invalid observation")
        identity_fields = ("session_id", "requested_duration_s", "requested_interval_s")
        bound = any(key in item for key in identity_fields)
        if session_bound is not None and bound != session_bound:
            raise ValueError("mixed observation formats")
        session_bound = bound
        if bound:
            identity = item.get("session_id")
            if (not isinstance(identity, str) or not re.fullmatch(r"[0-9a-f]{32}", identity)
                    or type(item.get("requested_duration_s")) is not int
                    or type(item.get("requested_interval_s")) is not int
                    or item["requested_duration_s"] != duration
                    or item["requested_interval_s"] != interval
                    or (session_id is not None and identity != session_id)):
                raise ValueError("inconsistent observation session")
            session_id = identity
        elapsed, status = item.get("elapsed_s"), item.get("status")
        if not number(elapsed) or not isinstance(status, str) or status not in counts:
            raise ValueError("invalid observation envelope")
        if terminal or counts["authentication_lost"] or (previous is not None and elapsed <= previous):
            raise ValueError("observations must form one ordered session")
        sequence_fields = ("sample_index", "terminal", "completed_elapsed_s")
        current_sequenced = any(key in item for key in sequence_fields)
        if sequenced is not None and current_sequenced != sequenced:
            raise ValueError("mixed observation sequence formats")
        sequenced = current_sequenced
        if sequenced:
            index = item.get("sample_index")
            completed = item.get("completed_elapsed_s")
            final = item.get("terminal")
            if (not bound or type(index) is not int or index != rows - 1
                    or type(final) is not bool or not number(completed)
                    or completed < elapsed
                    or (last_completed is not None and elapsed < last_completed)
                    or (status == "authentication_lost" and not final)
                    or (final and status != "authentication_lost" and completed < duration)
                    or (not final and completed > duration)):
                raise ValueError("invalid observation sequence")
            last_completed = completed
            terminal = final
        if first is None:
            first = elapsed
        if previous is not None:
            gap = elapsed - previous
            max_gap = max(max_gap, gap)
            gaps += gap > 2 * interval
        previous = elapsed
        counts[status] += 1
        if observe_timing is not None:
            observe_timing(item.get("observed_epoch_ms"), item.get("completed_elapsed_s"))
        source_clock.observe(item)
        peer_evidence.observe(item, sequenced)
        if status != "ok":
            gh_previous = None
            pagination.observe(None, None)
            continue
        # Successful observations are distinct from the cadence of attempts.
        # Legacy streams retain their start-based timing, not completion proof.
        ok_at = last_completed if sequenced else elapsed
        if first_ok is None:
            first_ok = ok_at
        if last_ok is not None:
            success_gap = ok_at - last_ok
            largest_success_gap = max(largest_success_gap or 0, success_gap)
            successful_gaps += success_gap > 2 * interval
        last_ok = ok_at
        latency = item.get("request_ms")
        # A sequenced collector measures the request inside the outer
        # observation window. Both endpoints are rounded to milliseconds;
        # allow 1 ms combined endpoint rounding plus request rounding.
        # Legacy streams lack completion timestamps, so preserve their
        # descriptive latency semantics without claiming window validation.
        if (number(latency) and
                (not sequenced or latency <= (last_completed - elapsed) * 1000 + 1.002)):
            latencies.append(latency)
            pre_request, exchange = item.get("pre_request_ms"), item.get("http_exchange_ms")
            # Both components belong to the same observation. Allow only the
            # rounding tolerance of the three millisecond measurements.
            if (number(pre_request) and number(exchange)
                    and pre_request + exchange <= latency + 0.002):
                pre_request_latencies.append(pre_request)
                exchange_latencies.append(exchange)
        queue = item.get("waiting")
        ready, unassigned, blocked = queue_counts(
            item.get("eligible_observed"), item.get("unassigned_observed"), item.get("blocked"))
        if count(queue):
            waiting.observe(queue)
        if count(ready):
            eligible.observe(ready)
        for observed, targets in ((blocked, block_values), (item.get("delivery"), delivery_values)):
            if not isinstance(observed, dict):
                continue
            for key, values in targets.items():
                value = observed.get(key)
                if count(value):
                    values.observe(value)
        for key, value in host_observations(item.get("host_telemetry")).items():
            hosts[key].observe(value)
        done = item.get("done_rolling_24h")
        if count(done):
            done_rolling.observe(done)
        gh = gh_observation(item.get("gh_cli"))
        pagination.observe(item.get("gh_pagination"), gh)
        if gh is not None:
            generation = gh["generation"]
            generations.add(generation)
            if last_generation is not None and last_generation != generation:
                generation_changes += 1
            last_generation = generation
            gh_samples += 1
            if gh_previous is not None:
                delta = comparable_delta(gh_previous, gh, GH_COUNTERS)
                if delta is not None:
                    gh_intervals += 1
                    for key in GH_COUNTERS:
                        gh_delta[key] += delta[key]
                else:
                    gh_discontinuities += 1
        gh_previous = gh
        observed_version = version(item.get("daemon_version"))
        if observed_version is not None:
            versions[observed_version] = versions.get(observed_version, 0) + 1
        age_count, age_max = item.get("job_age_known"), item.get("oldest_unassigned_job_age_ms")
        if count(age_count) and count(unassigned) and age_count <= unassigned:
            if age_count == 0 and age_max is None:
                age_known.observe(0)
            elif age_count > 0 and count(age_max):
                age_known.observe(age_count)
                oldest_age.observe(age_max)
        roles = item.get("roles")
        holds = item.get("role_hold")
        if count(ready) and type(item.get("paused")) is bool and isinstance(roles, dict):
            known_eligibility += 1
            for role in ROLES:
                state = roles.get(role)
                if state in ("idle", "sleep", "work"):
                    role_known[role] += 1
                    if ready > 0 and not item["paused"] and state in ("idle", "sleep"):
                        role_idle[role] += 1
                    held = holds.get(role) if isinstance(holds, dict) else None
                    if type(held) is bool:
                        hold_known[role] += 1
                        if not held and ready > 0 and not item["paused"] and state in ("idle", "sleep"):
                            unheld_idle[role] += 1
    def latency_summary(values):
        values.sort()
        def percentile(p):
            return values[math.ceil(p * len(values)) - 1] if values else None
        return {"samples": len(values), "p50": percentile(0.5), "p95": percentile(0.95)}
    return {
        "samples": rows, "statuses": counts,
        "successful_sample_fraction": counts["ok"] / rows if rows else None,
        "source_clock_observations": source_clock.report(counts["ok"]),
        "peer_evidence_observations": peer_evidence.report(),
        "gh_pagination_observations": pagination.report(counts["ok"]),
        "requested_duration_s": duration, "requested_interval_s": interval,
        "session_bound": session_bound is True,
        "sequence_bound": sequenced is True,
        "terminal_sample_observed": terminal if sequenced else None,
        "duration_reached": (terminal and last_completed >= duration
                             and not counts["authentication_lost"]) if sequenced else None,
        "last_completed_elapsed_s": last_completed,
        "completion_overshoot_s": max(0, last_completed - duration) if sequenced else None,
        "successful_observation_coverage": {
            "time_basis": "completion" if sequenced else "start",
            "first_elapsed_s": first_ok,
            "last_elapsed_s": last_ok,
            "span_s": last_ok - first_ok if first_ok is not None else None,
            "largest_gap_s": largest_success_gap,
            "gaps_over_twice_interval": successful_gaps,
            "start_gap_s": first_ok,
            "end_gap_s": max(0, duration - last_ok) if last_ok is not None else None,
        },
        "daemon_generation_observations": {
            "known_samples": gh_samples,
            "unknown_successful_samples": counts["ok"] - gh_samples,
            "distinct": len(generations) if gh_samples else None,
            "observed_changes": generation_changes if gh_samples else None,
        },
        "end_overshoot_s": max(0, previous - duration) if rows else None,
        "observed_span_s": previous - first if rows else None,
        "first_elapsed_s": first, "last_elapsed_s": previous,
        "largest_inter_sample_gap_s": max_gap if rows > 1 else None,
        "gaps_over_twice_interval": gaps,
        "request_latency_ms": latency_summary(latencies),
        "unknown_request_latency_samples": counts["ok"] - len(latencies),
        "pre_request_latency_ms": latency_summary(pre_request_latencies),
        "http_exchange_latency_ms": latency_summary(exchange_latencies),
        "unknown_split_latency_samples": counts["ok"] - len(exchange_latencies),
        "waiting": waiting.report_max(),
        "eligible_observed": eligible.report_max(),
        "eligibility_and_pause_samples": known_eligibility,
        "blocked_observations": {key: values.report() for key, values in block_values.items()},
        "delivery_observations": {key: values.report() for key, values in delivery_values.items()},
        "host_telemetry_observations": {key: values.report() for key, values in hosts.items()},
        "done_rolling_24h": done_rolling.report(),
        "gh_cli_observed_intervals": {
            "valid_samples": gh_samples,
            "comparable_intervals": gh_intervals,
            "discontinuities": gh_discontinuities,
            "observed_delta": gh_delta if gh_intervals else None,
        },
        "daemon_versions": versions,
        "daemon_version_unknown_samples": counts["ok"] - sum(versions.values()),
        "job_age_known": age_known.report(),
        "oldest_unassigned_job_age_ms": oldest_age.report(),
        "unheld_idle_or_sleep_with_observed_eligible_queue": {
            role: {"known_samples": hold_known[role], "matching_samples": unheld_idle[role]}
            for role in ROLES
        },
        "start_gap_s": first if rows else None,
        "end_gap_s": max(0, duration - previous) if rows else None,
        "idle_or_sleep_with_observed_eligible_queue": {
            role: {"known_samples": role_known[role], "matching_samples": role_idle[role]}
            for role in ROLES
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--interval-seconds", type=int, required=True)
    parser.add_argument("--duration-seconds", type=int, required=True)
    parser.add_argument("--expected-source-commit", help="independent expected Git SHA")
    parser.add_argument("--expected-binary-sha256", help="independent expected executable digest")
    args = parser.parse_args()
    try:
        result = summarize(sys.stdin.buffer, args.interval_seconds, args.duration_seconds,
                           expected_commit=args.expected_source_commit, expected_digest=args.expected_binary_sha256)
    except (ValueError, RecursionError, OSError):
        print("invalid or unreadable observation stream", file=sys.stderr)
        return 2
    print(json.dumps(result, allow_nan=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
