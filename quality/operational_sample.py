"""Read-only P4.3 observation of an explicitly selected local ApolloOffice.

No installation, credentials on disk, external requests or raw state logs.
Output is JSON Lines; a successful sample is not a production acceptance gate.
"""
import argparse
import getpass
import http.client
import json
import re
import subprocess
import sys
import time
import uuid
import warnings
from pathlib import Path

from operational_counters import GH_COUNTERS, coherent_counters
from operational_deadline import request_deadline
from operational_json import loads
from operational_pagination import project_pagination
from operational_peer_session import PeerReference, authorize, resolve_peer

MAX_BYTES = 8 * 1024 * 1024
REQUEST_TIMEOUT = 10
SESSION_TOKEN_PATTERN = re.compile(r"[A-Za-z0-9._~-]{1,512}")
MIN_DURATION_SECONDS = 10
MAX_DURATION_SECONDS = 86400
MIN_INTERVAL_SECONDS = 10
MAX_INTERVAL_SECONDS = 3600
ROLES = ("scout", "guard", "vet", "watcher", "hunter", "repro", "fixer", "ci", "reviewer", "submit")
BLOCKS = ("draining", "paused", "retry_cooldown", "dependencies_pending", "budget", "assigned",
          "hunter_paused", "hunt_blocked", "hunter_quota", "repository_disabled", "repository_without_ci",
          "repository_unknown", "repository_quota", "repository_quota_unavailable", "ci_or_host_capacity")


def obj(value):
    return value if isinstance(value, dict) else {}


def count(value):
    return value if type(value) is int and value >= 0 else None


def valid_collection_window(duration, interval):
    return (
        type(duration) is int
        and MIN_DURATION_SECONDS <= duration <= MAX_DURATION_SECONDS
        and type(interval) is int
        and MIN_INTERVAL_SECONDS <= interval <= MAX_INTERVAL_SECONDS
    )


def valid_session_token(value):
    return isinstance(value, str) and SESSION_TOKEN_PATTERN.fullmatch(value) is not None


def queue_counts(eligible, unassigned, blocked):
    """Preserve partial observations, but reject contradictory queue evidence.

    Every eligible job is unassigned. A blocked job can have several reasons,
    so individual reasons, not their sum, are bounded by the ineligible count.
    The separately sampled waiting count is not an authority for these totals.
    """
    eligible, unassigned = count(eligible), count(unassigned)
    if eligible is not None and unassigned is not None and eligible > unassigned:
        return None, None, {}
    limit = (unassigned - eligible if unassigned is not None and eligible is not None
             else unassigned)
    reasons = {k: count(v) for k, v in obj(blocked).items() if k in BLOCKS}
    return eligible, unassigned, {
        k: v if v is not None and (limit is None or v <= limit) else None
        for k, v in reasons.items()
    }


def version(value):
    # The API exposes Cargo's version, not a commit or binary attestation.
    # Accept only bounded numeric release versions, never arbitrary strings.
    return value if isinstance(value, str) and re.fullmatch(r"[0-9]{1,6}\.[0-9]{1,6}\.[0-9]{1,6}", value) else None



def gh_observation(value):
    value = obj(value)
    generation = value.get("generation")
    if not isinstance(generation, str) or not re.fullmatch(r"[0-9a-f]{32}", generation):
        return None
    counters = {key: count(value.get(key)) for key in GH_COUNTERS}
    if any(v is None or v > 2**64 - 1 for v in counters.values()):
        return None
    if not coherent_counters(counters):
        return None
    return {"generation": generation, **counters}


def queue_age(queue, unassigned):
    """Treat the count and maximum as one observation, not independent evidence."""
    known = count(queue.get("job_age_known"))
    raw_oldest = queue.get("oldest_unassigned_job_age_ms")
    oldest = count(raw_oldest)
    if known is not None and unassigned is not None and known <= unassigned:
        if known == 0 and raw_oldest is None:
            return 0, None
        if known > 0 and oldest is not None:
            return known, oldest
    return None, None


def project_roles(workers):
    roles, holds = {}, {}
    for role in ROLES:
        worker = obj(workers.get(role))
        status, hold = worker.get("st"), worker.get("hold")
        roles[role] = status if status in ("idle", "sleep", "work") else None
        holds[role] = hold if type(hold) is bool else None
    return roles, holds


