import unittest

from benchmark_queue import PATHS, compare, cpu_ticks, semantic_queue, summarize


class QueueBenchmarkTests(unittest.TestCase):
    def test_summary_nearest_rank_and_median(self):
        self.assertEqual(summarize([4, 1, 2, 3]), {"samples": 4, "p50": 2.5, "p95": 4})
        for invalid in ([], [-1], [float("nan")]):
            with self.assertRaises(ValueError):
                summarize(invalid)

    def test_proc_stat_comm_with_parenthesis(self):
        self.assertEqual(cpu_ticks("123 (name) with spaces) S " +
                                  " ".join(str(i) for i in range(1, 20))), 23)

    def test_queue_requires_actual_evaluation_and_stable_semantics(self):
        queue = {"total": 1, "unassigned_total": 1, "eligible_total": 0,
                 "job_age_known": 1, "blocked_counts": {"repository_disabled": 1},
                 "next": None, "paused": [], "draining": False,
                 "reconciling_hunter_results": 0, "jobs": [{"id": 1, "age_ms": 8}]}
        first = semantic_queue("/api/queue", queue, 1)
        queue["jobs"][0]["age_ms"] = 20
        self.assertEqual(semantic_queue("/api/queue", queue, 1), first)
        queue["jobs"][0]["id"] = 2
        self.assertNotEqual(semantic_queue("/api/queue", queue, 1), first)
        state = {"ops": {"waiting": 1, "paused": False, "queue_diagnostics": queue}}
        semantic_queue("/api/state", state, 1)
        state["ops"]["paused"] = True
        with self.assertRaises(ValueError):
            semantic_queue("/api/state", state, 1)

    def test_comparison_requires_same_semantics_and_binary(self):
        def run(binary, wall, signature="same"):
            return {"sha256": binary, "memory": {},
                    "fingerprints": dict.fromkeys(PATHS, signature),
                    "observations": {path: {"wall_ms": [wall], "process_cpu_ms": [0],
                                            "body_bytes": [100]} for path in PATHS}}
        result = compare({"baseline": [run("a", 100)], "candidate": [run("b", 10)]})
        self.assertEqual(result["candidate"]["endpoints"]["/api/state"]["p50_speedup"], 10)
        with self.assertRaises(ValueError):
            compare({"baseline": [run("a", 100)], "candidate": [run("b", 10, "different")]})
        with self.assertRaises(ValueError):
            compare({"candidate": [run("b", 10), run("c", 10)]})


if __name__ == "__main__":
    unittest.main()
