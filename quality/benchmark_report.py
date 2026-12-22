"""Validate the report actually published by the release A/B wrapper."""
import re

MAX_BODY = 8 * 1024 * 1024
CLIENTS = (1, 10, 20)


def require(condition):
    if not condition:
        raise ValueError("incomplete or inconsistent benchmark report")


def same_fields(value, expected):
    return (isinstance(value, dict) and set(value) == set(expected)
            and all(type(value[k]) is type(v) and value[k] == v
                    for k, v in expected.items()))


def digest(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def number(value, lower=0, upper=1e15):
    return type(value) in (int, float) and lower <= value <= upper


def stats(value, count, *, positive=False, upper=1e15):
    require(isinstance(value, dict) and set(value) == {"samples", "p50", "p95"})
    require(type(value["samples"]) is int and value["samples"] == count)
    lo, hi = value["p50"], value["p95"]
    require(number(lo, 0, upper) and number(hi, 0, upper)
            and lo <= hi and (not positive or lo > 0))


def memory(values):
    require(isinstance(values, list) and len(values) == 2)
    for row in values:
        require(isinstance(row, dict) and set(row) == {"rss_kib", "peak_rss_kib"})
        require(type(row["rss_kib"]) is int and type(row["peak_rss_kib"]) is int
                and 0 <= row["rss_kib"] <= row["peak_rss_kib"])


def validate_soak(value, duration):
    require(isinstance(value, dict) and set(value) == {
        "duration_seconds", "state_only_wall_ms", "state_with_cost_wall_ms", "cost_wall_ms",
        "state_p95_with_cost_ratio", "sqlite_commits", "rss"})
    require(type(value["duration_seconds"]) is int and value["duration_seconds"] == duration)
    count_keys = ("state_only_wall_ms", "state_with_cost_wall_ms", "cost_wall_ms")
    for key in count_keys:
        row = value[key]
        require(isinstance(row, dict) and set(row) == {"samples", "p50", "p95"})
        require(type(row["samples"]) is int and row["samples"] > 0)
        require(number(row["p50"], 0, 1e15) and number(row["p95"], row["p50"], 1e15)
                and row["p50"] > 0)
    require(number(value["state_p95_with_cost_ratio"], 0, 1e6)
            and value["state_p95_with_cost_ratio"] > 0)
    commits = value["sqlite_commits"]
    require(isinstance(commits, dict) and set(commits) == {"min", "max"}
            and type(commits["min"]) is int and type(commits["max"]) is int
            and commits["min"] >= duration and commits["min"] <= commits["max"])
    rss = value["rss"]
    require(isinstance(rss, dict) and set(rss) == {
        "samples", "start_median_kib", "end_median_kib", "max_kib", "peak_max_kib",
        "slope_median_kib_per_minute"})
    require(type(rss["samples"]) is int and rss["samples"] >= duration)
    for key in ("start_median_kib", "end_median_kib", "max_kib", "peak_max_kib"):
        require(type(rss[key]) in (int, float) and rss[key] >= 0)
    require(rss["max_kib"] <= rss["peak_max_kib"])
    require(number(rss["slope_median_kib_per_minute"], -1e9, 1e9))


def validate_report(report, scenario):
    require(isinstance(report, dict) and set(report) == {"fixture", "measurements", "scope"})
    require(isinstance(report["scope"], str) and bool(report["scope"].strip()))
    measured = report["measurements"]
    require(isinstance(measured, dict) and set(measured) == {"baseline", "candidate"})
    fixture = {"jobs": 500, "history": 10000, "cost_rows": 20000, "repos": 20,
               "dashboard_rows_per_inventory": 10000, "rounds": 2}
    if scenario == "websocket":
        fixture.update(clients=list(CLIENTS), updates_per_run=3, idle_seconds=6)
        require(same_fields(report["fixture"], fixture))
        # bool compares equal to int inside lists in Python.
        require(all(type(v) is int for v in report["fixture"]["clients"]))
        for row in measured.values():
            require(isinstance(row, dict) and set(row) == {"sha256", "scenarios"}
                    and digest(row["sha256"]))
            scenarios = row["scenarios"]
            require(isinstance(scenarios, dict) and set(scenarios) == {str(c) for c in CLIENTS})
            for clients in CLIENTS:
                observed = scenarios[str(clients)]
                require(isinstance(observed, dict) and set(observed) == {
                    "initial", "updates", "idle_cpu_ms", "idle_wall_ms", "idle_frames", "memory_kib"})
                for phase, count in (("initial", 2), ("updates", 6)):
                    metrics = observed[phase]
                    require(isinstance(metrics, dict) and set(metrics) == {
                        "wall_ms", "process_cpu_ms", "client_ms", "body_bytes"})
                    stats(metrics["wall_ms"], count, positive=True)
                    stats(metrics["process_cpu_ms"], count)
                    stats(metrics["client_ms"], count * clients, positive=True)
                    stats(metrics["body_bytes"], count * clients, positive=True, upper=MAX_BODY)
                stats(observed["idle_cpu_ms"], 2)
                stats(observed["idle_wall_ms"], 2, positive=True)
                frames = observed["idle_frames"]
                require(isinstance(frames, list) and len(frames) == 2
                        and all(isinstance(run, list) and len(run) == clients
                                and all(type(n) is int and n >= 0 for n in run) for run in frames))
                memory(observed["memory_kib"])
        return
    require(scenario in {"control", "representative", "dense_queue"})
    fixture.update(samples_per_endpoint=7, include_cost=True, admission_history=False)
    fixture.update(runtime_ready_hosts=0, soak_seconds=0)
    if scenario == "control":
        fixture.update(jobs=100, history=1000, cost_rows=1000, repos=10,
                       dashboard_rows_per_inventory=80)
    elif scenario == "representative":
        observed_fixture = report.get("fixture")
        require(isinstance(observed_fixture, dict))
        soak_seconds = observed_fixture.get("soak_seconds")
        require(type(soak_seconds) is int and soak_seconds in {0, 300})
        fixture.update(runtime_ready_hosts=16, soak_seconds=soak_seconds)
    elif scenario == "dense_queue":
        fixture.update(jobs=20000, history=50000, cost_rows=0,
                       dashboard_rows_per_inventory=0, samples_per_endpoint=5,
                       include_cost=False, admission_history=True)
    require(same_fields(report["fixture"], fixture))
    endpoints = {"/api/queue", "/api/state"}
    if fixture["include_cost"]:
        endpoints.add("/api/cost")
    count = fixture["samples_per_endpoint"] * fixture["rounds"]
    for variant, row in measured.items():
        row_keys = {"sha256", "runs", "seed_sha256", "ledger_sha256", "memory_kib", "endpoints"}
        if fixture["soak_seconds"]:
            row_keys.add("soak")
        require(isinstance(row, dict) and set(row) == row_keys)
        require(all(digest(row[k]) for k in ("sha256", "seed_sha256", "ledger_sha256")))
        require(type(row["runs"]) is int and row["runs"] == 2)
        memory(row["memory_kib"])
        require(isinstance(row["endpoints"], dict) and set(row["endpoints"]) == endpoints)
        if fixture["soak_seconds"]:
            validate_soak(row["soak"], fixture["soak_seconds"])
        for metrics in row["endpoints"].values():
            keys = {"wall_ms", "process_cpu_ms", "body_bytes"}
            if variant == "candidate":
                keys.add("p50_speedup")
            require(isinstance(metrics, dict) and set(metrics) == keys)
            stats(metrics["wall_ms"], count, positive=True)
            stats(metrics["process_cpu_ms"], count)
            stats(metrics["body_bytes"], count, positive=True, upper=MAX_BODY)
    require(measured["baseline"]["seed_sha256"] == measured["candidate"]["seed_sha256"])
    for endpoint in endpoints:
        before = measured["baseline"]["endpoints"][endpoint]["wall_ms"]["p50"]
        after = measured["candidate"]["endpoints"][endpoint]["wall_ms"]["p50"]
        speedup = measured["candidate"]["endpoints"][endpoint]["p50_speedup"]
        require(type(speedup) in (int, float) and speedup == before / after)
