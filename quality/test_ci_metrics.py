"""Regression tests for the CI evidence reader and grouping rules."""
import copy
from datetime import datetime, timedelta, timezone
import json
import tempfile
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

from ci_metrics import CHECKOUT, COMMON, LINUX, MATRIX, PARALLEL, PERF, SERIAL, capture_response, collect, decode_json, summarize


def fixture(rid=1, event="push", layout="serial", perf=False, outcome="success"):
    sha = f"{rid:040x}"
    run = {"id": rid, "head_sha": sha, "event": event, "run_attempt": 1,
           "path": ".github/workflows/ci.yml", "status": "completed", "conclusion": outcome,
           "repository": {"full_name": "owner/repo"}}
    start = datetime(2026, 12, 16, 9, tzinfo=timezone.utc)
    def stamp(seconds):
        return (start + timedelta(seconds=seconds)).isoformat().replace("+00:00", "Z")
    def times(a, b):
        return {"started_at": stamp(a), "completed_at": stamp(b)}
    def step(name, i, conclusion="success"):
        return {"name": name, "status": "completed", "conclusion": conclusion, **times(i * 10, (i + 1) * 10)}
    checkout = (CHECKOUT,) if layout == "parallel" else ()
    linux_names = COMMON + LINUX + ((PARALLEL,) if layout == "parallel" else SERIAL) + checkout
    linux = [step(name, i) for i, name in enumerate(linux_names)]
    linux.append(step(PERF, len(linux), "success" if perf else "skipped"))
    windows = [step(name, i) for i, name in enumerate(COMMON + checkout)]
    jobs = [{"name": name, "run_id": rid, "run_attempt": 1, "head_sha": sha,
             "status": "completed" if outcome is not None else "in_progress", "conclusion": outcome,
             **times(0, 300 if name == "test (ubuntu-latest)" else 100),
             "steps": linux if name == "test (ubuntu-latest)" else windows} for name in sorted(MATRIX)]
    return {"run": run, "jobs": {"total_count": len(jobs), "jobs": jobs}}


def append_step(job, name, conclusion="success"):
    start = datetime.fromisoformat(job["steps"][-1]["completed_at"].replace("Z", "+00:00"))
    stamp = lambda dt: dt.isoformat().replace("+00:00", "Z")
    job["steps"].append({"name": name, "status": "completed", "conclusion": conclusion,
                         "started_at": stamp(start), "completed_at": stamp(start + timedelta(seconds=10))})


