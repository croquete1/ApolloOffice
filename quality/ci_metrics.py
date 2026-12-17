"""Summarize explicit GitHub CI first attempts without pooling unlike workloads."""
import argparse
from collections import Counter, defaultdict
from datetime import datetime
import json
import math
from pathlib import Path
import re
import queue
from statistics import median
import subprocess
import threading
import time

MAX_RESPONSE_BYTES = 4 * 1024 * 1024
MAX_INPUT_BYTES = 64 * 1024 * 1024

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
COMMON = (
    "Control Room frontend tests (Node.js)",
    "Read pinned development toolchain",
    "Confirm development toolchain",
    "Rust tests (bounded execution)",
)
LINUX = (
    "Rustfmt", "Independent acceptance and optional adapter tests",
    "Dependency advisories (RustSec)", "Clippy", "Release build",
    "Control Room browser smoke test (Chromium)", "Upload Control Room visual reference",
    "Real Docker worker lifecycle (isolated hosted runner)",
    "Real SSH worker transport (isolated loopback)",
)
CHECKOUT = "Confirm exact CI checkout"
STATUSES = {"queued", "in_progress", "completed", "requested", "waiting", "pending"}
CONCLUSIONS = {"action_required", "cancelled", "failure", "neutral", "skipped",
               "stale", "startup_failure", "success", "timed_out"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def decode_json(raw):
    """Reject ambiguous objects and non-finite numeric input before inspection."""
    def unique_object(pairs):
        result = {}
        for key, value in pairs:
            require(key not in result, "duplicate CI JSON key")
            result[key] = value
        return result

    def finite_float(value):
        number = float(value)
        require(math.isfinite(number), "non-finite CI JSON number")
        return number

    def invalid_constant(value):
        raise ValueError("non-finite CI JSON constant: " + value)

    return json.loads(raw, object_pairs_hook=unique_object, parse_float=finite_float,
                      parse_constant=invalid_constant)


def repo_identity(value):
    require(isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", value)
            and all(part not in {".", ".."} for part in value.split("/")), "invalid repository")
    return value.lower()


def instant(value):
    require(isinstance(value, str) and re.fullmatch(
        r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,6})?Z", value),
        "expected UTC timestamp")
    return datetime.fromisoformat(value[:-1] + "+00:00")


def duration(row):
    elapsed = (instant(row["completed_at"]) - instant(row["started_at"])).total_seconds()
    require(elapsed >= 0, "negative duration")
    return elapsed


def creation_to_start(created, started, *, not_before=None):
    """Report observed creation-to-start time, not inferred runner queue time."""
    if created is None:
        return None
    created_at = instant(created)
    if not_before is not None:
        require(created_at >= instant(not_before), "job creation precedes run creation")
    elapsed = (instant(started) - created_at).total_seconds()
    require(elapsed >= 0, "start precedes creation")
    return elapsed


def delay_summary(values):
    observed = [value for value in values if value is not None]
    return {"observations": len(observed), "unavailable": len(values) - len(observed),
            "median_seconds": median(observed) if observed else None}


def outcome_of(row):
    status, conclusion = row["status"], row["conclusion"]
    require(isinstance(status, str) and status in STATUSES, "unknown status")
    if status == "completed":
        require(isinstance(conclusion, str) and conclusion in CONCLUSIONS, "unknown completed conclusion")
        return conclusion
    require(conclusion is None, "unfinished evidence has a conclusion")
    return "pending"


def step_inventory(job):
    steps = {}
    require(isinstance(job["steps"], list), "invalid step inventory")
    for step in job["steps"]:
        name = step["name"]
        require(isinstance(name, str) and name and name not in steps, "invalid or duplicate step name")
        steps[name] = step
    return steps


