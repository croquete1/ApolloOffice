"""Regression tests for the CI evidence reader and grouping rules."""
import copy
import json
import subprocess
import unittest
from unittest.mock import patch

from ci_metrics import MATRIX, PARALLEL, PERF, SERIAL, collect, summarize


def fixture(rid=1, event="push", layout="serial", perf=False, outcome="success"):
    sha = f"{rid:040x}"
    run = {"id": rid, "head_sha": sha, "event": event, "run_attempt": 1,
           "path": ".github/workflows/ci.yml", "status": "completed", "conclusion": outcome,
           "repository": {"full_name": "owner/repo"}}
    times = {"started_at": "2026-12-16T09:00:00Z", "completed_at": "2026-12-16T09:00:10Z"}
    def step(name, conclusion="success"):
        return {"name": name, "status": "completed", "conclusion": conclusion, **times}
    steps = [step(name) for name in ((PARALLEL,) if layout == "parallel" else SERIAL)]
    steps.append(step(PERF, "success" if perf else "skipped"))
    jobs = [{"name": name, "run_id": rid, "run_attempt": 1, "head_sha": sha,
             "status": "completed", "conclusion": outcome, **times,
             "steps": steps if name == "test (ubuntu-latest)" else []} for name in sorted(MATRIX)]
    return {"run": run, "jobs": {"total_count": len(jobs), "jobs": jobs}}


class CiMetricsTests(unittest.TestCase):
    def test_separates_event_layout_and_optional_workload(self):
        records = [fixture(1), fixture(2), fixture(3, layout="parallel"),
                   fixture(4, event="pull_request"), fixture(5, event="pull_request", perf=True)]
        records[1]["jobs"]["jobs"][0]["completed_at"] = "2026-12-16T09:00:30Z"
        result = summarize(records)
        groups = result["successful_groups"]
        self.assertEqual(len(groups), 4)
        serial = next(g for g in groups if g["event"] == "push" and g["process_layout"] == "serial")
        self.assertEqual(serial["count"], 2)
        self.assertEqual(serial["ubuntu_seconds"], 20)
        self.assertEqual(serial["process_seconds"], 70)

    def test_first_pass_excludes_pending_and_cancelled_but_not_failure(self):
        pending = fixture(4, outcome=None)
        pending["run"]["status"] = "in_progress"
        records = [fixture(1), fixture(2, outcome="failure"), fixture(3, outcome="cancelled"), pending]
        rate = summarize(records)["first_attempts"]["push"]
        self.assertEqual(rate["success_fraction"], 0.5)
        self.assertEqual(rate["completed_not_cancelled"], 2)
        self.assertEqual(rate["outcomes"], {"success": 1, "failure": 1, "cancelled": 1, "pending": 1})
        self.assertIsNone(summarize([pending])["first_attempts"]["push"]["success_fraction"])

    def test_rejects_mismatched_or_incomplete_success_evidence(self):
        for change in ("sha", "attempt", "id", "missing_job", "duplicate_job", "missing_step",
                       "skipped_step", "mixed_layout", "negative_duration", "pagination", "duplicate_run"):
            with self.subTest(change=change):
                record = fixture()
                rows = record["jobs"]["jobs"]
                if change == "sha": rows[0]["head_sha"] = "f" * 40
                elif change == "attempt": rows[0]["run_attempt"] = 2
                elif change == "id": rows[0]["run_id"] = 999
                elif change == "missing_job": rows.pop(); record["jobs"]["total_count"] = 1
                elif change == "duplicate_job": rows[1]["name"] = rows[0]["name"]
                elif change == "missing_step": rows[0]["steps"].pop(0)
                elif change == "skipped_step": rows[0]["steps"][0]["conclusion"] = "skipped"
                elif change == "mixed_layout": rows[0]["steps"].append(dict(rows[0]["steps"][0], name=PARALLEL))
                elif change == "negative_duration": rows[0]["completed_at"] = "2026-12-16T08:00:00Z"
                elif change == "pagination": record["jobs"]["total_count"] = 3
                with self.assertRaises(ValueError):
                    summarize([record, copy.deepcopy(record)] if change == "duplicate_run" else [record])

    @patch("ci_metrics.subprocess.run")
    def test_collect_uses_exact_first_attempt_and_refuses_wrong_repository(self, run):
        record = fixture()
        def response(value):
            return subprocess.CompletedProcess([], 0, stdout=json.dumps(value).encode(), stderr=b"")
        run.side_effect = [response(record["run"]), response(record["jobs"])]
        self.assertEqual(collect("owner/repo", [1]), [record])
        self.assertEqual([call.args[0] for call in run.call_args_list], [
            ["gh", "api", "--hostname", "github.com", "repos/owner/repo/actions/runs/1/attempts/1"],
            ["gh", "api", "--hostname", "github.com", "repos/owner/repo/actions/runs/1/attempts/1/jobs?per_page=100"],
        ])
        record["run"]["repository"]["full_name"] = "other/repo"
        run.reset_mock(side_effect=True)
        run.return_value = response(record["run"])
        with self.assertRaises(ValueError):
            collect("owner/repo", [1])
        self.assertEqual(run.call_count, 1)


if __name__ == "__main__":
    unittest.main()