def project(state):
    if not isinstance(state, dict) or not isinstance(state.get("ops"), dict) or count(state.get("t")) is None:
        raise ValueError("invalid state envelope")
    ops = state["ops"]
    gh_raw = obj(ops.get("gh_cli"))
    gh = gh_observation(gh_raw)
    queue = obj(ops.get("queue_diagnostics"))
    eligible, unassigned, blocked = queue_counts(
        queue.get("eligible_total"), queue.get("unassigned_total"), queue.get("blocked_counts"))
    age_known, oldest_age = queue_age(queue, unassigned)
    roles, holds = project_roles(obj(state.get("w")))
    delivery = obj(state.get("delivery"))
    hosts = obj(state.get("hst"))
    max_load = min_memory = None
    fresh = cpu_samples = memory_samples = 0
    for host in hosts.values():
        host = obj(host)
        at = count(host.get("t"))
        if at is None or at == 0 or not 0 <= state["t"] - at <= 180_000:
            continue
        fresh += 1
        cpu, load, mem = host.get("cpu"), host.get("load"), host.get("mem")
        if type(cpu) in (int, float) and type(load) in (int, float) and 1 <= cpu <= 1e9 and 0 <= load <= 1e9:
            ratio = load / cpu
            cpu_samples += 1
            if max_load is None or ratio > max_load:
                max_load = ratio
        if isinstance(mem, list) and len(mem) == 2 and all(type(v) in (int, float) and 0 <= v <= 1e15 for v in mem) and 0 < mem[0] and mem[1] <= mem[0]:
            ratio = mem[1] / mem[0]
            memory_samples += 1
            if min_memory is None or ratio < min_memory:
                min_memory = ratio
    # Only emit fixed metric names, never job/repository/host names, messages,
    # URLs, provider account data, raw payloads or session credentials.
    return {
        "source_time_ms": state["t"],
        "daemon_version": version(state.get("v")),
        "gh_cli": gh,
        "gh_pagination": project_pagination(gh_raw.get("pagination"), gh),
        "job_age_known": age_known,
        "oldest_unassigned_job_age_ms": oldest_age,
        "waiting": count(ops.get("waiting")),
        "eligible_observed": eligible,
        "unassigned_observed": unassigned,
        "paused": ops.get("paused") if type(ops.get("paused")) is bool else None,
        "blocked": blocked,
        "roles": roles,
        "role_hold": holds,
        "delivery": {k: count(delivery.get(k)) for k in ("published_fixes", "open_fixes", "merged_fixes")},
        "done_rolling_24h": count(state.get("done24")),
        "host_telemetry": {"fresh": fresh if isinstance(state.get("hst"), dict) else None,
            "cpu_load_ratio_max": max_load, "memory_free_ratio_min": min_memory,
            "cpu_samples": cpu_samples if isinstance(state.get("hst"), dict) else None,
            "memory_samples": memory_samples if isinstance(state.get("hst"), dict) else None},
    }


class AuthenticationLost(Exception):
    pass


def validate_response_framing(response):
    # HTTPConnection may silently accept conflicting or invalid framing.
    lengths = response.headers.get_all("Content-Length", [])
    transfers = response.headers.get_all("Transfer-Encoding", [])
    if len(lengths) > 1 or len(transfers) > 1 or (lengths and transfers):
        raise ValueError("ambiguous HTTP response framing")
    if lengths and not re.fullmatch(r"[0-9]{1,20}", lengths[0].strip(" \t")):
        raise ValueError("invalid Content-Length")
    if transfers and (transfers[0].strip(" \t").lower() != "chunked"
                      or not response.chunked):
        raise ValueError("unsupported Transfer-Encoding")


def validate_sample_target(port, token, *, peer, allow_unverified=False):
    if (type(allow_unverified) is not bool or (peer is None) != allow_unverified
            or (peer is not None and not isinstance(peer, PeerReference))):
        raise ValueError("verified peer or explicit unverified mode required")
    if (type(port) is not int or not 1 <= port <= 65535
            or not valid_session_token(token)):
        raise ValueError("invalid port or session token")


def sample(port, token, *, peer=None, allow_unverified=False):
    validate_sample_target(port, token, peer=peer, allow_unverified=allow_unverified)
    started = time.monotonic()
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=REQUEST_TIMEOUT)
    try:
        with request_deadline(conn, REQUEST_TIMEOUT) as check:
            evidence = authorize(conn, peer, started + REQUEST_TIMEOUT, check)
            http_started = time.monotonic()
            conn.request("GET", "/api/state", headers={"Cookie": "ao=" + token, "Accept": "application/json"})
            with conn.getresponse() as response:
                check()
                if response.status in (401, 403) or 300 <= response.status < 400:
                    raise AuthenticationLost()
                if response.status != 200:
                    return {"status": "http_error", "http_status": response.status}
                validate_response_framing(response)
                if response.length is not None and response.length > MAX_BYTES:
                    return {"status": "response_too_large"}
                raw = response.read(MAX_BYTES + 1)
                check()
                http_completed = time.monotonic()
                if len(raw) > MAX_BYTES:
                    return {"status": "response_too_large"}
                # Bounded HTTPResponse.read can return early EOF without raising.
                if response.length not in (None, 0):
                    return {"status": "unavailable"}
                metrics = project(loads(raw))
                if peer is not None and metrics["daemon_version"] != peer.version:
                    return {"status": "unavailable"}
                return {"status": "ok", "peer_evidence": evidence,
                        # Keep the legacy total; isolate transport/peer setup and
                        # HTTP exchange from JSON projection and each other.
                        "request_ms": round((time.monotonic() - started) * 1000, 3),
                        "pre_request_ms": round((http_started - started) * 1000, 3),
                        "http_exchange_ms": round((http_completed - http_started) * 1000, 3),
                        **metrics}
    except (OSError, http.client.HTTPException, ValueError, RecursionError):
        return {"status": "unavailable"}
    finally:
        conn.close()