def numbered_steps(steps):
    """Validate numbering without requiring timestamps in partial exports."""
    numbered = [step for step in steps.values() if "number" in step]
    if not numbered:
        return ()
    require(len(numbered) == len(steps), "partial step numbering")
    numbers = [step["number"] for step in numbered]
    require(all(type(n) is int and n > 0 for n in numbers)
            and len(set(numbers)) == len(numbers), "invalid or duplicate step number")
    return sorted(numbered, key=lambda step: step["number"])


def numbered_step_order(steps):
    """Distinguish observed execution order from historical unnumbered exports."""
    ordered = numbered_steps(steps)
    intervals = [(instant(step["started_at"]), instant(step["completed_at"]))
                 for step in ordered if outcome_of(step) == "success"]
    require(all(left[1] <= right[0] for left, right in zip(intervals, intervals[1:])),
            "step timestamps contradict numbered order")
    return tuple(step["name"] for step in ordered)


def timing_breakdown(job, steps):
    """Account for successful recorded steps; residual is not necessarily idle."""
    recorded = {name: duration(step) for name, step in steps.items()
                if outcome_of(step) == "success"}
    residual = round(duration(job) - math.fsum(recorded.values()), 6)
    require(residual >= 0, "recorded step duration exceeds job duration")
    return {"recorded_step_seconds": recorded, "unattributed_seconds": residual}


def successful_steps(job, steps, required):
    begin, end = instant(job["started_at"]), instant(job["completed_at"])
    for name in required:
        require(name in steps and outcome_of(steps[name]) == "success", "missing or unsuccessful gate: " + name)
        step = steps[name]
        require(begin <= instant(step["started_at"]) <= instant(step["completed_at"]) <= end,
                "step outside job duration: " + name)


def validate_successful_job(job, steps):
    """All recorded steps must agree with the job result and serial timeline."""
    begin, end = instant(job["started_at"]), instant(job["completed_at"])
    require(begin <= end, "negative job duration")
    intervals = []
    for name, step in steps.items():
        outcome = outcome_of(step)
        require(outcome in {"success", "skipped"}, "contradictory step in successful job: " + name)
        if outcome == "skipped":
            # Historical API exports may omit timestamps for skipped steps.
            continue
        start, finish = instant(step["started_at"]), instant(step["completed_at"])
        require(begin <= start <= finish <= end, "step outside job duration: " + name)
        intervals.append((start, finish))
    intervals.sort()
    require(all(left[1] <= right[0] for left, right in zip(intervals, intervals[1:])),
            "overlapping steps in successful job")


def run_identity(run):
    """Validate the run envelope before requesting its job inventory."""
    rid, sha, event = run["id"], run["head_sha"], run["event"]
    repository = repo_identity(run["repository"]["full_name"])
    require(type(rid) is int and rid > 0 and isinstance(sha, str)
            and re.fullmatch(r"[0-9a-f]{40}", sha), "invalid run identity")
    require(type(run["run_attempt"]) is int and run["run_attempt"] == 1 and run["path"] == ".github/workflows/ci.yml"
            and event in {"push", "pull_request"}, "not an Apollo CI first attempt")
    return rid, sha, event, repository, outcome_of(run)


def observed_completed_duration(job, outcome):
    """Missing timestamps or unfinished jobs are not zero-duration observations."""
    start = instant(job["started_at"]) if job.get("started_at") is not None else None
    if outcome == "pending":
        return None
    finish = instant(job["completed_at"]) if job.get("completed_at") is not None else None
    if start is None or finish is None:
        return None
    elapsed = (finish - start).total_seconds()
    require(elapsed >= 0, "negative duration")
    return elapsed


