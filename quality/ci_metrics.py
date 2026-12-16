"""Summarize explicit GitHub CI first attempts without pooling unlike workloads."""
import argparse
from collections import Counter, defaultdict
from datetime import datetime
import json
from pathlib import Path
import re
from statistics import median
import subprocess

MATRIX = {"test (ubuntu-latest)", "test (windows-latest)"}
PERF = "P4 release A/B acceptance (isolated network)"
PARALLEL = "Process acceptance (seven isolated Linux suites)"
SERIAL = (
    "Watcher process restart acceptance (isolated network)",
    "Watcher inbox restart acceptance (isolated network)",
    "Vet approval process acceptance (isolated network)",
    "Steward process restart acceptance (isolated network)",
    "Steward final merge acceptance (isolated network)",
    "Scheduler cancellation restart acceptance (isolated network)",
    "Provider failover process acceptance (isolated network)",
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def instant(value):
    require(isinstance(value, str) and value.endswith("Z"), "expected UTC timestamp")
    return datetime.fromisoformat(value[:-1] + "+00:00")


def duration(row):
    elapsed = (instant(row["completed_at"]) - instant(row["started_at"])).total_seconds()
    require(elapsed >= 0, "negative duration")
    return elapsed


def inspect_run(record):
    run, payload = record["run"], record["jobs"]
    rid, sha, event = run["id"], run["head_sha"], run["event"]
    require(type(rid) is int and rid > 0 and isinstance(sha, str)
            and re.fullmatch(r"[0-9a-f]{40}", sha), "invalid run identity")
    require(type(run["run_attempt"]) is int and run["run_attempt"] == 1 and run["path"] == ".github/workflows/ci.yml"
            and event in {"push", "pull_request"}, "not an Apollo CI first attempt")
    rows = payload["jobs"]
    require(isinstance(rows, list) and payload["total_count"] == len(rows) <= 2,
            "incomplete or unexpected matrix inventory")
    jobs = {}
    for job in rows:
        name = job["name"]
        require(name in MATRIX and name not in jobs, "unexpected or duplicate job")
        require(job["run_id"] == rid and job["run_attempt"] == 1 and job["head_sha"] == sha,
                "job identity differs from run attempt")
        jobs[name] = job
    result = {"id": rid, "sha": sha, "event": event, "outcome": "pending"}
    require(run["status"] in {"queued", "in_progress", "completed", "requested", "waiting", "pending"},
            "unknown run status")
    if run["status"] != "completed":
        return result
    outcome = run["conclusion"]
    require(isinstance(outcome, str) and outcome, "completed run has no conclusion")
    result["outcome"] = outcome
    if outcome != "success":
        return result
    require(set(jobs) == MATRIX and all(j["status"] == "completed" and j["conclusion"] == "success"
                                        for j in jobs.values()), "successful run lacks two successful jobs")
    linux = jobs["test (ubuntu-latest)"]
    steps = {}
    for step in linux["steps"]:
        name = step["name"]
        require(name not in steps, "duplicate Linux step name")
        steps[name] = step
    require(PERF in steps and steps[PERF]["conclusion"] in {"success", "skipped"},
            "unknown optional benchmark coverage")
    if PARALLEL in steps:
        require(not any(name in steps for name in SERIAL), "mixed process gate layout")
        process = (PARALLEL,)
        layout = "parallel"
    else:
        process = SERIAL
        layout = "serial"
    require(all(name in steps and steps[name]["status"] == "completed"
                and steps[name]["conclusion"] == "success" for name in process),
            "missing or unsuccessful process acceptance")
    result.update(layout=layout, perf=steps[PERF]["conclusion"] == "success",
                  ubuntu_seconds=duration(linux), windows_seconds=duration(jobs["test (windows-latest)"]),
                  process_seconds=sum(duration(steps[name]) for name in process))
    return result


def summarize(records):
    require(0 < len(records) <= 200, "select 1 to 200 explicit CI runs")
    runs = [inspect_run(record) for record in records]
    require(len({r["id"] for r in runs}) == len(runs), "duplicate run IDs")
    outcomes = defaultdict(Counter)
    groups = defaultdict(list)
    for run in runs:
        outcomes[run["event"]][run["outcome"]] += 1
        if run["outcome"] == "success":
            groups[(run["event"], run["layout"], run["perf"])].append(run)
    rates = {}
    for event, counts in sorted(outcomes.items()):
        denominator = sum(n for k, n in counts.items() if k not in {"pending", "cancelled"})
        rates[event] = {"outcomes": dict(counts), "completed_not_cancelled": denominator,
                        "success_fraction": counts["success"] / denominator if denominator else None}
    return {"scope": "selected first attempts; not repository-wide; cancellations separate; job wall time excludes queue; PR SHA is source identity, not merge checkout; groups do not control runner or toolchain differences",
            "first_attempts": rates,
            "successful_groups": [
                {"event": event, "process_layout": layout, "optional_benchmark": perf,
                 "count": len(rows), "run_ids": [r["id"] for r in rows],
                 **{key: median(r[key] for r in rows) for key in
                    ("ubuntu_seconds", "windows_seconds", "process_seconds")}}
                for (event, layout, perf), rows in sorted(groups.items())],
            "runs": runs}


def collect(repo, ids):
    require(re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo), "invalid repository")
    require(0 < len(ids) <= 200 and len(set(ids)) == len(ids) and all(i > 0 for i in ids),
            "invalid run selection")
    def fetch(path):
        # Read only; never print gh stderr, which can contain account context.
        result = subprocess.run(["gh", "api", "--hostname", "github.com", path], capture_output=True, check=False, timeout=30)
        require(result.returncode == 0, "GitHub CI evidence request failed")
        require(len(result.stdout) <= 4 * 1024 * 1024, "CI evidence exceeds size limit")
        return json.loads(result.stdout)
    records = []
    for rid in ids:
        path = f"repos/{repo}/actions/runs/{rid}/attempts/1"
        run = fetch(path)
        require(run["id"] == rid and run["repository"]["full_name"].lower() == repo.lower(),
                "response does not identify requested run and repository")
        records.append({"run": run, "jobs": fetch(path + "/jobs?per_page=100")})
    return records


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--input", type=Path, help="JSON array of run/jobs evidence records")
    source.add_argument("--repo", help="read-only GitHub owner/repository via gh")
    parser.add_argument("--run", type=int, action="append", default=[])
    args = parser.parse_args()
    try:
        if args.input:
            require(not args.run, "--run requires --repo")
            with args.input.open("rb") as stream:
                raw = stream.read(64 * 1024 * 1024 + 1)
            require(len(raw) <= 64 * 1024 * 1024, "input too large")
            records = json.loads(raw)
        else:
            records = collect(args.repo, args.run)
        print(json.dumps(summarize(records), indent=2, allow_nan=False))
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        parser.exit(1, f"CI evidence rejected: {type(error).__name__}\n")


if __name__ == "__main__":
    main()