def read_token():
    if not sys.stdin.isatty():
        raise ValueError("interactive terminal required for session token")
    try:
        with warnings.catch_warnings():
            warnings.simplefilter("error", getpass.GetPassWarning)
            token = getpass.getpass("Existing local session token (ao): ")
    except (getpass.GetPassWarning, EOFError, OSError):
        raise ValueError("secure terminal input unavailable")
    if not valid_session_token(token):
        raise ValueError("invalid session token")
    return token


def collect(port, token, duration, interval, *, peer, allow_unverified=False, output=None):
    """Use the same bounded sampler for stdout or a private evidence bundle."""
    if not valid_collection_window(duration, interval):
        raise ValueError("duration 10..86400 and interval 10..3600 required")
    validate_sample_target(port, token, peer=peer, allow_unverified=allow_unverified)
    configured = ({"configured_source_commit": peer.source_commit,
                   "configured_binary_sha256": peer.digest} if peer is not None else {})
    session_id = uuid.uuid4().hex
    start = time.monotonic()
    cadence_start = start
    next_sample = None
    sequence = 0
    while True:
        observed = time.monotonic()
        if next_sample is None:
            # Anchor the interval to the first sample, not collector setup.
            next_sample = observed
            cadence_start = observed
        try:
            result = sample(port, token, peer=peer, allow_unverified=allow_unverified)
        except AuthenticationLost:
            result = {"status": "authentication_lost"}
        completed = time.monotonic() - start
        terminal = result["status"] == "authentication_lost" or completed >= duration
        print(json.dumps({"session_id": session_id, "requested_duration_s": duration,
                          "requested_interval_s": interval,
                          "sample_index": sequence, "terminal": terminal,
                          "elapsed_s": round(observed - start, 3),
                          "completed_elapsed_s": round(completed, 3),
                          "observed_epoch_ms": time.time_ns() // 1_000_000, **configured, **result},
                         allow_nan=False), file=output, flush=True)
        if result["status"] == "authentication_lost":
            return 2
        if terminal:
            return 0
        sequence += 1
        next_sample += interval
        now = time.monotonic()
        # Keep a start-to-start cadence without accumulating request and output
        # time. If an observation overruns its slot, resume immediately and
        # anchor the next slot to that start instead of issuing catch-up bursts.
        if next_sample <= now:
            next_sample = now
        delay = next_sample - now
        remaining = max(0, duration - (now - cadence_start))
        time.sleep(min(delay, remaining))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--duration-seconds", type=int, required=True)
    parser.add_argument("--interval-seconds", type=int, default=60)
    parser.add_argument("--peer-pid", type=int)
    parser.add_argument("--peer-metadata", type=Path)
    parser.add_argument("--peer-public-key", help="independently trusted Ed25519 public key (hex)")
    parser.add_argument("--peer-asset", choices=("apollo-office-linux-x64", "apollo-office-linux-arm64"))
    parser.add_argument("--peer-version")
    parser.add_argument("--peer-source-commit", help="independently selected Git SHA")
    parser.add_argument("--allow-unverified-peer", action="store_true",
                        help="explicit legacy mode without process identity proof")
    args = parser.parse_args()
    if (not 1 <= args.port <= 65535
            or not valid_collection_window(args.duration_seconds, args.interval_seconds)):
        parser.error("port 1..65535, duration 10..86400, interval 10..3600 required")
    selection = (args.peer_pid, args.peer_metadata, args.peer_public_key,
                 args.peer_asset, args.peer_version, args.peer_source_commit)
    peer = None
    if args.allow_unverified_peer:
        if any(value is not None for value in selection):
            parser.error("unverified mode cannot be combined with peer identity")
    else:
        if any(value is None for value in selection):
            parser.error("all six peer identity options required, or explicit --allow-unverified-peer")
        try:
            peer = resolve_peer(*selection)
        except (OSError, ValueError, subprocess.SubprocessError, RecursionError):
            parser.error("signed peer reference unavailable")
    try:
        token = read_token()
    except ValueError as error:
        parser.error(str(error))
    return collect(args.port, token, args.duration_seconds, args.interval_seconds,
                   peer=peer, allow_unverified=args.allow_unverified_peer)


if __name__ == "__main__":
    raise SystemExit(main())