def validate_observed_job_timeline(job, outcome, steps, observed):
    """Reject contradictory timestamps without inventing missing observations."""
    begin = instant(job["started_at"]) if job.get("started_at") is not None else None
    end = instant(job["completed_at"]) if outcome != "pending" and job.get("completed_at") is not None else None
    require(begin is None or end is None or begin <= end, "negative job duration")
    intervals = []
    observed_times = {}
    for name, step in steps.items():
        step_outcome = observed[name]
        require(outcome == "pending" or step_outcome != "pending",
                "completed job has unfinished step: " + name)
        if step_outcome in {"pending", "skipped"}:
            continue
        start = instant(step["started_at"]) if step.get("started_at") is not None else None
        finish = instant(step["completed_at"]) if step.get("completed_at") is not None else None
        require(start is None or finish is None or start <= finish,
                "negative step duration: " + name)
        for point in (start, finish):
            if point is not None:
                require((begin is None or begin <= point) and (end is None or point <= end),
                        "step outside job duration: " + name)
        observed_times[name] = (start, finish)
        if start is not None and finish is not None:
            intervals.append((start, finish))
    intervals.sort()
    require(all(left[1] <= right[0] for left, right in zip(intervals, intervals[1:])),
            "overlapping observed steps")
    # Every known bound constrains subsequent numbered steps, even when
    # a previous step has no completion timestamp. Missing values are not
    # invented and cannot erase a known chronological bound.
    last_bound = None
    for step in numbered_steps(steps):
        if step["name"] not in observed_times:
            continue
        for point in observed_times[step["name"]]:
            if point is None:
                continue
            require(last_bound is None or last_bound <= point,
                    "observed step timestamps contradict numbered order")
            last_bound = point


def observed_non_success_jobs(jobs):
    """Report observed blockers, not inferred root causes or missing gate passes."""
    diagnostics = {}
    for platform, name in (("ubuntu", "test (ubuntu-latest)"),
                           ("windows", "test (windows-latest)")):
        if name not in jobs:
            diagnostics[platform] = {"outcome": "not_recorded", "step_inventory": "not_recorded",
                                     "step_outcomes": {}, "non_success_steps": {},
                                     "observed_steps": {}, "completed_job_seconds": None}
            continue
        job = jobs[name]
        outcome = outcome_of(job)
        elapsed = observed_completed_duration(job, outcome)
        if "steps" not in job:
            diagnostics[platform] = {"outcome": outcome, "step_inventory": "not_recorded",
                                     "step_outcomes": {}, "non_success_steps": {},
                                     "observed_steps": {}, "completed_job_seconds": elapsed}
            continue
        steps = step_inventory(job)
        observed = {name: outcome_of(step) for name, step in steps.items()}
        validate_observed_job_timeline(job, outcome, steps, observed)
        if outcome == "success":
            require(all(value in {"success", "skipped"} for value in observed.values()),
                    "contradictory step in successful job")
        diagnostics[platform] = {
            "outcome": outcome, "step_inventory": "recorded",
            "step_outcomes": dict(Counter(observed.values())),
            "observed_steps": observed,
            "completed_job_seconds": elapsed,
            "non_success_steps": {name: value for name, value in observed.items()
                                  if value not in {"success", "skipped", "pending"}},
        }
    return diagnostics


