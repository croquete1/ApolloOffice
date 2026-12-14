"""Summarize sanitized operational samples offline; never infer continuous uptime."""
import argparse
import json
import math
import re
import sys

from operational_json import loads

STATUSES = ("ok", "unavailable", "http_error", "response_too_large", "authentication_lost")
ROLES = ("scout", "guard", "vet", "watcher", "hunter", "repro", "fixer", "ci", "reviewer", "submit")
MAX_LINE = 64 * 1024
MAX_ROWS = 9000  # 24 h at the sampler's minimum 10 s interval, plus endpoints.


def number(value):
    return type(value) in (int, float) and 0 <= value <= 1e15


def count(value):
    return type(value) is int and value >= 0


def summarize(stream, interval, duration):
    if not 10 <= interval <= 3600 or not 10 <= duration <= 86400:
        raise ValueError("invalid observation settings")
    counts = dict.fromkeys(STATUSES, 0)
    role_idle = dict.fromkeys(ROLES, 0)
    role_known = dict.fromkeys(ROLES, 0)
    latencies, waiting, eligible = [], [], []
    first = previous = None
    max_gap = gaps = known_eligibility = 0
    rows = 0
    session_id = None
    session_bound = None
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
        if counts["authentication_lost"] or (previous is not None and elapsed <= previous):
            raise ValueError("observations must form one ordered session")
        if first is None:
            first = elapsed
        if previous is not None:
            gap = elapsed - previous
            max_gap = max(max_gap, gap)
            gaps += gap > 2 * interval
        previous = elapsed
        counts[status] += 1
        if status != "ok":
            continue
        latency = item.get("request_ms")
        if number(latency):
            latencies.append(latency)
        queue, ready = item.get("waiting"), item.get("eligible_observed")
        if count(queue):
            waiting.append(queue)
        if count(ready):
            eligible.append(ready)
        roles = item.get("roles")
        if count(ready) and type(item.get("paused")) is bool and isinstance(roles, dict):
            known_eligibility += 1
            for role in ROLES:
                state = roles.get(role)
                if state in ("idle", "sleep", "work"):
                    role_known[role] += 1
                    if ready > 0 and not item["paused"] and state in ("idle", "sleep"):
                        role_idle[role] += 1
    latencies.sort()
    def percentile(p):
        return latencies[math.ceil(p * len(latencies)) - 1] if latencies else None
    return {
        "samples": rows, "statuses": counts,
        "successful_sample_fraction": counts["ok"] / rows if rows else None,
        "requested_duration_s": duration, "requested_interval_s": interval,
        "session_bound": session_bound is True,
        "end_overshoot_s": max(0, previous - duration) if rows else None,
        "observed_span_s": previous - first if rows else None,
        "first_elapsed_s": first, "last_elapsed_s": previous,
        "largest_inter_sample_gap_s": max_gap if rows > 1 else None,
        "gaps_over_twice_interval": gaps,
        "request_latency_ms": {"samples": len(latencies), "p50": percentile(0.5), "p95": percentile(0.95)},
        "waiting": {"samples": len(waiting), "max": max(waiting, default=None)},
        "eligible_observed": {"samples": len(eligible), "max": max(eligible, default=None)},
        "eligibility_and_pause_samples": known_eligibility,
        "idle_or_sleep_with_observed_eligible_queue": {
            role: {"known_samples": role_known[role], "matching_samples": role_idle[role]}
            for role in ROLES
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--interval-seconds", type=int, required=True)
    parser.add_argument("--duration-seconds", type=int, required=True)
    args = parser.parse_args()
    try:
        result = summarize(sys.stdin.buffer, args.interval_seconds, args.duration_seconds)
    except (ValueError, RecursionError, OSError):
        print("invalid or unreadable observation stream", file=sys.stderr)
        return 2
    print(json.dumps(result, allow_nan=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
