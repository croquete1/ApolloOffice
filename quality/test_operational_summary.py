import io
import json
import unittest
from unittest.mock import patch

from operational_summary import summarize


def stream(*items):
    return io.BytesIO(b"".join(json.dumps(item).encode() + b"\n" for item in items))


def good(t, **fields):
    return {"elapsed_s": t, "status": "ok", **fields}


class SummaryTests(unittest.TestCase):
    def test_summary_ranges_preserve_first_ties_and_reject_invalid_values(self):
        rows = [good(0, eligible_observed=0, waiting=0, unassigned_observed=0,
                     blocked={"budget": 0}, delivery={"open_fixes": 0},
                     host_telemetry={"fresh": 1, "cpu_samples": 1,
                                     "cpu_load_ratio_max": -0.0},
                     job_age_known=0, done_rolling_24h=0),
                good(10, eligible_observed=2**65, waiting=2**65,
                     unassigned_observed=2**66, blocked={"budget": 2**65},
                     delivery={"open_fixes": 2**65},
                     host_telemetry={"fresh": 1, "cpu_samples": 1,
                                     "cpu_load_ratio_max": 0},
                     job_age_known=1, oldest_unassigned_job_age_ms=2**65,
                     done_rolling_24h=2**65),
                good(20, eligible_observed=1, waiting=1, unassigned_observed=4,
                     blocked={"budget": 2}, delivery={"open_fixes": 2},
                     host_telemetry={"fresh": 1, "cpu_samples": 1,
                                     "cpu_load_ratio_max": float("nan")},
                     job_age_known=1, oldest_unassigned_job_age_ms=5,
                     done_rolling_24h=2),
                good(30, waiting=True, delivery={"open_fixes": -1},
                     host_telemetry={"fresh": 1, "cpu_samples": 1,
                                     "cpu_load_ratio_max": float("inf")},
                     done_rolling_24h=False),
                {"elapsed_s": 40, "status": "unavailable", "waiting": 9999}]
        result = summarize(stream(*rows), 10, 60)
        self.assertEqual(result["waiting"], {"samples": 3, "max": 2**65})
        self.assertEqual(result["eligible_observed"], {"samples": 3, "max": 2**65})
        self.assertEqual(result["blocked_observations"]["budget"],
                         {"samples": 3, "min": 0, "max": 2**65})
        self.assertEqual(result["blocked_observations"]["paused"],
                         {"samples": 0, "min": None, "max": None})
        self.assertEqual(result["delivery_observations"]["open_fixes"],
                         {"samples": 3, "min": 0, "max": 2**65})
        self.assertEqual(result["done_rolling_24h"], {"samples": 3, "min": 0, "max": 2**65})
        self.assertEqual(result["job_age_known"], {"samples": 3, "min": 0, "max": 1})
        self.assertEqual(result["oldest_unassigned_job_age_ms"],
                         {"samples": 2, "min": 5, "max": 2**65})
        # Equal signed-zero and integer observations preserve the first value and type.
        observed = result["host_telemetry_observations"]["cpu_load_ratio_max"]
        self.assertEqual(json.dumps(observed), '{"samples": 2, "min": -0.0, "max": -0.0}')

    def test_dense_ranges_do_not_retain_every_sample(self):
        # Isolate tracemalloc so this memory guard does not change suite-global tracing.
        import subprocess
        import sys
        from pathlib import Path
        code = """
import json, tracemalloc
from operational_summary import summarize
from operational_sample import BLOCKS
class Stream:
    def __init__(self): self.i = 0
    def readline(self, limit):
        if self.i == 4096: return b''
        i = self.i
        self.i += 1
        v = 500 + i
        row = dict(status='ok', elapsed_s=i*10, waiting=v, eligible_observed=v,
                   unassigned_observed=v*2, blocked={k:v-j for j,k in enumerate(BLOCKS)},
                   delivery=dict(published_fixes=v, open_fixes=2*v, merged_fixes=3*v),
                   done_rolling_24h=v, job_age_known=v, oldest_unassigned_job_age_ms=v*60)
        return json.dumps(row).encode()+b'\\n'
tracemalloc.start()
result = summarize(Stream(), 10, 86400)
assert result['waiting'] == {'samples':4096, 'max':4595}
assert result['blocked_observations']['budget']['samples'] == 4096
print(tracemalloc.get_traced_memory()[1])
"""
        run = subprocess.run([sys.executable, "-B", "-c", code],
                             cwd=Path(__file__).parent, capture_output=True,
                             text=True, check=True)
        self.assertLess(int(run.stdout), 2 * 1024 * 1024)

    def test_invalid_window_rejected_before_stream_consumption(self):
        for interval, duration in ((60.0, 86400), (60, 10.5), (None, 10), (10, "60")):
            source = stream(good(0))
            with self.subTest(interval=interval, duration=duration):
                with self.assertRaisesRegex(ValueError, "invalid observation settings"):
                    summarize(source, interval, duration)
                self.assertEqual(source.tell(), 0)


    def test_empty_and_unknown_are_not_zero(self):
        result = summarize(stream(), 60, 86400)
        self.assertIsNone(result["successful_sample_fraction"])
        self.assertIsNone(result["observed_span_s"])
        self.assertIsNone(result["request_latency_ms"]["p95"])
        result = summarize(stream(good(0, waiting=True)), 60, 86400)
        self.assertEqual(result["waiting"], {"samples": 0, "max": None})
        self.assertIsNone(result["largest_inter_sample_gap_s"])

    def test_gaps_errors_and_percentiles(self):
        result = summarize(stream(good(0, request_ms=4, waiting=0),
                                  {"elapsed_s": 60, "status": "unavailable", "waiting": 999},
                                  good(240, request_ms=10, waiting=5)), 60, 86400)
        self.assertEqual(result["statuses"]["unavailable"], 1)
        self.assertAlmostEqual(result["successful_sample_fraction"], 2 / 3)
        self.assertEqual(result["observed_span_s"], 240)
        self.assertEqual(result["largest_inter_sample_gap_s"], 180)
        self.assertEqual(result["gaps_over_twice_interval"], 1)
        self.assertEqual(result["request_latency_ms"], {"samples": 2, "p50": 4, "p95": 10})
        self.assertEqual(result["waiting"], {"samples": 2, "max": 5})

    def test_split_latency_only_counts_coherent_successful_observations(self):
        result = summarize(stream(
            good(0, request_ms=90, pre_request_ms=50, http_exchange_ms=30),
            good(10, request_ms=20, pre_request_ms=5, http_exchange_ms=10),
            good(20, request_ms=10, pre_request_ms=5, http_exchange_ms=6),
            good(30, request_ms=10, pre_request_ms=True, http_exchange_ms=1),
            good(40, request_ms=10, http_exchange_ms=5),
            good(50, request_ms=10),
            {"elapsed_s": 60, "status": "unavailable", "request_ms": 10,
             "pre_request_ms": 3, "http_exchange_ms": 5},
        ), 10, 60)
        self.assertEqual(result["request_latency_ms"]["samples"], 6)
        self.assertEqual(result["pre_request_latency_ms"], {"samples": 2, "p50": 5, "p95": 50})
        self.assertEqual(result["http_exchange_latency_ms"], {"samples": 2, "p50": 10, "p95": 30})
        self.assertEqual(result["unknown_split_latency_samples"], 4)
        legacy = summarize(stream(good(0, request_ms=8)), 10, 60)
        self.assertEqual(legacy["request_latency_ms"]["samples"], 1)
        self.assertEqual(legacy["http_exchange_latency_ms"]["samples"], 0)
        self.assertIsNone(legacy["pre_request_latency_ms"]["p95"])
        self.assertEqual(legacy["unknown_split_latency_samples"], 1)

    def test_sequenced_latency_must_fit_observation_window(self):
        def row(index, start, end, total, **fields):
            return good(start, session_id="a" * 32, requested_duration_s=60,
                        requested_interval_s=10, sample_index=index,
                        completed_elapsed_s=end, terminal=end >= 60,
                        request_ms=total, **fields)

        result = summarize(stream(
            row(0, 0, 0.1, 90, pre_request_ms=50, http_exchange_ms=30),
            row(1, 10, 10.001, 2, pre_request_ms=1, http_exchange_ms=1),
            row(2, 20, 20.001, 2.01, pre_request_ms=1, http_exchange_ms=1.01),
            row(3, 30, 30.1, 5000, pre_request_ms=1000, http_exchange_ms=4000),
            row(4, 60, 60.1, None),
        ), 10, 60)
        self.assertEqual(result["statuses"]["ok"], 5)
        self.assertTrue(result["duration_reached"])
        self.assertEqual(result["request_latency_ms"], {"samples": 2, "p50": 2, "p95": 90})
        self.assertEqual(result["unknown_request_latency_samples"], 3)
        self.assertEqual(result["http_exchange_latency_ms"], {"samples": 2, "p50": 1, "p95": 30})
        self.assertEqual(result["unknown_split_latency_samples"], 3)
        legacy = summarize(stream(good(0, request_ms=5000)), 10, 60)
        self.assertEqual(legacy["request_latency_ms"]["samples"], 1)
        self.assertEqual(legacy["unknown_request_latency_samples"], 0)

    def test_impossible_queue_evidence_does_not_count_as_idle_or_blocked(self):
        fields = {"paused": False, "roles": {"fixer": "idle"}, "role_hold": {"fixer": False}}
        result = summarize(stream(
            good(0, **fields, waiting=99, eligible_observed=3, unassigned_observed=2,
                 blocked={"budget": 2}, job_age_known=1, oldest_unassigned_job_age_ms=100),
            good(10, **fields, eligible_observed=1, unassigned_observed=3,
                 blocked={"budget": 2, "paused": 2, "repository_quota": 3}),
            good(20, **fields, eligible_observed=2),
            good(30, **fields, unassigned_observed=0, blocked={"budget": 1})
        ), 10, 60)
        self.assertEqual(result["eligible_observed"], {"samples": 2, "max": 2})
        self.assertEqual(result["eligibility_and_pause_samples"], 2)
        self.assertEqual(result["unheld_idle_or_sleep_with_observed_eligible_queue"]["fixer"],
                         {"known_samples": 2, "matching_samples": 2})
        self.assertEqual(result["blocked_observations"]["budget"],
                         {"samples": 1, "min": 2, "max": 2})
        self.assertEqual(result["blocked_observations"]["paused"],
                         {"samples": 1, "min": 2, "max": 2})
        self.assertEqual(result["blocked_observations"]["repository_quota"]["samples"], 0)
        self.assertEqual(result["job_age_known"]["samples"], 0)
        self.assertEqual(result["waiting"]["max"], 99)

    def test_idle_uses_known_eligibility_pause_and_role(self):
        result = summarize(stream(good(0, eligible_observed=2, paused=False, roles={"fixer": "idle"}),
                                  good(60, eligible_observed=2, paused=True, roles={"fixer": "idle"}),
                                  good(120, eligible_observed=2, roles={"fixer": "idle"}),
                                  good(180, eligible_observed=0, paused=False, roles={"fixer": "sleep"}),
                                  good(240, eligible_observed=2, paused=False, roles={"fixer": "work"})), 60, 86400)
        self.assertEqual(result["idle_or_sleep_with_observed_eligible_queue"]["fixer"],
                         {"known_samples": 4, "matching_samples": 1})
        self.assertEqual(result["idle_or_sleep_with_observed_eligible_queue"]["scout"]["known_samples"], 0)

    def test_rejects_mixed_sessions_and_invalid_status(self):
        for items in ((good(5), good(5)), (good(5), good(0)),
                      ({"elapsed_s": 0, "status": "authentication_lost"}, good(60)),
                      ({"elapsed_s": 0, "status": ["ok"]},), (good(True),), (good(float("nan")),)):
            with self.subTest(items=items), self.assertRaises(ValueError):
                summarize(stream(*items), 60, 86400)

    def test_session_binding_and_duration_discrepancy(self):
        metadata = {"session_id": "a" * 32, "requested_duration_s": 60,
                    "requested_interval_s": 10}
        first = good(0, **metadata)
        last = good(60.25, **metadata)
        result = summarize(stream(first, last), 10, 60)
        self.assertTrue(result["session_bound"])
        self.assertEqual(result["end_overshoot_s"], 0.25)
        self.assertNotIn(metadata["session_id"], json.dumps(result))
        self.assertFalse(summarize(stream(good(0)), 10, 60)["session_bound"])
        for bad in (good(10), {**last, "session_id": "b" * 32},
                    {**last, "requested_duration_s": 120},
                    {**last, "requested_interval_s": True}):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                summarize(stream(first, bad), 10, 60)

    def test_duplicate_keys_are_rejected(self):
        raw = b'{"elapsed_s":0,"status":"ok","roles":{"fixer":"work","fixer":"idle"}}\n'
        with self.assertRaises(ValueError):
            summarize(io.BytesIO(raw), 10, 60)

    def test_aggregate_allowlisted_metrics_without_fabricating_zeros(self):
        result = summarize(stream(
            good(10, blocked={"budget": 0, "private": 999},
                 delivery={"merged_fixes": 5}, done_rolling_24h=9,
                 host_telemetry={"cpu_load_ratio_max": 1.5, "memory_free_ratio_min": 0.4,
                                 "fresh": 2, "cpu_samples": 2, "memory_samples": 1}),
            good(20, blocked={"budget": 3}, delivery={"merged_fixes": 4},
                 done_rolling_24h=7, host_telemetry={"memory_free_ratio_min": 2,
                                                    "cpu_load_ratio_max": True}),
            {"elapsed_s": 30, "status": "unavailable", "done_rolling_24h": 999},
            good(40, blocked={"budget": True}, host_telemetry={"fresh": 0})
        ), 10, 60)
        self.assertEqual(result["blocked_observations"]["budget"],
                         {"samples": 2, "min": 0, "max": 3})
        self.assertNotIn("private", result["blocked_observations"])
        self.assertEqual(result["delivery_observations"]["merged_fixes"],
                         {"samples": 2, "min": 4, "max": 5})
        self.assertEqual(result["delivery_observations"]["open_fixes"],
                         {"samples": 0, "min": None, "max": None})
        self.assertEqual(result["host_telemetry_observations"]["fresh"],
                         {"samples": 2, "min": 0, "max": 2})
        self.assertEqual(result["host_telemetry_observations"]["cpu_load_ratio_max"]["max"], 1.5)
        self.assertEqual(result["host_telemetry_observations"]["memory_free_ratio_min"],
                         {"samples": 1, "min": 0.4, "max": 0.4})
        self.assertEqual(result["done_rolling_24h"], {"samples": 2, "min": 7, "max": 9})
        self.assertEqual((result["start_gap_s"], result["end_gap_s"]), (10, 20))

    def test_host_metrics_reject_impossible_pairs_and_preserve_known_zero(self):
        rows = (
            {"fresh": 1, "cpu_samples": 2, "cpu_load_ratio_max": 99,
             "memory_samples": 0, "memory_free_ratio_min": 0.5},
            {"fresh": 0, "cpu_samples": 0, "memory_samples": 0},
            {"fresh": None, "cpu_samples": 0, "memory_samples": 0},
            {"fresh": 2, "cpu_samples": 1, "cpu_load_ratio_max": 0,
             "memory_samples": 1, "memory_free_ratio_min": 0},
            {"fresh": 1, "cpu_samples": True, "cpu_load_ratio_max": 1,
             "memory_samples": 1, "memory_free_ratio_min": 2},
            {"fresh": 3},
            {"fresh": 2, "cpu_samples": 1, "cpu_load_ratio_max": 1e10,
             "memory_samples": 1},
        )
        result = summarize(stream(*(good(i * 10, host_telemetry=row)
                                    for i, row in enumerate(rows))), 10, 60)
        hosts = result["host_telemetry_observations"]
        self.assertEqual(hosts["fresh"], {"samples": 6, "min": 0, "max": 3})
        for key in ("cpu_samples", "memory_samples"):
            self.assertEqual(hosts[key], {"samples": 2, "min": 0, "max": 1})
        for key in ("cpu_load_ratio_max", "memory_free_ratio_min"):
            self.assertEqual(hosts[key], {"samples": 1, "min": 0, "max": 0})

    def test_version_age_and_manual_hold_observations(self):
        fields = {"paused": False, "eligible_observed": 2, "roles": {"fixer": "idle"},
                  "unassigned_observed": 3}
        result = summarize(stream(
            good(0, **fields, role_hold={"fixer": True}, daemon_version="0.10.16",
                 job_age_known=2, oldest_unassigned_job_age_ms=100),
            good(10, **fields, role_hold={"fixer": False}, daemon_version="0.10.17",
                 job_age_known=3, oldest_unassigned_job_age_ms=200),
            good(20, **fields, daemon_version="private", job_age_known=4, oldest_unassigned_job_age_ms=999),
            good(30, **fields, role_hold={"fixer": "false"}, job_age_known=0),
            good(40, **fields, job_age_known=0, oldest_unassigned_job_age_ms=999)
        ), 10, 60)
        self.assertEqual(result["daemon_versions"], {"0.10.16": 1, "0.10.17": 1})
        self.assertEqual(result["daemon_version_unknown_samples"], 3)
        self.assertEqual(result["job_age_known"], {"samples": 3, "min": 0, "max": 3})
        self.assertEqual(result["oldest_unassigned_job_age_ms"], {"samples": 2, "min": 100, "max": 200})
        self.assertEqual(result["unheld_idle_or_sleep_with_observed_eligible_queue"]["fixer"],
                         {"known_samples": 2, "matching_samples": 1})
        self.assertNotIn("private", json.dumps(result))

    def test_gh_deltas_do_not_bridge_failures_or_counter_resets(self):
        def counters(n, generation="a" * 32):
            return {"generation": generation, "attempts": n, "api_attempts": n,
                    "paginated_api_attempts": 0, "completed": n, "spawned": n, "failed": 0}
        result = summarize(stream(
            good(0, gh_cli=counters(10)), good(10, gh_cli=counters(13)),
            {"elapsed_s": 20, "status": "unavailable"}, good(30, gh_cli=counters(20)),
            good(40, gh_cli=counters(1, "b" * 32)), good(50, gh_cli=counters(4, "b" * 32)),
            good(60, gh_cli=counters(2, "b" * 32))
        ), 10, 60)["gh_cli_observed_intervals"]
        self.assertEqual(result["valid_samples"], 6)
        self.assertEqual(result["comparable_intervals"], 2)
        self.assertEqual(result["discontinuities"], 2)
        self.assertEqual(result["observed_delta"]["attempts"], 6)
        self.assertEqual(result["observed_delta"]["paginated_api_attempts"], 0)
        self.assertNotIn("a" * 32, json.dumps(result))
        self.assertIsNone(summarize(stream(good(0, gh_cli=counters(1))), 10, 60)
                          ["gh_cli_observed_intervals"]["observed_delta"])

    def test_gh_impossible_interval_is_not_aggregated(self):
        before = {"generation": "a" * 32, "attempts": 10, "api_attempts": 5,
                  "paginated_api_attempts": 2, "completed": 6, "spawned": 5, "failed": 1}
        impossible = {**before, "api_attempts": 6}
        after = {**impossible, "completed": 8, "spawned": 7}
        result = summarize(stream(good(0, gh_cli=before), good(10, gh_cli=impossible),
                                  good(20, gh_cli=after)), 10, 60)["gh_cli_observed_intervals"]
        self.assertEqual(result["valid_samples"], 3)
        self.assertEqual(result["discontinuities"], 1)
        self.assertEqual(result["comparable_intervals"], 1)
        self.assertEqual(result["observed_delta"]["api_attempts"], 0)
        self.assertEqual(result["observed_delta"]["completed"], 2)

    def test_impossible_spawn_interval_does_not_authorize_pagination_delta(self):
        before = {"generation": "a" * 32, "attempts": 10, "api_attempts": 5,
                  "paginated_api_attempts": 3, "completed": 6, "spawned": 5, "failed": 3}
        impossible = {**before, "completed": 8}
        after = {**impossible, "completed": 9, "spawned": 6}
        pages = {"parsed_streams": 1, "parsed_page_documents": 2, "rejected_streams": 0}
        later_pages = {**pages, "parsed_streams": 2, "parsed_page_documents": 4}
        result = summarize(stream(
            good(0, gh_cli=before, gh_pagination=pages),
            good(10, gh_cli=impossible, gh_pagination=later_pages),
            good(20, gh_cli=after, gh_pagination=later_pages)
        ), 10, 60)
        cli = result["gh_cli_observed_intervals"]
        self.assertEqual(cli["valid_samples"], 3)
        self.assertEqual(cli["comparable_intervals"], 1)
        self.assertEqual(cli["discontinuities"], 1)
        self.assertEqual(cli["observed_delta"]["completed"], 1)
        pagination = result["gh_pagination_observations"]
        self.assertEqual(pagination["comparable_intervals"], 1)
        self.assertEqual(pagination["discontinuities"], 1)
        self.assertEqual(pagination["observed_delta"]["parsed_page_documents"], 0)

    def test_sequence_and_successful_coverage_are_independent(self):
        def row(index, start, end, status="ok", terminal=False, generation="a" * 32):
            counters = {"generation": generation, **dict.fromkeys(
                ("attempts", "api_attempts", "paginated_api_attempts", "completed", "spawned", "failed"), 0)}
            return {"session_id": "c" * 32, "requested_duration_s": 60,
                    "requested_interval_s": 10, "sample_index": index,
                    "elapsed_s": start, "completed_elapsed_s": end,
                    "status": status, "terminal": terminal, "gh_cli": counters}
        first = row(0, 0, 1)
        failed = row(1, 10, 11, "unavailable")
        last = row(2, 60, 61, terminal=True, generation="b" * 32)
        result = summarize(stream(first, failed, last), 10, 60)
        self.assertTrue(result["duration_reached"])
        self.assertTrue(result["sequence_bound"])
        self.assertEqual(result["completion_overshoot_s"], 1)
        self.assertEqual(result["end_overshoot_s"], 0)
        self.assertEqual(result["successful_observation_coverage"]["span_s"], 60)
        self.assertEqual(result["successful_observation_coverage"]["largest_gap_s"], 60)
        self.assertEqual(result["successful_observation_coverage"]["gaps_over_twice_interval"], 1)
        self.assertEqual(result["daemon_generation_observations"],
                         {"known_samples": 2, "unknown_successful_samples": 0,
                          "distinct": 2, "observed_changes": 1})
        self.assertNotIn("b" * 32, json.dumps(result))
        self.assertFalse(summarize(stream(first, failed), 10, 60)["duration_reached"])
        self.assertIsNone(summarize(stream(good(0)), 10, 60)["duration_reached"])
        for bad in ({**failed, "sample_index": 2}, {**failed, "terminal": True},
                    {**failed, "completed_elapsed_s": 9}, {**failed, "elapsed_s": 0.5},
                    {**failed, "terminal": "false"},
                    {**failed, "terminal": 11, "completed_elapsed_s": False}):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                summarize(stream(first, bad), 10, 60)
        with self.assertRaises(ValueError):
            summarize(stream(first, failed, last, row(3, 70, 71, terminal=True)), 10, 60)
        auth = row(1, 10, 11, "authentication_lost", terminal=True)
        self.assertFalse(summarize(stream(first, auth), 10, 60)["duration_reached"])

    def test_failed_attempts_do_not_prove_successful_coverage(self):
        result = summarize(stream({"elapsed_s": 0, "status": "unavailable"},
                                  {"elapsed_s": 60, "status": "http_error"}), 60, 60)
        self.assertEqual(result["observed_span_s"], 60)
        self.assertIsNone(result["successful_observation_coverage"]["span_s"])
        self.assertIsNone(result["daemon_generation_observations"]["distinct"])

    def test_source_clock_does_not_confuse_http_success_with_freshness(self):
        result = summarize(stream(
            good(0, source_time_ms=100000, observed_epoch_ms=100010),
            good(10, source_time_ms=100000, observed_epoch_ms=131000),
            {"elapsed_s": 20, "status": "unavailable",
             "source_time_ms": 90000, "observed_epoch_ms": 140000},
            good(30, source_time_ms=90000, observed_epoch_ms=150000),
            good(40)
        ), 10, 60)
        clock = result["source_clock_observations"]
        self.assertEqual(result["statuses"]["ok"], 4)
        self.assertEqual(clock["source_timestamp_samples"], 3)
        self.assertEqual(clock["unknown_source_timestamp_samples"], 1)
        self.assertEqual(clock["adjacent_comparable_pairs"], 1)
        self.assertEqual(clock["repeated_source_timestamp_pairs"], 1)
        self.assertEqual(clock["regressed_source_timestamp_pairs"], 0)
        self.assertEqual(clock["age_over_threshold_samples"], 2)
        self.assertNotIn("source_time_ms", json.dumps(result))

    def test_peer_evidence_is_consumed_from_sequenced_rows(self):
        reference = {"configured_source_commit": "a" * 40, "configured_binary_sha256": "b" * 64}
        def row(index, start, end, status, terminal=False, **fields):
            return {"session_id": "c" * 32, "requested_duration_s": 60,
                    "requested_interval_s": 10, "sample_index": index,
                    "elapsed_s": start, "completed_elapsed_s": end,
                    "status": status, "terminal": terminal, **fields}
        first = row(0, 0, 1, "ok", peer_evidence="accepted_socket_before_request", **reference)
        failed = row(1, 10, 11, "unavailable", **reference)
        last = row(2, 60, 61, "ok", terminal=True, peer_evidence="accepted_socket_before_request", **reference)
        result = summarize(stream(first, failed, last), 10, 60,
                           expected_commit="a" * 40, expected_digest="b" * 64)
        evidence = result["peer_evidence_observations"]
        self.assertEqual(evidence["accepted_socket_before_request_samples"], 2)
        self.assertTrue(evidence["configured_reference_matches_expected"])
        self.assertFalse(evidence["offline_authenticity_verified"])
        self.assertNotIn("a" * 40, json.dumps(result))
        self.assertNotIn("b" * 64, json.dumps(result))
        with self.assertRaises(ValueError):
            summarize(stream(first, {**failed, "configured_binary_sha256": "d" * 64}, last), 10, 60)
        with self.assertRaises(ValueError):
            summarize(stream(first, failed, last), 10, 60,
                      expected_commit="d" * 40, expected_digest="b" * 64)
        legacy = summarize(stream(good(0)), 10, 60)["peer_evidence_observations"]
        self.assertEqual(legacy["legacy_unknown_successful_samples"], 1)
        self.assertEqual(legacy["accepted_socket_before_request_samples"], 0)
        explicit = row(0, 0, 1, "ok", peer_evidence="unverified")
        self.assertEqual(summarize(stream(explicit), 10, 60)["peer_evidence_observations"]
                         ["explicit_unverified_successful_samples"], 1)

    def test_pagination_summary_consumes_projected_observations(self):
        from operational_sample import project
        def row(at, streams, documents, generation="a" * 32):
            cli = {"generation": generation, "attempts": 20, "api_attempts": 20,
                   "paginated_api_attempts": 20, "completed": 20, "spawned": 20, "failed": 0}
            cli["pagination"] = {"parsed_streams": streams,
                                 "parsed_page_documents": documents, "rejected_streams": 0}
            metrics = project({"t": 123, "ops": {"gh_cli": cli}})
            return good(at, **metrics)
        result = summarize(stream(row(0, 1, 3), row(10, 2, 7),
                                  {"elapsed_s": 20, "status": "unavailable"},
                                  row(30, 5, 15), row(40, 1, 2, "b" * 32),
                                  row(50, 2, 5, "b" * 32), good(60)), 10, 60)
        evidence = result["gh_pagination_observations"]
        self.assertEqual(evidence["valid_samples"], 5)
        self.assertEqual(evidence["unknown_successful_samples"], 1)
        self.assertEqual(evidence["comparable_intervals"], 2)
        self.assertEqual(evidence["discontinuities"], 1)
        self.assertEqual(evidence["observed_delta"], {"parsed_streams": 2,
                         "parsed_page_documents": 7, "rejected_streams": 0})
        self.assertFalse(evidence["counts_http_requests"])

    def test_limits_and_no_raw_payload(self):
        with patch("operational_summary.MAX_ROWS", 1), self.assertRaises(ValueError):
            summarize(stream(good(0), good(60)), 60, 86400)
        with patch("operational_summary.MAX_LINE", 5), self.assertRaises(ValueError):
            summarize(stream(good(0)), 60, 86400)
        result = summarize(stream(good(0, private="secret-token", request_ms=float("inf"))), 60, 86400)
        self.assertNotIn("secret-token", json.dumps(result))
        self.assertIsNone(result["request_latency_ms"]["p95"])


if __name__ == "__main__":
    unittest.main()