def inspect_run(record):
    run, payload = record["run"], record["jobs"]
    rid, sha, event, repository, outcome = run_identity(run)
    rows = payload["jobs"]
    require(isinstance(rows, list) and type(payload["total_count"]) is int
            and payload["total_count"] == len(rows) <= 2, "incomplete or unexpected matrix inventory")
    jobs = {}
    for job in rows:
        name = job["name"]
        require(name in MATRIX and name not in jobs, "unexpected or duplicate job")
        require(type(job["run_id"]) is int and job["run_id"] == rid
                and type(job["run_attempt"]) is int and job["run_attempt"] == 1 and job["head_sha"] == sha,
                "job identity differs from run attempt")
        outcome_of(job)
        jobs[name] = job
    result = {"id": rid, "sha": sha, "event": event, "repository": repository, "outcome": outcome}
    if outcome != "pending":
        require(all(outcome_of(j) != "pending" for j in jobs.values()),
                "completed run has unfinished jobs")
    if outcome != "success":
        result["job_diagnostics"] = observed_non_success_jobs(jobs)
        return result
    require(set(jobs) == MATRIX and all(outcome_of(j) == "success" for j in jobs.values()),
            "successful run lacks two successful jobs")
    linux, windows = jobs["test (ubuntu-latest)"], jobs["test (windows-latest)"]
    steps, windows_steps = step_inventory(linux), step_inventory(windows)
    validate_successful_job(linux, steps)
    validate_successful_job(windows, windows_steps)
    require(PERF in steps and outcome_of(steps[PERF]) in {"success", "skipped"},
            "unknown optional benchmark coverage")
    perf = steps[PERF]["conclusion"] == "success"
    require(event == "pull_request" or not perf, "optional benchmark on unexpected event")
    if PARALLEL in steps:
        require(not any(name in steps for name in SERIAL), "mixed process gate layout")
        process = (PARALLEL,)
        layout = "parallel"
    else:
        process = SERIAL
        layout = "serial"
    checkout = (CHECKOUT,) if layout == "parallel" or CHECKOUT in steps or CHECKOUT in windows_steps else ()
    linux_required = COMMON + LINUX + process + checkout + ((PERF,) if perf else ())
    successful_steps(linux, steps, linux_required)
    # Historical CI recorded Windows Rustfmt as skipped (or not recorded).
    # Keep these samples separate from the new dual-platform gate and never
    # infer that a missing or skipped step has passed.
    windows_fmt = "not_recorded"
    if "Rustfmt" in windows_steps:
        windows_fmt = outcome_of(windows_steps["Rustfmt"])
        require(windows_fmt in {"success", "skipped"}, "contradictory Windows Rustfmt result")
    windows_required = COMMON + checkout + (("Rustfmt",) if windows_fmt == "success" else ())
    successful_steps(windows, windows_steps, windows_required)
    intervals = sorted((instant(steps[name]["started_at"]), instant(steps[name]["completed_at"])) for name in process)
    require(all(left[1] <= right[0] for left, right in zip(intervals, intervals[1:])),
            "overlapping serial process gates")
    # Separate all observed step inventories, not only the named gates:
    # checkout/cache/setup/action changes can materially change job duration.
    coverage = tuple(tuple(sorted((name, outcome_of(step)) for name, step in inventory.items()))
                     for inventory in (steps, windows_steps))
    order = tuple(numbered_step_order(inventory) for inventory in (steps, windows_steps))
    result.update(layout=layout, perf=perf, windows_rustfmt=windows_fmt, exact_checkout=bool(checkout),
                  step_coverage=coverage, step_order=order,
                  start_delay_seconds={
                      "run_to_first_job": creation_to_start(
                          run.get("created_at"),
                          min((j["started_at"] for j in jobs.values()), key=instant)),
                      "ubuntu_job": creation_to_start(
                          linux.get("created_at"), linux["started_at"],
                          not_before=run.get("created_at")),
                      "windows_job": creation_to_start(
                          windows.get("created_at"), windows["started_at"],
                          not_before=run.get("created_at")),
                  },
                  timing_breakdown={"ubuntu": timing_breakdown(linux, steps),
                                    "windows": timing_breakdown(windows, windows_steps)},
                  ubuntu_seconds=duration(linux), windows_seconds=duration(windows),
                  process_seconds=sum(duration(steps[name]) for name in process),
                  matrix_wall_seconds=(max(instant(j["completed_at"]) for j in jobs.values())
                                       - min(instant(j["started_at"]) for j in jobs.values())).total_seconds(),
                  gate_seconds={
                      "ubuntu": {name: duration(steps[name]) for name in linux_required},
                      "windows": {name: duration(windows_steps[name]) for name in windows_required},
                  })
    return result