class CiMetricsTests(unittest.TestCase):
    def test_start_delays_are_separate_and_missing_is_not_zero(self):
        one, two, old = (fixture(i, layout="parallel") for i in range(1, 4))
        for record, run_created, job_created in (
                (one, "2026-12-16T08:59:55Z", "2026-12-16T08:59:58Z"),
                (two, "2026-12-16T09:00:00Z", "2026-12-16T09:00:00Z")):
            record["run"]["created_at"] = run_created
            for job in record["jobs"]["jobs"]:
                job["created_at"] = job_created
        result = summarize([one, two, old])
        self.assertEqual(result["runs"][0]["start_delay_seconds"],
                         {"run_to_first_job": 5, "ubuntu_job": 2, "windows_job": 2})
        self.assertEqual(result["runs"][1]["start_delay_seconds"],
                         {"run_to_first_job": 0, "ubuntu_job": 0, "windows_job": 0})
        self.assertEqual(result["runs"][2]["start_delay_seconds"],
                         dict.fromkeys(("run_to_first_job", "ubuntu_job", "windows_job")))
        group, = result["successful_groups"]
        self.assertEqual(group["start_delay_summary"], {
            "run_to_first_job": {"observations": 2, "unavailable": 1, "median_seconds": 2.5},
            "ubuntu_job": {"observations": 2, "unavailable": 1, "median_seconds": 1},
            "windows_job": {"observations": 2, "unavailable": 1, "median_seconds": 1},
        })
        self.assertEqual(group["matrix_wall_seconds"], 300)
        self.assertIsNone(summarize([old])["successful_groups"][0]
                          ["start_delay_summary"]["ubuntu_job"]["median_seconds"])

    def test_job_creation_cannot_precede_run_creation(self):
        for platform in ("ubuntu", "windows"):
            with self.subTest(platform=platform):
                record = fixture(layout="parallel")
                record["run"]["created_at"] = "2026-12-16T08:59:58Z"
                job = next(row for row in record["jobs"]["jobs"]
                           if platform in row["name"])
                job["created_at"] = "2026-12-16T08:59:57Z"
                with self.assertRaisesRegex(ValueError, "job creation precedes run creation"):
                    summarize([record])
                # Historical exports without the run creation time still
                # preserve independently observed job delays.
                del record["run"]["created_at"]
                delays = summarize([record])["runs"][0]["start_delay_seconds"]
                self.assertIsNone(delays["run_to_first_job"])
                self.assertEqual(delays[platform + "_job"], 3)

    def test_start_delays_reject_invalid_or_inverted_creation_timestamps(self):
        for target in ("run", "ubuntu", "windows"):
            for bad in ("invalid", "2026-12-16T09:00:01Z", True):
                with self.subTest(target=target, bad=bad):
                    record = fixture(layout="parallel")
                    if target == "run":
                        row = record["run"]
                    else:
                        row = next(job for job in record["jobs"]["jobs"]
                                   if target in job["name"])
                    row["created_at"] = bad
                    with self.assertRaises(ValueError):
                        summarize([record])

    def test_timestamp_requires_complete_utc_datetime(self):
        from ci_metrics import instant
        for value in ("2026-12-16Z", "2026-12-16X09:00:00Z",
                      "2026-12-16T09:00Z", "2026-12-16T09:00:00+00:00Z"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                instant(value)
        self.assertEqual(instant("2026-12-16T09:00:00.123Z").microsecond, 123000)
        record = fixture()
        for job in record["jobs"]["jobs"]:
            for row in [job, *job["steps"]]:
                row.update(started_at="2026-12-16Z", completed_at="2026-12-16Z")
        with self.assertRaises(ValueError):
            summarize([record])

    def test_offline_cli_rejects_excessive_json_nesting(self):
        from ci_metrics import main
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "deep.json"
            path.write_text("[" * 10000 + "]" * 10000, encoding="utf-8")
            with patch("sys.argv", ["ci_metrics.py", "--input", str(path)]), \
                    patch("sys.stderr"), self.assertRaises(SystemExit) as caught:
                main()
            self.assertEqual(caught.exception.code, 1)

    def test_step_coverage_separates_infrastructure_and_optional_steps(self):
        baseline, extra, skipped, identical = (fixture(i, layout="parallel") for i in range(1, 5))
        append_step(extra["jobs"]["jobs"][0], "extra infrastructure")
        append_step(skipped["jobs"]["jobs"][0], "extra infrastructure", "skipped")
        groups = summarize([baseline, extra, skipped, identical],
                           cohorts=["same=1,2,3,4"])["successful_groups"]
        self.assertEqual(sorted(sorted(g["run_ids"]) for g in groups), [[1, 4], [2], [3]])
        for group in groups:
            self.assertEqual(len(group["step_coverage"]), 2)

    def test_numbered_order_separates_equivalent_inventories(self):
        old, one, two, shuffled = (fixture(i, layout="parallel") for i in range(1, 5))
        for record in (one, two, shuffled):
            for job in record["jobs"]["jobs"]:
                for i, step in enumerate(job["steps"], 1):
                    step["number"] = i
        # Swap names but keep the valid chronological execution slots.
        steps = two["jobs"]["jobs"][0]["steps"]
        steps[0]["name"], steps[1]["name"] = steps[1]["name"], steps[0]["name"]
        # The API array order is not authoritative when step numbers exist.
        shuffled["jobs"]["jobs"][0]["steps"].reverse()
        groups = summarize([old, one, two, shuffled])["successful_groups"]
        self.assertEqual(sorted(sorted(g["run_ids"]) for g in groups), [[1], [2, 4], [3]])

    def test_invalid_or_contradictory_step_numbering_is_rejected(self):
        for kind in ("partial", "duplicate", "boolean", "zero", "reversed"):
            with self.subTest(kind=kind):
                record = fixture(layout="parallel")
                steps = record["jobs"]["jobs"][0]["steps"]
                for i, step in enumerate(steps, 1):
                    step["number"] = i
                if kind == "partial":
                    steps[0].pop("number")
                elif kind == "duplicate":
                    steps[0]["number"] = steps[1]["number"]
                elif kind == "boolean":
                    steps[0]["number"] = True
                elif kind == "zero":
                    steps[0]["number"] = 0
                else:
                    steps[0]["number"], steps[1]["number"] = steps[1]["number"], steps[0]["number"]
                with self.assertRaises(ValueError):
                    summarize([record])

    def test_non_success_diagnostics_attribute_observed_steps_by_platform_and_cohort(self):
        one, two, cancelled = (fixture(i, layout="parallel", outcome=outcome)
                               for i, outcome in ((1, "failure"), (2, "failure"), (3, "cancelled")))
        gate = "Real Docker worker lifecycle (isolated hosted runner)"
        for record in (one, two):
            linux, windows = record["jobs"]["jobs"]
            windows["conclusion"] = "success"
            next(s for s in linux["steps"] if s["name"] == gate)["conclusion"] = "failure"
            next(s for s in linux["steps"] if s["name"] == LINUX[-1])["conclusion"] = "skipped"
        cancelled["jobs"]["jobs"].pop()
        cancelled["jobs"]["total_count"] = 1
        cancelled["jobs"]["jobs"][0].pop("steps")
        result = summarize([one, two, cancelled], cohorts=["candidate=1,2,3"])
        groups = {(g["run_outcome"], g["platform"]): g for g in result["non_success_groups"]}
        linux = groups["failure", "ubuntu"]
        self.assertEqual(linux["observed_non_success_steps"],
                         [{"name": gate, "outcome": "failure", "run_count": 2}])
        self.assertEqual(groups["failure", "windows"]["job_outcomes"], {"success": 2})
        self.assertEqual(groups["failure", "windows"]["observed_non_success_steps"], [])
        self.assertEqual(groups["cancelled", "windows"]["job_outcomes"], {"not_recorded": 1})
        self.assertEqual(groups["cancelled", "ubuntu"]["step_inventories"], {"not_recorded": 1})
        self.assertEqual(result["runs"][0]["job_diagnostics"]["ubuntu"]["step_outcomes"]["skipped"], 2)
        self.assertEqual(result["successful_groups"], [])
        self.assertEqual(result["first_attempts"]["push"]["completed_not_cancelled"], 2)

    def test_non_success_diagnostics_distinguish_pending_from_missing_and_unattributed_failure(self):
        failed = fixture(1, outcome="failure")
        pending = fixture(2, outcome=None)
        pending["run"]["status"] = "in_progress"
        pending["jobs"]["jobs"][0]["steps"][0].update(status="in_progress", conclusion=None)
        pending["jobs"]["jobs"][1]["steps"] = []
        result = summarize([failed, pending])
        first, second = result["runs"]
        self.assertEqual(first["job_diagnostics"]["ubuntu"]["non_success_steps"], {})
        self.assertEqual(first["job_diagnostics"]["ubuntu"]["outcome"], "failure")
        self.assertEqual(second["job_diagnostics"]["ubuntu"]["step_outcomes"]["pending"], 1)
        self.assertEqual(second["job_diagnostics"]["windows"]["step_inventory"], "recorded")
        self.assertEqual(second["job_diagnostics"]["windows"]["step_outcomes"], {})
        self.assertEqual(result["first_attempts"]["push"]["completed_not_cancelled"], 1)

    def test_non_success_job_rejects_contradictory_step_timeline(self):
        for change in ("unfinished", "negative", "before_job", "after_job"):
            with self.subTest(change=change):
                record = fixture(outcome="failure")
                linux = record["jobs"]["jobs"][0]
                step = linux["steps"][0]
                step["conclusion"] = "failure"
                if change == "unfinished":
                    step.update(status="in_progress", conclusion=None)
                elif change == "negative":
                    step["started_at"] = "2026-12-16T09:00:11Z"
                elif change == "before_job":
                    step["started_at"] = "2026-12-16T08:59:59Z"
                else:
                    step["completed_at"] = "2026-12-16T09:05:01Z"
                with self.assertRaises(ValueError):
                    summarize([record])

    def test_non_success_job_rejects_overlaps_and_invalid_numbering(self):
        for kind in ("overlap", "reverse", "partial", "duplicate", "boolean", "zero",
                     "reverse_across_missing", "reverse_completion"):
            with self.subTest(kind=kind):
                record = fixture(outcome="failure")
                steps = record["jobs"]["jobs"][0]["steps"]
                for i, step in enumerate(steps, 1):
                    step["number"] = i
                steps[0]["conclusion"] = "failure"
                if kind == "overlap":
                    steps[0]["completed_at"] = "2026-12-16T09:00:11Z"
                    for step in steps:
                        del step["number"]
                elif kind == "reverse":
                    steps[0]["number"], steps[1]["number"] = 2, 1
                elif kind == "partial":
                    del steps[0]["number"]
                elif kind == "duplicate":
                    steps[0]["number"] = 2
                elif kind == "boolean":
                    steps[0]["number"] = True
                elif kind == "zero":
                    steps[0]["number"] = 0
                else:
                    steps[1].pop("started_at")
                    steps[1].pop("completed_at")
                    steps[0]["number"], steps[2]["number"] = 3, 1
                    if kind == "reverse_completion":
                        steps[0].pop("started_at")
                with self.assertRaises(ValueError):
                    summarize([record])

    def test_non_success_numbering_preserves_partial_times_and_array_order(self):
        for outcome in ("failure", "cancelled"):
            with self.subTest(outcome=outcome):
                record = fixture(outcome=outcome)
                steps = record["jobs"]["jobs"][0]["steps"]
                for i, step in enumerate(steps, 1):
                    step["number"] = i
                steps[0]["conclusion"] = outcome
                steps[1].pop("started_at")
                steps[1].pop("completed_at")
                expected = summarize([record])
                steps.reverse()
                self.assertEqual(summarize([record]), expected)
                # Legacy exports without numbering are still accepted.
                for step in steps:
                    del step["number"]
                self.assertEqual(summarize([record]), expected)

    def test_partial_step_start_constrains_later_numbered_steps(self):
        for outcome in ("failure", "cancelled"):
            for missing_later_start in (False, True):
                with self.subTest(outcome=outcome, missing_later_start=missing_later_start):
                    record = fixture(outcome=outcome)
                    steps = record["jobs"]["jobs"][0]["steps"]
                    for i, step in enumerate(steps, 1):
                        step["number"] = i
                    steps[0]["conclusion"] = outcome
                    steps[0]["started_at"] = "2026-12-16T09:00:25Z"
                    steps[0].pop("completed_at")
                    if missing_later_start:
                        steps[1].pop("started_at")
                    with self.assertRaisesRegex(ValueError, "contradict numbered order"):
                        summarize([record])
                    steps[0]["started_at"] = "2026-12-16T09:00:05Z"
                    summarize([record])

    def test_missing_inventory_does_not_hide_invalid_job_timestamp(self):
        for outcome in ("failure", "cancelled", None):
            for field in ("started_at", "completed_at"):
                if outcome is None and field == "completed_at":
                    continue
                with self.subTest(outcome=outcome, field=field):
                    record = fixture(outcome=outcome)
                    if outcome is None:
                        record["run"]["status"] = "in_progress"
                    job = record["jobs"]["jobs"][0]
                    job.pop("steps")
                    other = "completed_at" if field == "started_at" else "started_at"
                    job.pop(other)
                    job[field] = "invalid"
                    with self.assertRaises(ValueError):
                        summarize([record])
                    job.pop(field)
                    result = summarize([record])
                    self.assertIsNone(result["runs"][0]["job_diagnostics"]["ubuntu"]
                                      ["completed_job_seconds"])

    def test_non_success_job_preserves_partial_and_pending_observations(self):
        failed = fixture(1, outcome="failure")
        pending = fixture(2, outcome=None)
        pending["run"]["status"] = "in_progress"
        for record in (failed, pending):
            step = record["jobs"]["jobs"][0]["steps"][0]
            step.pop("started_at")
            step.pop("completed_at")
        failed["jobs"]["jobs"][0]["steps"][0]["conclusion"] = "failure"
        pending["jobs"]["jobs"][0]["steps"][0].update(status="in_progress", conclusion=None)
        result = summarize([failed, pending])
        self.assertEqual(result["runs"][0]["job_diagnostics"]["ubuntu"]["non_success_steps"],
                         {COMMON[0]: "failure"})
        self.assertEqual(result["runs"][1]["job_diagnostics"]["ubuntu"]["step_outcomes"]["pending"], 1)

    def test_gate_observations_distinguish_failure_skip_absence_and_missing_inventory(self):
        passed = fixture(1, layout="parallel")
        failed = fixture(2, layout="parallel", outcome="failure")
        skipped = fixture(3, layout="parallel", outcome="failure")
        absent = fixture(4, layout="parallel", outcome="failure")
        missing = fixture(5, layout="parallel", outcome="cancelled")
        gate = LINUX[-2]
        for record, value in ((failed, "failure"), (skipped, "skipped")):
            next(s for s in record["jobs"]["jobs"][0]["steps"] if s["name"] == gate)["conclusion"] = value
        absent["jobs"]["jobs"][0]["steps"] = [
            s for s in absent["jobs"]["jobs"][0]["steps"] if s["name"] != gate]
        missing["jobs"]["jobs"][0].pop("steps")
        result = summarize([passed, failed, skipped, absent, missing],
                           cohorts=["one=1,2,3,4,5"])
        group = next(g for g in result["gate_observation_groups"] if g["platform"] == "ubuntu")
        observation = next(s for s in group["steps"] if s["name"] == gate)
        self.assertEqual(observation, {
            "name": gate, "outcomes": {"success": 1, "failure": 1, "skipped": 1},
            "observed_runs": 3, "absent_from_recorded_inventory": 1, "inventory_not_recorded": 1,
        })
        self.assertEqual(group["run_count"], 5)
        self.assertEqual(result["first_attempts"]["push"]["completed_not_cancelled"], 4)

    def test_non_success_completed_job_time_is_observed_not_inferred(self):
        one, two, pending = fixture(1, outcome="failure"), fixture(2, outcome="failure"), fixture(3, outcome=None)
        pending["run"]["status"] = "in_progress"
        two["jobs"]["jobs"][0]["completed_at"] = None
        result = summarize([one, two, pending])
        groups = {(g["run_outcome"], g["platform"]): g for g in result["non_success_groups"]}
        self.assertEqual(groups["failure", "ubuntu"]["completed_job_timing"],
                         {"observations": 1, "unavailable": 1, "sum_seconds": 300})
        self.assertEqual(groups["failure", "windows"]["completed_job_timing"],
                         {"observations": 2, "unavailable": 0, "sum_seconds": 200})
        self.assertEqual(groups["pending", "ubuntu"]["completed_job_timing"],
                         {"observations": 0, "unavailable": 1, "sum_seconds": None})
        one["jobs"]["jobs"][0]["completed_at"] = "2026-12-16T08:59:59Z"
        with self.assertRaises(ValueError):
            summarize([one])

    def test_non_success_diagnostics_reject_ambiguous_observations(self):
        for kind in ("duplicate", "invalid_status", "success_with_failed_step"):
            with self.subTest(kind=kind):
                record = fixture(outcome="failure")
                linux = record["jobs"]["jobs"][0]
                if kind == "duplicate":
                    linux["steps"].append(copy.deepcopy(linux["steps"][0]))
                elif kind == "invalid_status":
                    linux["steps"][0]["status"] = "unknown"
                else:
                    linux["conclusion"] = "success"
                    linux["steps"][0]["conclusion"] = "failure"
                with self.assertRaises(ValueError):
                    summarize([record])

    def test_all_successful_steps_and_unattributed_job_time_are_reported(self):
        one, two = fixture(1, layout="parallel"), fixture(2, layout="parallel")
        for record in (one, two):
            append_step(record["jobs"]["jobs"][0], "Cache restoration")
        two["jobs"]["jobs"][0]["completed_at"] = "2026-12-16T09:05:20Z"
        result = summarize([one, two])
        group = result["successful_groups"][0]
        self.assertEqual(group["recorded_step_median_seconds"]["ubuntu"]["Cache restoration"], 10)
        self.assertNotIn(PERF, group["recorded_step_median_seconds"]["ubuntu"])
        self.assertNotIn("Cache restoration", group["gate_median_seconds"]["ubuntu"])
        for run in result["runs"]:
            timing = run["timing_breakdown"]["ubuntu"]
            self.assertAlmostEqual(sum(timing["recorded_step_seconds"].values()) +
                                   timing["unattributed_seconds"], run["ubuntu_seconds"])
        self.assertEqual(group["unattributed_median_seconds"]["ubuntu"],
                         result["runs"][0]["timing_breakdown"]["ubuntu"]["unattributed_seconds"] + 10)
        self.assertEqual(group["matrix_wall_range_seconds"], {"min": 300, "max": 320})

    @patch("ci_metrics.capture_response")
    def test_collect_rejects_bad_cohort_without_network(self, capture):
        with self.assertRaises(ValueError):
            collect("owner/repo", [1, 2], cohorts=["partial=1"])
        capture.assert_not_called()

    @patch("ci_metrics.capture_response")
    def test_collect_validates_run_before_jobs_and_jobs_before_next_run(self, capture):
        record = fixture()
        for field, value in (("run_attempt", 2), ("path", ".github/workflows/other.yml"),
                             ("head_sha", "bad"), ("conclusion", "bad")):
            with self.subTest(field=field):
                capture.reset_mock(side_effect=True)
                capture.side_effect = [json.dumps(dict(record["run"], **{field: value})).encode()]
                with self.assertRaises(ValueError):
                    collect("owner/repo", [1, 2])
                self.assertEqual(capture.call_count, 1)
        record["jobs"]["jobs"][0]["steps"].pop(0)
        capture.reset_mock(side_effect=True)
        capture.side_effect = [json.dumps(record["run"]).encode(), json.dumps(record["jobs"]).encode()]
        with self.assertRaises(ValueError):
            collect("owner/repo", [1, 2])
        self.assertEqual(capture.call_count, 2)

    def test_explicit_cohorts_separate_same_layout_and_outcomes(self):
        old = fixture(1, layout="parallel")
        new = fixture(2, layout="parallel")
        cancelled = fixture(3, layout="parallel", outcome="cancelled")
        failed = fixture(4, layout="parallel", outcome="failure")
        new["jobs"]["jobs"][0]["completed_at"] = "2026-12-16T09:04:00Z"
        records = [old, new, cancelled, failed]
        result = summarize(records, cohorts=["baseline=1,3", "candidate=2,4"])
        groups = {g["cohort"]: g for g in result["successful_groups"]}
        self.assertEqual(groups["baseline"]["run_ids"], [1])
        self.assertEqual(groups["candidate"]["run_ids"], [2])
        self.assertEqual(groups["baseline"]["ubuntu_seconds"], 300)
        self.assertEqual(groups["candidate"]["ubuntu_seconds"], 240)
        rates = {g["cohort"]: g for g in result["cohort_first_attempts"]}
        self.assertEqual(rates["baseline"]["success_fraction"], 1)
        self.assertEqual(rates["candidate"]["success_fraction"], 0.5)
        self.assertEqual(result["first_attempts"]["push"]["success_fraction"], 2 / 3)
        self.assertEqual([r["cohort"] for r in result["runs"]],
                         ["baseline", "candidate", "baseline", "candidate"])
        unlabelled = summarize(records)
        self.assertEqual(len(unlabelled["successful_groups"]), 1)
        self.assertIsNone(unlabelled["successful_groups"][0]["cohort"])

    def test_cohorts_reject_ambiguous_or_incomplete_partitions(self):
        records = [fixture(1), fixture(2)]
        for specs in ([], ["base=1"], ["base=1,2", "new=2"],
                      ["base=1,1", "new=2"], ["base=1", "base=2"],
                      ["base=1,3"], ["bad label=1,2"], ["base=01,2"],
                      ["base=1,2,"], ["base=1, 2"], ["base"], [1]):
            with self.subTest(specs=specs), self.assertRaises(ValueError):
                summarize(records, cohorts=specs)

    def test_cohorts_preserve_workload_separation(self):
        records = [fixture(1, event="pull_request", perf=True),
                   fixture(2, event="pull_request", perf=True),
                   fixture(3, event="push"), fixture(4, event="pull_request")]
        groups = summarize(records, cohorts=["same=1,2,3,4"])["successful_groups"]
        self.assertEqual(len(groups), 4)
        self.assertTrue(all(g["cohort"] == "same" for g in groups))

    def test_offline_cli_accepts_explicit_cohorts(self):
        from ci_metrics import main
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "evidence.json"
            path.write_text(json.dumps([fixture(1), fixture(2)]), encoding="utf-8")
            with patch("sys.argv", ["ci_metrics.py", "--input", str(path),
                                    "--cohort", "old=1", "--cohort", "new=2"]), \
                    patch("builtins.print") as output:
                main()
            result = json.loads(output.call_args.args[0])
            self.assertEqual({g["cohort"] for g in result["successful_groups"]}, {"old", "new"})

    def test_separates_event_layout_and_optional_workload(self):
        records = [fixture(1), fixture(2), fixture(3, layout="parallel"),
                   fixture(4, event="pull_request"), fixture(5, event="pull_request", perf=True)]
        records[1]["jobs"]["jobs"][0]["completed_at"] = "2026-12-16T09:05:20Z"
        result = summarize(records)
        groups = result["successful_groups"]
        self.assertEqual(len(groups), 4)
        serial = next(g for g in groups if g["event"] == "push" and g["process_layout"] == "serial")
        self.assertEqual(serial["count"], 2)
        self.assertEqual(serial["ubuntu_seconds"], 310)
        self.assertEqual(serial["process_seconds"], 70)

    def test_unknown_benchmark_scenarios_are_never_pooled(self):
        one = fixture(1, event="pull_request", perf=True)
        two = fixture(2, event="pull_request", perf=True)
        two["jobs"]["jobs"][0]["completed_at"] = "2026-12-16T09:10:00Z"
        three = fixture(3, event="pull_request")
        four = fixture(4, event="pull_request")
        groups = summarize([one, two, three, four])["successful_groups"]
        by_id = {g["benchmark_run_id"]: g for g in groups}
        self.assertEqual(set(by_id), {None, 1, 2})
        self.assertEqual(by_id[1]["ubuntu_seconds"], 300)
        self.assertEqual(by_id[2]["ubuntu_seconds"], 600)
        self.assertEqual(by_id[None]["run_ids"], [3, 4])

    def test_json_rejects_duplicate_and_nonfinite_values(self):
        for raw in (b'{"id":1,"id":2}', b'{"a":{"x":1,"x":2}}',
                    b'{"x":NaN}', b'{"x":Infinity}', b'{"x":-Infinity}',
                    b'{"x":1e309}'):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                decode_json(raw)
        self.assertEqual(decode_json(b'{"x":1.5,"y":[true,null]}'),
                         {"x": 1.5, "y": [True, None]})

    @patch("ci_metrics.capture_response")
    def test_transport_refuses_ambiguous_evidence_before_jobs(self, run):
        raw = json.dumps(fixture()["run"]).encode()
        raw = raw[:-1] + b', "id": 1}'
        run.return_value = raw
        with self.assertRaises(ValueError):
            collect("owner/repo", [1])
        self.assertEqual(run.call_count, 1)

    def test_offline_cli_rejects_ambiguous_evidence(self):
        raw = json.dumps([fixture()])
        raw = raw.replace('"id": 1,', '"id": 1, "id": 1,', 1)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "evidence.json"
            path.write_text(raw, encoding="utf-8")
            from ci_metrics import main
            with patch("sys.argv", ["ci_metrics.py", "--input", str(path)]), \
                    patch("sys.stderr"), self.assertRaises(SystemExit) as caught:
                main()
            self.assertEqual(caught.exception.code, 1)

    def test_windows_rustfmt_coverage_is_not_pooled(self):
        missing = fixture(1, layout="parallel")
        skipped = fixture(2, layout="parallel")
        passed = fixture(3, layout="parallel")
        for record, conclusion in ((skipped, "skipped"), (passed, "success")):
            windows = record["jobs"]["jobs"][1]
            append_step(windows, "Rustfmt", conclusion)
        groups = summarize([missing, skipped, passed])["successful_groups"]
        self.assertEqual({g["windows_rustfmt"]: g["run_ids"] for g in groups},
                         {"not_recorded": [1], "skipped": [2], "success": [3]})
        for status, conclusion in (("completed", "failure"), ("in_progress", None)):
            broken = copy.deepcopy(passed)
            broken["jobs"]["jobs"][1]["steps"][-1].update(status=status, conclusion=conclusion)
            with self.assertRaises(ValueError):
                summarize([broken])
        broken = copy.deepcopy(passed)
        broken["jobs"]["jobs"][1]["steps"][-1]["completed_at"] = "2026-12-16T09:10:00Z"
        with self.assertRaises(ValueError):
            summarize([broken])

    def test_checkout_coverage_is_not_pooled(self):
        older, newer = fixture(1), fixture(2)
        for job in newer["jobs"]["jobs"]:
            append_step(job, CHECKOUT)
        groups = summarize([older, newer])["successful_groups"]
        self.assertEqual({g["exact_checkout"]: g["run_ids"] for g in groups},
                         {False: [1], True: [2]})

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

    def test_every_required_gate_on_each_platform_is_mandatory(self):
        for layout in ("serial", "parallel"):
            for index in (0, 1):
                names = [s["name"] for s in fixture(layout=layout)["jobs"]["jobs"][index]["steps"] if s["name"] != PERF]
                for name in names:
                    with self.subTest(layout=layout, platform=index, gate=name):
                        record = fixture(layout=layout)
                        steps = record["jobs"]["jobs"][index]["steps"]
                        step = next(s for s in steps if s["name"] == name)
                        step["conclusion"] = "skipped"
                        with self.assertRaises(ValueError):
                            summarize([record])
                        steps.remove(step)
                        with self.assertRaises(ValueError):
                            summarize([record])

    def test_rejects_contradictory_outcomes_and_times(self):
        for change in ("unknown_conclusion", "pending_success", "job_unknown", "bool_attempt", "bool_id",
                       "duplicate_windows_step", "outside_job", "overlap", "push_perf", "perf_not_completed"):
            with self.subTest(change=change):
                record = fixture()
                run = record["run"]
                linux, windows = record["jobs"]["jobs"]
                if change == "unknown_conclusion": run["conclusion"] = "typo"
                elif change == "pending_success": run["status"] = "in_progress"
                elif change == "job_unknown": windows["status"] = "invalid"
                elif change == "bool_attempt": windows["run_attempt"] = True
                elif change == "bool_id": windows["run_id"] = True
                elif change == "duplicate_windows_step": windows["steps"].append(copy.deepcopy(windows["steps"][0]))
                elif change == "outside_job": linux["steps"][0]["started_at"] = "2026-12-16T08:59:59Z"
                elif change == "overlap":
                    first, second = [next(s for s in linux["steps"] if s["name"] == name) for name in SERIAL[:2]]
                    second["started_at"] = first["started_at"]
                elif change == "push_perf": linux["steps"][-1]["conclusion"] = "success"
                elif change == "perf_not_completed": linux["steps"][-1]["status"] = "in_progress"
                with self.assertRaises(ValueError):
                    summarize([record])

    def test_matrix_wall_and_gate_medians(self):
        one, two = fixture(), fixture(2)
        two["jobs"]["jobs"][0]["completed_at"] = "2026-12-16T09:05:20Z"
        group = summarize([one, two])["successful_groups"][0]
        self.assertEqual(group["matrix_wall_seconds"], 310)
        self.assertEqual(group["gate_median_seconds"]["ubuntu"][LINUX[0]], 10)
        self.assertEqual(group["gate_median_seconds"]["windows"][COMMON[0]], 10)
        self.assertNotIn(PERF, group["gate_median_seconds"]["ubuntu"])

    def test_rejects_contradictory_extra_steps_and_completed_run(self):
        for conclusion in ("failure", "cancelled", "neutral", None):
            with self.subTest(conclusion=conclusion):
                record = fixture()
                windows = record["jobs"]["jobs"][1]
                append_step(windows, "unexpected infrastructure", conclusion)
                if conclusion is None:
                    windows["steps"][-1]["status"] = "in_progress"
                with self.assertRaises(ValueError):
                    summarize([record])
        record = fixture()
        windows = record["jobs"]["jobs"][1]
        append_step(windows, "unexpected overlap")
        windows["steps"][-1]["started_at"] = windows["steps"][0]["started_at"]
        with self.assertRaises(ValueError):
            summarize([record])
        record = fixture(outcome="failure")
        record["jobs"]["jobs"][1].update(status="in_progress", conclusion=None)
        with self.assertRaises(ValueError):
            summarize([record])

    def test_rejects_mixed_repositories_but_accepts_case_variants(self):
        one, two = fixture(), fixture(2)
        two["run"]["repository"]["full_name"] = "OWNER/Repo"
        self.assertEqual(summarize([one, two])["repository"], "owner/repo")
        two["run"]["repository"]["full_name"] = "other/repo"
        with self.assertRaises(ValueError):
            summarize([one, two])
        with self.assertRaises(ValueError):
            collect("../repo", [1])

    def test_capture_bounds_real_subprocess_and_checks_exit(self):
        def command(source):
            return [sys.executable, "-c", source]

        # Send wire bytes, independent of the platform's text newline.
        self.assertEqual(capture_response(command(r"import sys; sys.stdout.buffer.write(b'x' * 63 + b'\n')"),
                                          limit=64, timeout=5),
                         b"x" * 63 + b"\n")
        with self.assertRaises(ValueError):
            capture_response(command(r"import sys; sys.stdout.buffer.write(b'x' * 63 + b'\r\n')"),
                             limit=64, timeout=5)
        for size in (65, 8 * 1024 * 1024):
            with self.subTest(size=size), self.assertRaises(ValueError):
                capture_response(command(f"import sys; sys.stdout.buffer.write(b'x' * {size})"),
                                 limit=64, timeout=5)
        with self.assertRaises(ValueError):
            capture_response(command("import sys; print('ok'); sys.exit(7)"),
                             limit=64, timeout=5)
        self.assertEqual(capture_response(
            command(r"import sys; sys.stderr.buffer.write(b'e' * 8388608); sys.stdout.buffer.write(b'ok\n')"),
            limit=64, timeout=5), b"ok\n")

    def test_capture_deadline_applies_to_read_and_exit(self):
        for source in ("import time; time.sleep(20)",
                       "import os,time; os.close(1); time.sleep(20)"):
            with self.subTest(source=source), self.assertRaises(subprocess.TimeoutExpired):
                capture_response([sys.executable, "-c", source], limit=64, timeout=0.5)

    @patch("ci_metrics.capture_response")
    def test_collect_shares_budget_across_requests_and_stops_before_next_run(self, capture):
        one = fixture()
        run = json.dumps(one["run"]).encode()
        jobs = json.dumps(one["jobs"]).encode()
        capture.side_effect = [run, jobs]
        with patch("ci_metrics.MAX_INPUT_BYTES", len(run) + len(jobs)):
            with self.assertRaisesRegex(ValueError, "aggregate"):
                collect("owner/repo", [1, 2])
        self.assertEqual(capture.call_count, 2)
        self.assertEqual([call.kwargs["limit"] for call in capture.call_args_list],
                         [len(run) + len(jobs), len(jobs)])
        capture.reset_mock(side_effect=True)
        capture.side_effect = [run, jobs]
        with patch("ci_metrics.MAX_INPUT_BYTES", len(run) + len(jobs) - 1):
            with self.assertRaisesRegex(ValueError, "size limit"):
                collect("owner/repo", [1])
        self.assertEqual(capture.call_count, 2)
        self.assertEqual(capture.call_args.kwargs["limit"], len(jobs) - 1)

    @patch("ci_metrics.capture_response")
    def test_collect_uses_exact_first_attempt_and_refuses_wrong_repository(self, run):
        record = fixture()
        def response(value):
            return json.dumps(value).encode()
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
