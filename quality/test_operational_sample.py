import json
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest.mock import patch

from operational_sample import AuthenticationLost, collect, main, project, sample


class SampleTests(unittest.TestCase):
    def test_collect_validates_target_before_session_setup(self):
        for port, token, peer, unverified in (
                (0, "fixture", None, True), (1, "", None, True),
                (1, "fixture", object(), False), (1, "fixture", None, False)):
            with (self.subTest(port=port, peer_type=type(peer)),
                  patch("operational_sample.uuid.uuid4") as session,
                  patch("operational_sample.sample") as read):
                with self.assertRaises(ValueError):
                    collect(port, token, 20, 10, peer=peer, allow_unverified=unverified)
                session.assert_not_called()
                read.assert_not_called()


    def test_projection_is_allowlisted_and_unknown_not_zero(self):
        state = {"t": 123, "ops": {"waiting": 0, "paused": False,
            "queue_diagnostics": {"eligible_total": True, "blocked_counts": {"retry_cooldown": 2, "private": 9}}},
            "w": {"fixer": {"st": "idle", "say": "secret"}, "private": {"st": "work"}},
            "delivery": {"merged_fixes": 0}, "done24": 4, "secret": "private"}
        observed = project(state)
        self.assertEqual(observed["waiting"], 0)
        self.assertIsNone(observed["eligible_observed"])
        self.assertEqual(observed["blocked"], {"retry_cooldown": 2})
        self.assertEqual(observed["roles"]["fixer"], "idle")
        self.assertIsNone(observed["roles"]["scout"])
        self.assertEqual(observed["delivery"]["merged_fixes"], 0)
        self.assertIsNone(observed["delivery"]["open_fixes"])
        self.assertNotIn("secret", json.dumps(observed))
        self.assertNotIn("private", json.dumps(observed))
        self.assertIsNone(project({"t": 123, "ops": {}})["waiting"])

    def test_host_metrics_exclude_stale_invalid_and_identifiers(self):
        state = {"t": 200_000, "ops": {}, "hst": {
            "secret-host": {"t": 199_000, "cpu": 8, "load": 4, "mem": [16, 8]},
            "old": {"t": 1, "cpu": 8, "load": 100, "mem": [16, 0]},
            "invalid": {"t": 199_000, "cpu": True, "load": 9, "mem": [16, 20]},
            "future": {"t": 200_001, "cpu": 8, "load": 99, "mem": [16, 0]},
        }}
        observed = project(state)
        self.assertEqual(observed["host_telemetry"], {"fresh": 2, "cpu_load_ratio_max": 0.5,
            "memory_free_ratio_min": 0.5, "cpu_samples": 1, "memory_samples": 1})
        self.assertNotIn("secret-host", json.dumps(observed))
        for inventory in ({}, {"hst": None}, {"hst": []}):
            unknown = project({"t": 1, "ops": {}, **inventory})["host_telemetry"]
            self.assertEqual(unknown, dict.fromkeys((
                "fresh", "cpu_load_ratio_max", "memory_free_ratio_min",
                "cpu_samples", "memory_samples")))
        empty = project({"t": 1, "ops": {}, "hst": {}})["host_telemetry"]
        self.assertEqual(empty, {"fresh": 0, "cpu_load_ratio_max": None,
                                 "memory_free_ratio_min": None,
                                 "cpu_samples": 0, "memory_samples": 0})

    def test_host_metrics_streaming_mixed_large_inventory(self):
        templates = (
            {"t": 1, "cpu": 8, "load": 800, "mem": [16, 0]},
            {"t": 199_000, "cpu": 8, "load": 16, "mem": [16, 8]},
            {"t": 199_000, "cpu": 8, "load": 0, "mem": [16, 17]},
            {"t": 199_000, "cpu": True, "load": 99, "mem": [16, 0]},
        )
        hosts = {str(i): templates[i % 4] for i in range(10_000)}
        expected = {"fresh": 7500, "cpu_load_ratio_max": 2.0,
                    "memory_free_ratio_min": 0.0, "cpu_samples": 5000,
                    "memory_samples": 5000}
        for inventory in (hosts, dict(reversed(list(hosts.items())))):
            state = {"t": 200_000, "ops": {}, "hst": inventory}
            self.assertEqual(project(state)["host_telemetry"], expected)

    def test_streaming_host_extrema_preserve_first_tied_zero(self):
        # max/min on the old lists retained the first value even when
        # numerically equal zeros had different signs.
        from math import copysign
        for sign in (-1.0, 1.0):
            with self.subTest(sign=sign):
                hosts = {
                    "first": {"t": 100, "cpu": 4, "load": copysign(0.0, sign),
                              "mem": [16, copysign(0.0, sign)]},
                    "second": {"t": 100, "cpu": 8, "load": copysign(0.0, -sign),
                               "mem": [32, copysign(0.0, -sign)]},
                }
                result = project({"t": 100, "ops": {}, "hst": hosts})["host_telemetry"]
                self.assertEqual(result["cpu_samples"], 2)
                self.assertEqual(result["memory_samples"], 2)
                self.assertEqual(copysign(1, result["cpu_load_ratio_max"]), sign)
                self.assertEqual(copysign(1, result["memory_free_ratio_min"]), sign)

    def test_queue_projection_rejects_contradictory_counts(self):
        def observe(eligible, unassigned, blocked):
            return project({"t": 123, "ops": {"waiting": 99, "queue_diagnostics": {
                "eligible_total": eligible, "unassigned_total": unassigned,
                "blocked_counts": blocked, "job_age_known": 1,
                "oldest_unassigned_job_age_ms": 50}}})

        invalid = observe(3, 2, {"budget": 1})
        self.assertIsNone(invalid["eligible_observed"])
        self.assertIsNone(invalid["unassigned_observed"])
        self.assertIsNone(invalid["job_age_known"])
        self.assertEqual(invalid["blocked"], {})
        self.assertEqual(invalid["waiting"], 99)

        valid = observe(1, 3, {"budget": 2, "paused": 2, "repository_quota": 3,
                               "private": 100, "retry_cooldown": True})
        self.assertEqual(valid["eligible_observed"], 1)
        self.assertEqual(valid["unassigned_observed"], 3)
        self.assertEqual(valid["blocked"], {"budget": 2, "paused": 2,
                         "repository_quota": None, "retry_cooldown": None})
        self.assertEqual(observe(2, None, {"budget": 7})["eligible_observed"], 2)
        self.assertEqual(observe(None, 0, {"budget": 1})["blocked"], {"budget": None})

    def test_age_projection_preserves_only_coherent_pairs(self):
        for known, oldest, unassigned, expected in (
                (2, 50, 3, (2, 50)), (0, None, 0, (0, None)), (1, 0, 1, (1, 0)),
                (4, 50, 3, (None, None)), (0, 0, 3, (None, None)),
                (0, -1, 3, (None, None)), (1, None, 3, (None, None)),
                (1, False, 3, (None, None)), (True, 50, 3, (None, None)),
                (None, 50, 3, (None, None)), (1, 50, None, (None, None)),
                (1, -1, 3, (None, None))):
            with self.subTest(known=known, oldest=oldest, unassigned=unassigned):
                observed = project({"t": 123, "ops": {"queue_diagnostics": {
                    "unassigned_total": unassigned, "job_age_known": known,
                    "oldest_unassigned_job_age_ms": oldest}}})
                self.assertEqual((observed["job_age_known"],
                                  observed["oldest_unassigned_job_age_ms"]), expected)
                self.assertEqual(observed["unassigned_observed"], unassigned)

    def test_roles_projection_retains_independent_observations(self):
        observed = project({"t": 123, "ops": {}, "w": {
            "scout": [], "fixer": {"st": "work", "hold": True},
            "hunter": {"st": "invalid", "hold": False},
            "reviewer": {"st": "sleep", "hold": 1},
            "private": {"st": "work", "hold": True}}})
        self.assertEqual(observed["roles"]["fixer"], "work")
        self.assertIs(observed["role_hold"]["fixer"], True)
        self.assertIsNone(observed["roles"]["hunter"])
        self.assertIs(observed["role_hold"]["hunter"], False)
        self.assertEqual(observed["roles"]["reviewer"], "sleep")
        self.assertIsNone(observed["role_hold"]["reviewer"])
        self.assertIsNone(observed["roles"]["scout"])
        self.assertIsNone(observed["role_hold"]["scout"])
        self.assertNotIn("private", observed["roles"])
        self.assertNotIn("private", observed["role_hold"])

    def test_version_age_and_hold_projection(self):
        state = {"t": 123, "v": "0.10.16", "ops": {"queue_diagnostics": {
            "unassigned_total": 3, "job_age_known": 2, "oldest_unassigned_job_age_ms": 50}},
            "w": {"fixer": {"st": "idle", "hold": True}, "hunter": {"hold": "false"}}}
        observed = project(state)
        self.assertEqual(observed["daemon_version"], "0.10.16")
        self.assertEqual(observed["oldest_unassigned_job_age_ms"], 50)
        self.assertEqual(observed["job_age_known"], 2)
        self.assertIs(observed["role_hold"]["fixer"], True)
        self.assertIsNone(observed["role_hold"]["hunter"])
        self.assertIsNone(project({"t": 123, "v": "private-token", "ops": {}})["daemon_version"])

    def test_gh_wrapper_counters_validate_generation_and_relationships(self):
        base = {"generation": "1" * 32, "attempts": 5, "api_attempts": 3,
                "paginated_api_attempts": 2, "completed": 4, "spawned": 3, "failed": 1}
        def observe(value):
            return project({"t": 123, "ops": {"gh_cli": value}})["gh_cli"]
        self.assertEqual(observe({**base, "endpoint": "secret"}), base)
        for bad in ({"generation": "secret"}, {"attempts": True}, {"attempts": 2**64},
                    {"completed": 6}, {"paginated_api_attempts": 4}, {"failed": 5}):
            self.assertIsNone(observe({**base, **bad}))
        self.assertIsNone(observe(None))

    def test_unspawned_success_cannot_authorize_cli_or_pagination_evidence(self):
        cli = {"generation": "1" * 32, "attempts": 6, "api_attempts": 5,
               "paginated_api_attempts": 4, "completed": 5, "spawned": 3, "failed": 1,
               "pagination": {"parsed_streams": 1, "parsed_page_documents": 2,
                              "rejected_streams": 0}}
        state = {"t": 123, "ops": {"gh_cli": cli}}
        self.assertIsNone(project(state)["gh_cli"])
        self.assertIsNone(project(state)["gh_pagination"])
        cli["failed"] = 2
        observed = project(state)
        self.assertEqual(observed["gh_cli"]["failed"], 2)
        self.assertEqual(observed["gh_pagination"], cli["pagination"])

    def test_pagination_projection_keeps_only_validated_counters(self):
        cli = {"generation": "1" * 32, "attempts": 6, "api_attempts": 5,
               "paginated_api_attempts": 4, "completed": 5, "spawned": 5, "failed": 1}
        pages = {"parsed_streams": 2, "parsed_page_documents": 7, "rejected_streams": 1}
        def observe(value):
            return project({"t": 123, "ops": {"gh_cli": value}})
        result = observe({**cli, "pagination": {**pages, "url": "private-token"}})
        self.assertEqual(result["gh_cli"], cli)
        self.assertEqual(result["gh_pagination"], pages)
        self.assertNotIn("private-token", json.dumps(result))
        self.assertIsNone(observe(cli)["gh_pagination"])
        self.assertIsNone(observe({**cli, "pagination": {**pages, "parsed_page_documents": 1}})
                          ["gh_pagination"])
        self.assertIsNone(observe({**cli, "generation": "invalid", "pagination": pages})
                          ["gh_pagination"])

    def test_invalid_envelope(self):
        for value in (None, [], {}, {"t": True, "ops": {}}, {"t": 1, "ops": []}):
            with self.subTest(value=value), self.assertRaises(ValueError):
                project(value)

    def serve(self, status, payload, content_length=None, drip=False, headers=()):
        requests = []
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                requests.append((self.path, self.headers.get("Cookie")))
                self.send_response(status)
                self.send_header("Location", "http://example.invalid/never")
                if content_length is not None:
                    self.send_header("Content-Length", str(content_length))
                for name, value in headers:
                    self.send_header(name, value)
                self.end_headers()
                try:
                    if drip:
                        for byte in payload:
                            time.sleep(0.03)
                            self.wfile.write(bytes([byte]))
                            self.wfile.flush()
                    else:
                        self.wfile.write(payload)
                except OSError:
                    pass  # The collector may enforce its total deadline.
            def log_message(self, *_):
                pass
        server = HTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        return server.server_port, requests

    def test_cli_writes_sequenced_terminal_observation(self):
        import contextlib
        import io
        import sys

        out = io.StringIO()
        with (patch.object(sys, "argv", ["sampler", "--allow-unverified-peer", "--port", "1",
                                         "--duration-seconds", "10", "--interval-seconds", "10"]),
              patch("operational_sample.sys.stdin.isatty", return_value=True),
              patch("operational_sample.getpass.getpass", return_value="fixture"),
              patch("operational_sample.sample", return_value={"status": "ok"}),
              patch("operational_sample.time.monotonic", side_effect=[100, 100, 110]),
              contextlib.redirect_stdout(out)):
            self.assertEqual(main(), 0)
        row = json.loads(out.getvalue())
        self.assertEqual(row["sample_index"], 0)
        self.assertEqual(row["elapsed_s"], 0)
        self.assertEqual(row["completed_elapsed_s"], 10)
        self.assertIs(row["terminal"], True)
        self.assertNotIn("fixture", out.getvalue())
        # Exercise the actual serialized collector output, not a separately
        # maintained hand-written row, through the offline consumer.
        from operational_summary import summarize
        summary = summarize(io.BytesIO(out.getvalue().encode()), 10, 10)
        self.assertTrue(summary["sequence_bound"])
        self.assertTrue(summary["duration_reached"])
        self.assertEqual(summary["successful_observation_coverage"]["span_s"], 0)
        self.assertEqual(summary["last_completed_elapsed_s"], 10)

    def test_collection_rejects_invalid_windows_before_sampling(self):
        import io

        for duration, interval in (
                (9, 10), (86401, 10), (10, 9), (10, 3601), (True, 10), (10, 10.0)):
            with self.subTest(duration=duration, interval=interval):
                output = io.StringIO()
                with (patch("operational_sample.sample") as sampler,
                      patch("operational_sample.time.monotonic") as clock,
                      self.assertRaisesRegex(ValueError, "duration.*interval")):
                    collect(1, "fixture", duration, interval, peer=None,
                            allow_unverified=True, output=output)
                sampler.assert_not_called()
                clock.assert_not_called()
                self.assertEqual(output.getvalue(), "")

    def test_collection_keeps_start_to_start_cadence(self):
        import contextlib
        import io

        class Clock:
            now = 100.0

        clock = Clock()
        monotonic_calls = 0
        starts = []

        def monotonic():
            nonlocal monotonic_calls
            monotonic_calls += 1
            if monotonic_calls == 2:
                clock.now += 0.5
            return clock.now

        def observe(*_args, **_kwargs):
            starts.append(clock.now)
            clock.now += 2
            return {"status": "ok"}

        out = io.StringIO()
        with (patch("operational_sample.time.monotonic", side_effect=monotonic),
              patch("operational_sample.time.sleep",
                    side_effect=lambda delay: setattr(clock, "now", clock.now + delay)),
              patch("operational_sample.sample", side_effect=observe),
              contextlib.redirect_stdout(out)):
            self.assertEqual(collect(1, "fixture", 20, 10, peer=None,
                                     allow_unverified=True, output=out), 0)

        self.assertEqual(starts, [100.5, 110.5, 120.5])
        rows = [json.loads(line) for line in out.getvalue().splitlines()]
        self.assertEqual([row["sample_index"] for row in rows], [0, 1, 2])
        self.assertEqual([row["elapsed_s"] for row in rows], [0.5, 10.5, 20.5])
        self.assertEqual([row["completed_elapsed_s"] for row in rows], [2.5, 12.5, 22.5])
        self.assertIs(rows[-1]["terminal"], True)

    def test_overrun_resumes_without_catch_up_burst(self):
        import io

        class Clock:
            now = 100.0

        clock = Clock()
        starts = []

        def slow_observation(*_args, **_kwargs):
            starts.append(clock.now)
            clock.now += 12
            return {"status": "ok"}

        with (patch("operational_sample.time.monotonic", side_effect=lambda: clock.now),
              patch("operational_sample.time.sleep",
                    side_effect=lambda delay: setattr(clock, "now", clock.now + delay)),
              patch("operational_sample.sample", side_effect=slow_observation)):
            self.assertEqual(collect(1, "fixture", 30, 10, peer=None,
                                     allow_unverified=True, output=io.StringIO()), 0)

        self.assertEqual(starts, [100.0, 112.0, 124.0])

    def test_collection_cadence_accounts_for_output_write_time(self):
        import io

        class Clock:
            now = 100.0

        class SlowOutput(io.StringIO):
            def __init__(self, clock):
                super().__init__()
                self.clock = clock

            def write(self, value):
                written = super().write(value)
                self.clock.now += 1
                return written

        clock = Clock()
        starts = []

        def observe(*_args, **_kwargs):
            starts.append(clock.now)
            clock.now += 2
            return {"status": "ok"}

        out = SlowOutput(clock)
        with (patch("operational_sample.time.monotonic", side_effect=lambda: clock.now),
              patch("operational_sample.time.sleep",
                    side_effect=lambda delay: setattr(clock, "now", clock.now + delay)),
              patch("operational_sample.sample", side_effect=observe)):
            self.assertEqual(collect(1, "fixture", 25, 10, peer=None,
                                     allow_unverified=True, output=out), 0)

        rows = [json.loads(line) for line in out.getvalue().splitlines()]
        self.assertEqual(starts, [100.0, 110.0, 120.0, 125.0])
        self.assertEqual([row["sample_index"] for row in rows], [0, 1, 2, 3])
        self.assertEqual([row["completed_elapsed_s"] for row in rows], [2, 12, 22, 27])
        self.assertIs(rows[-1]["terminal"], True)

    def test_real_loopback_get(self):
        port, requests = self.serve(200, b'{"t":123,"ops":{"waiting":4}}')
        result = sample(port, "fixture-token", allow_unverified=True)
        self.assertEqual(result["status"], "ok")
        self.assertEqual(result["waiting"], 4)
        self.assertEqual(result["peer_evidence"], "unverified")
        self.assertGreaterEqual(result["request_ms"], 0)
        self.assertGreaterEqual(result["pre_request_ms"], 0)
        self.assertGreaterEqual(result["http_exchange_ms"], 0)
        self.assertLessEqual(result["pre_request_ms"] + result["http_exchange_ms"],
                             result["request_ms"] + 0.002)
        self.assertEqual(requests, [("/api/state", "ao=fixture-token")])
        self.assertNotIn("fixture-token", json.dumps(result))

    def test_split_latency_uses_distinct_measurement_boundaries(self):
        port, requests = self.serve(200, b'{"t":123,"ops":{"waiting":4}}')
        start = time.monotonic()
        # The real socket and watchdog retain their real clock; only the
        # sampler's measurements are deterministic in this fixture.
        with patch("operational_sample.time", wraps=time) as clock:
            clock.monotonic.side_effect = [start, start + 0.05, start + 0.08, start + 0.09]
            result = sample(port, "fixture-token", allow_unverified=True)
        self.assertEqual(result["status"], "ok")
        self.assertEqual(result["request_ms"], 90)
        self.assertEqual(result["pre_request_ms"], 50)
        self.assertEqual(result["http_exchange_ms"], 30)
        self.assertEqual(requests, [("/api/state", "ao=fixture-token")])

    def test_truncated_and_ambiguous_responses_are_unavailable(self):
        payload = b'{"t":123,"ops":{"waiting":4}}'
        port, _ = self.serve(200, payload, len(payload) + 10)
        self.assertEqual(sample(port, "fixture-token", allow_unverified=True), {"status": "unavailable"})
        port, _ = self.serve(200, payload, len(payload))
        self.assertEqual(sample(port, "fixture-token", allow_unverified=True)["waiting"], 4)
        port, _ = self.serve(200, b'{"t":123,"ops":{"waiting":4,"waiting":0}}')
        self.assertEqual(sample(port, "fixture-token", allow_unverified=True), {"status": "unavailable"})

    def test_declared_size_limit_before_body_read(self):
        payload = b'{"t":123,"ops":{"waiting":4}}'
        with patch("operational_sample.MAX_BYTES", len(payload)):
            port, _ = self.serve(200, payload, len(payload))
            self.assertEqual(sample(port, "fixture-token", allow_unverified=True)["waiting"], 4)
            port, _ = self.serve(200, payload, len(payload) + 1)
            with patch("http.client.HTTPResponse.read", return_value=payload) as read:
                result = sample(port, "fixture-token", allow_unverified=True)
                read.assert_not_called()
                self.assertEqual(result, {"status": "response_too_large"})

    def test_http_framing_rejects_ambiguous_or_invalid_headers(self):
        payload = b'{"t":123,"ops":{"waiting":4}}'
        length = str(len(payload))
        chunked = ("%x\r\n" % len(payload)).encode() + payload + b"\r\n0\r\n\r\n"
        for headers, body in (
            ((("Content-Length", length), ("Content-Length", "1")), payload),
            ((("Content-Length", length), ("Content-Length", length)), payload),
            ((("Content-Length", "invalid"),), payload),
            ((("Content-Length", "+" + length),), payload),
            ((("Transfer-Encoding", "gzip"),), payload),
            ((("Transfer-Encoding", "chunked "),), payload),
            ((("Content-Length", length), ("Transfer-Encoding", "chunked")), chunked),
            ((("Transfer-Encoding", "chunked"), ("Transfer-Encoding", "chunked")), chunked),
        ):
            with self.subTest(headers=headers):
                port, _ = self.serve(200, body, headers=headers)
                self.assertEqual(sample(port, "fixture-token", allow_unverified=True), {"status": "unavailable"})
        for headers, body in (
            ((("Content-Length", length),), payload),
            ((("Transfer-Encoding", "chunked"),), chunked),
            ((), payload),
        ):
            with self.subTest(headers=headers):
                port, _ = self.serve(200, body, headers=headers)
                self.assertEqual(sample(port, "fixture-token", allow_unverified=True)["waiting"], 4)

    def test_total_deadline_does_not_accept_partial_or_late_payload(self):
        payload = b'{"t":123,"ops":{"waiting":4}}'
        port, requests = self.serve(200, payload, len(payload), drip=True)
        with patch("operational_sample.REQUEST_TIMEOUT", 0.3):
            self.assertEqual(sample(port, "fixture-token", allow_unverified=True), {"status": "unavailable"})
        self.assertEqual(requests, [("/api/state", "ao=fixture-token")])

    def test_redirect_is_not_followed(self):
        port, requests = self.serve(302, b"redirect")
        with self.assertRaises(AuthenticationLost):
            sample(port, "fixture-token", allow_unverified=True)
        self.assertEqual(len(requests), 1)

    def test_sample_rejects_wrong_port_and_token_types_before_io(self):
        invalid_targets = (
            (True, "fixture-token"),
            (1.5, "fixture-token"),
            ("1", "fixture-token"),
            (0, "fixture-token"),
            (65536, "fixture-token"),
            (1, None),
            (1, 123),
            (1, b"fixture-token"),
        )
        for port, token in invalid_targets:
            with self.subTest(port=port, token=token):
                with (patch("operational_sample.time.monotonic") as clock,
                      patch("operational_sample.http.client.HTTPConnection") as connection,
                      self.assertRaisesRegex(ValueError, "invalid port or session token")):
                    sample(port, token, allow_unverified=True)
                clock.assert_not_called()
                connection.assert_not_called()

    def test_errors_are_not_zero_or_raw(self):
        for status, payload, expected in ((503, b"secret", "http_error"), (200, b"secret", "unavailable")):
            port, _ = self.serve(status, payload)
            result = sample(port, "fixture-token", allow_unverified=True)
            self.assertEqual(result["status"], expected)
            self.assertNotIn("waiting", result)
            self.assertNotIn("secret", json.dumps(result))
        port, _ = self.serve(200, b"12345")
        with patch("operational_sample.MAX_BYTES", 4):
            self.assertEqual(sample(port, "fixture-token", allow_unverified=True), {"status": "response_too_large"})
        with self.assertRaises(ValueError):
            sample(port, "bad\r\nheader", allow_unverified=True)


if __name__ == "__main__":
    unittest.main()