def cohort_assignments(specs, run_ids):
    """Require a complete, disjoint, caller-labelled partition of selected runs."""
    if specs is None:
        return dict.fromkeys(run_ids, None)
    require(isinstance(specs, list) and 0 < len(specs) <= len(run_ids),
            "invalid cohort selection")
    assignments = {}
    labels = set()
    for spec in specs:
        require(isinstance(spec, str), "invalid cohort")
        label, separator, raw_ids = spec.partition("=")
        require(separator and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,47}", label)
                and label not in labels, "invalid or duplicate cohort label")
        labels.add(label)
        members = raw_ids.split(",")
        require(0 < len(members) <= len(run_ids), "invalid cohort size")
        for raw in members:
            require(re.fullmatch(r"[1-9][0-9]{0,19}", raw), "invalid cohort run ID")
            rid = int(raw)
            require(rid in run_ids and rid not in assignments,
                    "unknown or multiply assigned cohort run")
            assignments[rid] = label
    require(set(assignments) == run_ids, "cohorts must cover every selected run")
    return assignments


def summarize(records, *, cohorts=None):
    require(isinstance(records, list) and 0 < len(records) <= 200, "select 1 to 200 explicit CI runs")
    runs = [inspect_run(record) for record in records]
    require(len({r["id"] for r in runs}) == len(runs), "duplicate run IDs")
    require(len({r["repository"] for r in runs}) == 1, "mixed repositories")
    assignments = cohort_assignments(cohorts, {r["id"] for r in runs})
    outcomes = defaultdict(Counter)
    cohort_outcomes = defaultdict(Counter)
    groups = defaultdict(list)
    diagnostic_groups = defaultdict(lambda: {"runs": 0, "job_outcomes": Counter(),
                                             "step_inventories": Counter(), "steps": Counter(),
                                             "completed_job_seconds": []})
    gate_groups = defaultdict(lambda: {"runs": 0, "inventories": Counter(),
                                        "observations": defaultdict(Counter)})
    for run in runs:
        run["cohort"] = assignments[run["id"]]
        outcomes[run["event"]][run["outcome"]] += 1
        cohort_outcomes[(run["event"], run["cohort"])][run["outcome"]] += 1
        if run["outcome"] != "success":
            for platform, observed in run["job_diagnostics"].items():
                group = diagnostic_groups[(run["event"], run["cohort"], run["outcome"], platform)]
                group["runs"] += 1
                group["job_outcomes"][observed["outcome"]] += 1
                group["step_inventories"][observed["step_inventory"]] += 1
                if observed["completed_job_seconds"] is not None:
                    group["completed_job_seconds"].append(observed["completed_job_seconds"])
                for name, outcome in observed["non_success_steps"].items():
                    group["steps"][(name, outcome)] += 1
        for index, platform in enumerate(("ubuntu", "windows")):
            group = gate_groups[(run["event"], run["cohort"], platform)]
            group["runs"] += 1
            if run["outcome"] == "success":
                inventory = "recorded"
                observed_steps = dict(run["step_coverage"][index])
            else:
                job = run["job_diagnostics"][platform]
                inventory, observed_steps = job["step_inventory"], job["observed_steps"]
            group["inventories"][inventory] += 1
            for name, conclusion in observed_steps.items():
                group["observations"][name][conclusion] += 1
        if run["outcome"] == "success":
            # The API step name cannot prove which A/B scenario was selected.
            # Do not pool optional benchmarks without immutable scenario evidence.
            benchmark_id = run["id"] if run["perf"] else 0
            groups[(run["event"], run["layout"], run["perf"], run["windows_rustfmt"],
                    run["exact_checkout"], benchmark_id, run["cohort"], run["step_coverage"],
                    run["step_order"])].append(run)

    def rate(counts):
        denominator = sum(n for k, n in counts.items() if k not in {"pending", "cancelled"})
        return {"outcomes": dict(counts), "completed_not_cancelled": denominator,
                "success_fraction": counts["success"] / denominator if denominator else None}

    def gate_row(name, counts, group):
        observed = sum(counts.values())
        return {"name": name, "outcomes": dict(counts), "observed_runs": observed,
                "absent_from_recorded_inventory": group["inventories"]["recorded"] - observed,
                "inventory_not_recorded": group["inventories"]["not_recorded"]}

    rates = {event: rate(counts) for event, counts in sorted(outcomes.items())}
    return {"scope": "selected first attempts; not repository-wide; cancellations separate; job wall time excludes queue; successful runs separately report observed creation-to-start intervals when creation timestamps exist (not pure runner queue time); matrix wall spans first job start to last job end (including any stagger between starts); gate medians are not additive critical-path estimates; PR SHA is source identity, not merge checkout; coverage describes observed steps, not an authenticated workflow revision; optional benchmark runs are reported separately because the scenario is not proven; groups do not control runner or toolchain differences; caller-labelled cohorts are not authenticated configuration evidence; groups separate observed step names and outcomes on both platforms; identical inventories do not authenticate step implementation; without explicit cohorts, changes within the same process layout may be pooled; numbered step order is separated from unnumbered historical exports; recorded successful step times include infrastructure; unattributed job time is not necessarily idle; medians of components need not sum to job medians; non-success diagnostics describe observed job and step outcomes, not root causes; missing inventories are explicit; pending and cancelled runs are separated; gate observations count recorded outcomes across selected runs, not required coverage or inferred skips; completed job seconds of non-successful runs exclude missing or unfinished observations and are runner wall time, not billing or avoidable waste",
            "repository": runs[0]["repository"],
            "first_attempts": rates,
            "cohort_first_attempts": [
                {"event": event, "cohort": cohort, **rate(counts)}
                for (event, cohort), counts in sorted(cohort_outcomes.items())],
            "non_success_groups": [
                {"event": event, "cohort": cohort, "run_outcome": outcome, "platform": platform,
                 "run_count": group["runs"], "job_outcomes": dict(group["job_outcomes"]),
                 "step_inventories": dict(group["step_inventories"]),
                 "completed_job_timing": {
                     "observations": len(group["completed_job_seconds"]),
                     "unavailable": group["runs"] - len(group["completed_job_seconds"]),
                     "sum_seconds": math.fsum(group["completed_job_seconds"])
                                    if group["completed_job_seconds"] else None,
                 },
                 "observed_non_success_steps": [
                     {"name": name, "outcome": conclusion, "run_count": count}
                     for (name, conclusion), count in sorted(group["steps"].items())]}
                for (event, cohort, outcome, platform), group in sorted(diagnostic_groups.items())],
            "gate_observation_groups": [
                {"event": event, "cohort": cohort, "platform": platform,
                 "run_count": group["runs"], "step_inventories": dict(group["inventories"]),
                 "steps": [gate_row(name, counts, group)
                           for name, counts in sorted(group["observations"].items())]}
                for (event, cohort, platform), group in sorted(gate_groups.items())],
            "successful_groups": [
                {"event": event, "process_layout": layout, "optional_benchmark": perf,
                 "windows_rustfmt": windows_fmt, "exact_checkout": exact_checkout,
                 "benchmark_run_id": benchmark_id or None, "cohort": cohort,
                 "step_coverage": coverage, "step_order": order,
                 "count": len(rows), "run_ids": [r["id"] for r in rows],
                 **{key: median(r[key] for r in rows) for key in
                    ("ubuntu_seconds", "windows_seconds", "process_seconds", "matrix_wall_seconds")},
                 "start_delay_summary": {
                     key: delay_summary([r["start_delay_seconds"][key] for r in rows])
                     for key in ("run_to_first_job", "ubuntu_job", "windows_job")},
                 "gate_median_seconds": {
                     platform: {gate: median(r["gate_seconds"][platform][gate] for r in rows)
                                for gate in rows[0]["gate_seconds"][platform]}
                     for platform in ("ubuntu", "windows")},
                 "recorded_step_median_seconds": {
                     platform: {name: median(r["timing_breakdown"][platform]["recorded_step_seconds"][name]
                                             for r in rows)
                                for name in rows[0]["timing_breakdown"][platform]["recorded_step_seconds"]}
                     for platform in ("ubuntu", "windows")},
                 "unattributed_median_seconds": {
                     platform: median(r["timing_breakdown"][platform]["unattributed_seconds"] for r in rows)
                     for platform in ("ubuntu", "windows")},
                 "matrix_wall_range_seconds": {
                     "min": min(r["matrix_wall_seconds"] for r in rows),
                     "max": max(r["matrix_wall_seconds"] for r in rows)}}
                for (event, layout, perf, windows_fmt, exact_checkout, benchmark_id, cohort, coverage, order), rows in sorted(groups.items())],
            "runs": runs}


