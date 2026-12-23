"""Contract checks for every A/B publication scenario."""
import copy
import unittest

from benchmark_report import validate_report


def stats(count):
    return {"samples": count, "p50": 1, "p95": 2}


def memory():
    return [{"rss_kib": 1, "peak_rss_kib": 2} for _ in range(2)]


def queue_report(scenario, *, soak=None):
    dense = scenario == "dense_queue"
    control = scenario == "control"
    if soak is None:
        soak = scenario == "representative"
    fixture = {
        "jobs": 20000 if dense else 100 if control else 500,
        "history": 50000 if dense else 1000 if control else 10000,
        "cost_rows": 0 if dense else 1000 if control else 20000,
        "repos": 10 if control else 20,
        "dashboard_rows_per_inventory": 0 if dense else 80 if control else 10000,
        "rounds": 2, "samples_per_endpoint": 5 if dense else 7,
        "include_cost": not dense, "admission_history": dense,
        "runtime_ready_hosts": 16 if not dense and not control else 0,
        "soak_seconds": 300 if scenario == "representative" and soak else 0,
    }
    paths = ["/api/state", "/api/queue"] + ([] if dense else ["/api/cost"])
    measured = {}
    for variant, digest in (("baseline", "a"), ("candidate", "b")):
        endpoints = {path: {key: stats(fixture["samples_per_endpoint"] * 2)
                            for key in ("wall_ms", "process_cpu_ms", "body_bytes")}
                     for path in paths}
        if variant == "candidate":
            for endpoint in endpoints.values():
                endpoint["p50_speedup"] = 1.0
        measured[variant] = {"sha256": digest * 64, "runs": 2, "seed_sha256": "c" * 64,
                             "ledger_sha256": "d" * 64, "memory_kib": memory(),
                             "endpoints": endpoints}
        if fixture["soak_seconds"]:
            measured[variant]["soak"] = {
                "duration_seconds": 300,
                "state_only_wall_ms": stats(48),
                "state_with_cost_wall_ms": stats(48),
                "cost_wall_ms": stats(48),
                "state_p95_with_cost_ratio": 1.1,
                "sqlite_commits": {"min": 3000, "max": 3100},
                "rss": {"samples": 300, "start_median_kib": 1000,
                        "end_median_kib": 1100, "max_kib": 1200,
                        "peak_max_kib": 1300, "slope_median_kib_per_minute": 50.0},
            }
    return {"fixture": fixture, "scope": "synthetic", "measurements": measured}


def websocket_report():
    fixture = {"jobs": 500, "history": 10000, "cost_rows": 20000, "repos": 20,
               "dashboard_rows_per_inventory": 10000, "rounds": 2,
               "clients": [1, 10, 20], "updates_per_run": 3, "idle_seconds": 6}
    measured = {}
    for variant, digest in (("baseline", "a"), ("candidate", "b")):
        scenarios = {}
        for clients in fixture["clients"]:
            row = {}
            for phase, count in (("initial", 2), ("updates", 6)):
                row[phase] = {key: stats(count) for key in ("wall_ms", "process_cpu_ms")}
                row[phase].update({key: stats(count * clients)
                                   for key in ("client_ms", "body_bytes")})
            row.update(idle_cpu_ms=stats(2), idle_wall_ms=stats(2),
                       idle_frames=[[0] * clients for _ in range(2)], memory_kib=memory())
            scenarios[str(clients)] = row
        measured[variant] = {"sha256": digest * 64, "scenarios": scenarios}
    return {"fixture": fixture, "scope": "synthetic", "measurements": measured}


class BenchmarkReportTests(unittest.TestCase):
    def test_all_four_workloads(self):
        for scenario in ("control", "representative", "dense_queue"):
            with self.subTest(scenario=scenario):
                validate_report(queue_report(scenario), scenario)
        validate_report(queue_report("representative", soak=False), "representative")
        validate_report(websocket_report(), "websocket")

    def test_queue_rejects_mismatched_workload_seed_and_statistics(self):
        for change in ("seed", "metric", "memory", "workload", "bool", "speedup", "soak"):
            with self.subTest(change=change):
                report = queue_report("representative")
                candidate = report["measurements"]["candidate"]
                endpoint = candidate["endpoints"]["/api/state"]
                if change == "seed":
                    candidate["seed_sha256"] = "e" * 64
                elif change == "metric":
                    endpoint["wall_ms"]["p95"] = 0
                elif change == "memory":
                    candidate["memory_kib"][0]["rss_kib"] = 3
                elif change == "workload":
                    report["fixture"]["include_cost"] = 1
                elif change == "bool":
                    endpoint["wall_ms"]["p50"] = True
                elif change == "speedup":
                    endpoint["p50_speedup"] = 2
                else:
                    report["fixture"]["soak_seconds"] = 120
                with self.assertRaises(ValueError):
                    validate_report(report, "representative")
        with self.assertRaises(ValueError):
            validate_report(queue_report("control"), "dense_queue")

    def test_websocket_rejects_incomplete_clients_and_updates(self):
        valid = websocket_report()
        for change in ("scenario", "count", "frames", "bool", "missing"):
            with self.subTest(change=change):
                report = copy.deepcopy(valid)
                scenarios = report["measurements"]["candidate"]["scenarios"]
                row = scenarios["20"]
                if change == "scenario":
                    del scenarios["10"]
                elif change == "count":
                    row["updates"]["client_ms"]["samples"] = 119
                elif change == "frames":
                    row["idle_frames"][0].pop()
                elif change == "bool":
                    report["fixture"]["clients"][0] = True
                else:
                    del row["initial"]["body_bytes"]
                with self.assertRaises(ValueError):
                    validate_report(report, "websocket")


if __name__ == "__main__":
    unittest.main()