def capture_response(args, *, limit, timeout):
    """Bound retained stdout during reading; discard stderr without buffering."""
    deadline = time.monotonic() + timeout
    process = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    results = queue.Queue(maxsize=1)

    def read():
        try:
            with process.stdout as stream:
                raw = stream.read(limit + 1)
            results.put((raw, None))
        except OSError as error:
            results.put((None, error))

    # A reader thread allows the same deadline on Windows and POSIX pipes.
    reader = threading.Thread(target=read, daemon=True)
    try:
        try:
            reader.start()
        except RuntimeError:
            process.stdout.close()
            raise
        try:
            raw, error = results.get(timeout=max(0, deadline - time.monotonic()))
        except queue.Empty:
            raise subprocess.TimeoutExpired(args, timeout) from None
        if error is not None:
            raise error
        require(len(raw) <= limit, "CI evidence exceeds size limit")
        code = process.wait(timeout=max(0, deadline - time.monotonic()))
        require(code == 0, "GitHub CI evidence request failed")
        return raw
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)


def collect(repo, ids, *, cohorts=None):
    repository = repo_identity(repo)
    require(0 < len(ids) <= 200 and len(set(ids)) == len(ids)
            and all(type(i) is int and i > 0 for i in ids), "invalid run selection")
    # Invalid selections must not consume any API quota.
    cohort_assignments(cohorts, set(ids))
    remaining = MAX_INPUT_BYTES

    def fetch(path):
        nonlocal remaining
        require(remaining > 0, "CI evidence exceeds aggregate size limit")
        limit = min(MAX_RESPONSE_BYTES, remaining)
        raw = capture_response(["gh", "api", "--hostname", "github.com", path],
                               limit=limit, timeout=30)
        require(len(raw) <= limit, "CI evidence exceeds size limit")
        remaining -= len(raw)
        return decode_json(raw)
    records = []
    for rid in ids:
        path = f"repos/{repo}/actions/runs/{rid}/attempts/1"
        run = fetch(path)
        observed_id, _, _, observed_repo, _ = run_identity(run)
        require(observed_id == rid and observed_repo == repository,
                "response does not identify requested run and repository")
        record = {"run": run, "jobs": fetch(path + "/jobs?per_page=100")}
        # Stop on invalid evidence before contacting another run.
        inspect_run(record)
        records.append(record)
    return records


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--input", type=Path, help="JSON array of run/jobs evidence records")
    source.add_argument("--repo", help="read-only GitHub owner/repository via gh")
    parser.add_argument("--run", type=int, action="append", default=[])
    parser.add_argument("--cohort", action="append", default=None, metavar="LABEL=ID,ID",
                        help="explicit disjoint run groups; cover every selected run")
    args = parser.parse_args()
    try:
        if args.input:
            require(not args.run, "--run requires --repo")
            with args.input.open("rb") as stream:
                raw = stream.read(MAX_INPUT_BYTES + 1)
            require(len(raw) <= MAX_INPUT_BYTES, "input too large")
            records = decode_json(raw)
        else:
            records = collect(args.repo, args.run, cohorts=args.cohort)
        print(json.dumps(summarize(records, cohorts=args.cohort), indent=2, allow_nan=False))
    except (ValueError, KeyError, TypeError, OSError, RecursionError, subprocess.SubprocessError) as error:
        parser.exit(1, f"CI evidence rejected: {type(error).__name__}\n")


if __name__ == "__main__":
    main()
