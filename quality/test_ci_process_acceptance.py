"""CI orchestration regression tests without privileges or a daemon."""
from contextlib import redirect_stdout
import io
import subprocess
import sys
from pathlib import Path
import tempfile
import threading
import unittest
from unittest.mock import patch

from ci_process_acceptance import (
    BOOTSTRAP, LANES, MAX_LOG_BYTES, capture_process_output, command,
    replay_log, run_all, run_case, suite_workers,
)
from ci_scenario_workers import scenario_workers


class ProcessAcceptanceTests(unittest.TestCase):
    def test_inventory_and_namespace_contract(self):
        expected = {
            "watcher_process_acceptance.py": 300,
            "watcher_inbox_acceptance.py": 360,
            "vet_approval_process_acceptance.py": 240,
            "steward_process_acceptance.py": 240,
            "steward_final_merge_acceptance.py": 240,
            "scheduler_process_acceptance.py": 240,
            "provider_process_acceptance.py": 240,
        }
        entries = [item for lane in LANES for item in lane]
        self.assertEqual(len(entries), 7)
        self.assertEqual(dict(entries), expected)
        with patch("ci_process_acceptance.os.getuid", return_value=123), \
             patch("ci_process_acceptance.os.getgid", return_value=456):
            for name, seconds in entries:
                args = command(Path("/source"), Path("/bin/daemon"), name, seconds, Path("/capacity"))
                self.assertEqual(args[:4], ["sudo", "timeout", "--kill-after=10s", f"{seconds}s"])
                self.assertEqual(args[4:13], ["unshare", "--net", "--pid", "--fork", "--kill-child",
                                             "--mount", "--propagation", "private", "--mount-proc"])
                self.assertEqual(args[-7:], ["123", "456", "/source/" + name, "/bin/daemon", name, "/capacity", str(suite_workers(name))])
        self.assertIn('env -i PATH=/usr/bin:/bin', BOOTSTRAP)
        self.assertIn('size=8m,mode=0700,uid=$1,gid=$2,nosuid,nodev,noexec', BOOTSTRAP)
        self.assertIn('trap cleanup EXIT', BOOTSTRAP)
        self.assertEqual(BOOTSTRAP.count('APOLLO_CI_SCENARIO_WORKERS="$7"'), 2)

    def test_capacity_budget_preserves_all_suites(self):
        expected_serial = {"watcher_inbox_acceptance.py", "vet_approval_process_acceptance.py",
                           "watcher_process_acceptance.py", "provider_process_acceptance.py"}
        self.assertEqual({name for name, _ in LANES[1]}, expected_serial)
        for left, _ in LANES[0]:
            for right, _ in LANES[1]:
                self.assertEqual(suite_workers(left) + suite_workers(right), 3)
        with self.assertRaises(ValueError):
            suite_workers("unknown.py")
        self.assertEqual(scenario_workers({}), 2)
        for value in ("1", "2"):
            self.assertEqual(scenario_workers({"APOLLO_CI_SCENARIO_WORKERS": value}), int(value))
        for value in ("0", "3", "", " 1", "invalid"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                scenario_workers({"APOLLO_CI_SCENARIO_WORKERS": value})

    def test_capture_boundary_and_combined_streams(self):
        for size in (0, 7, 8, 9, 200000):
            with self.subTest(size=size):
                output = io.BytesIO()
                code, overflow = capture_process_output(
                    [sys.executable, "-c",
                     f"import os; os.write(1, b'a' * {size}); os.write(2, b'b')"],
                    output, limit=9)
                self.assertEqual(code, 0)
                self.assertEqual(overflow, size + 1 > 9)
                self.assertEqual(output.getvalue(), (b"a" * size + b"b")[:9])

    def test_overflow_is_failure_and_preserves_nonzero_status(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for original_code in (0, 124):
                with self.subTest(original_code=original_code), patch(
                    "ci_process_acceptance.command",
                    return_value=[sys.executable, "-c",
                                  f"import sys; sys.stdout.buffer.write(b'x' * {MAX_LOG_BYTES + 1}); sys.exit({original_code})"],
                ):
                    _, code, _, log = run_case(root, root / "binary", root,
                                                "watcher_process_acceptance.py", 10)
                    self.assertEqual(code, original_code or 1)
                    data = log.read_bytes()
                    self.assertTrue(data.startswith(b"x" * MAX_LOG_BYTES))
                    self.assertIn(b"CI log limit exceeded", data[MAX_LOG_BYTES:])
                    self.assertLess(len(data), MAX_LOG_BYTES + 100)

    def test_success_requires_unique_terminal_receipt_from_exact_suite(self):
        name = "watcher_process_acceptance.py"
        marker = f"APOLLO_CI_PROCESS_COMPLETE {name}\n".encode()
        cases = (
            (b"scenario diagnostic\n" + marker, 0, 0),
            (b"", 0, 1),
            (b"ordinary diagnostic\n", 0, 1),
            (b"APOLLO_CI_PROCESS_COMPLETE provider_process_acceptance.py\n", 0, 1),
            (marker + marker, 0, 1),
            (marker + b"unexpected trailing output\n", 0, 1),
            (marker + b"prefix " + marker, 0, 1),
            (marker.rstrip(b"\n"), 0, 1),
            (marker, 124, 124),
        )
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for payload, original_code, expected in cases:
                with self.subTest(payload=payload, original_code=original_code), patch(
                    "ci_process_acceptance.command",
                    return_value=[sys.executable, "-c",
                                  f"import sys; sys.stdout.buffer.write({payload!r}); sys.exit({original_code})"],
                ):
                    _, code, _, log = run_case(root, root / "binary", root, name, 10)
                    self.assertEqual(code, expected)
                    if original_code == 0 and expected != 0:
                        self.assertIn(b"terminal suite receipt", log.read_bytes())
                    else:
                        self.assertEqual(log.read_bytes(), payload)

    def test_replay_disables_workflow_commands_and_restores_parser(self):
        with tempfile.TemporaryDirectory() as directory, redirect_stdout(io.StringIO()) as output:
            log = Path(directory) / "fixture.log"
            log.write_text("::error::untrusted\n::add-mask::data", encoding="utf-8")
            replay_log(log)
            log.unlink()
            with self.assertRaises(FileNotFoundError):
                replay_log(log)
            lines = output.getvalue().splitlines()
        first = lines[0].removeprefix("::stop-commands::")
        self.assertRegex(first, r"^[0-9a-f]{64}$")
        self.assertEqual(lines[1:4], ["::error::untrusted", "::add-mask::data", f"::{first}::"])
        second = lines[4].removeprefix("::stop-commands::")
        self.assertRegex(second, r"^[0-9a-f]{64}$")
        self.assertNotEqual(first, second)
        self.assertEqual(lines[-1], f"::{second}::")

    def exercise(self, *, failure=None, exception=None):
        # Rendezvous at the first fixture in each lane proves overlap without sleeps.
        barrier = threading.Barrier(2, timeout=5)
        lock = threading.Lock()
        first = {lane[0][0] for lane in LANES}
        calls = []
        active = 0
        peak = 0

        def execute(root, binary, log_dir, name, seconds):
            nonlocal active, peak
            with lock:
                active += 1
                peak = max(peak, active)
                calls.append(name)
            try:
                if name in first:
                    barrier.wait()
                if name == exception:
                    raise OSError("fixture launch error")
                log = log_dir / (name + ".log")
                log.write_text(f"APOLLO_CI_PROCESS_COMPLETE {name}\n", encoding="utf-8")
                return name, 124 if name == failure else 0, 0.1, log
            finally:
                with lock:
                    active -= 1

        with tempfile.TemporaryDirectory() as directory, redirect_stdout(io.StringIO()) as output:
            code = run_all(Path(directory), Path("/bin/daemon"), Path(directory), execute=execute)
            report = output.getvalue()
        self.assertEqual(peak, 2)
        self.assertCountEqual(calls, [name for lane in LANES for name, _ in lane])
        for lane in LANES:
            names = [name for name, _ in lane]
            self.assertEqual([name for name in calls if name in names], names)
        self.assertEqual(report.count("::group::"), 7)
        return code, report

    def test_unavailable_launcher_log_does_not_skip_later_suites(self):
        calls = []
        first = LANES[0][0][0]

        def execute(root, binary, log_dir, name, seconds):
            calls.append(name)
            log = log_dir / (name + ".log")
            if name == first:
                # A directory at the log path makes both append and replay fail.
                log.mkdir()
                raise OSError("fixture launch error")
            log.write_text(f"APOLLO_CI_PROCESS_COMPLETE {name}\n", encoding="utf-8")
            return name, 0, 0.1, log

        with tempfile.TemporaryDirectory() as directory, redirect_stdout(io.StringIO()) as output:
            result = run_all(Path(directory), Path("/bin/daemon"), Path(directory), execute=execute)
            report = output.getvalue()
        self.assertEqual(result, 1)
        self.assertCountEqual(calls, [name for lane in LANES for name, _ in lane])
        self.assertEqual(report.count("::group::"), 7)
        self.assertEqual(report.count("::endgroup::"), 7)
        self.assertIn(f"{first} log evidence unavailable", report)
        self.assertIn("6/7 passed", report)

    def test_missing_success_log_is_failed_evidence_and_replay_continues(self):
        missing = LANES[0][0][0]

        def execute(root, binary, log_dir, name, seconds):
            log = log_dir / (name + ".log")
            if name != missing:
                log.write_text(f"APOLLO_CI_PROCESS_COMPLETE {name}\n", encoding="utf-8")
            return name, 0, 0.1, log

        with tempfile.TemporaryDirectory() as directory, redirect_stdout(io.StringIO()) as output:
            result = run_all(Path(directory), Path("/bin/daemon"), Path(directory), execute=execute)
            report = output.getvalue()
        self.assertEqual(result, 1)
        self.assertEqual(report.count("::group::"), 7)
        self.assertEqual(report.count("::endgroup::"), 7)
        self.assertIn(f"{missing} log evidence unavailable", report)
        self.assertIn("6/7 passed", report)

    def test_replaced_or_oversized_success_receipt_fails_at_replay(self):
        target = LANES[0][0][0]
        next_suite = LANES[0][1][0]
        marker = f"APOLLO_CI_PROCESS_COMPLETE {target}\n".encode()
        for replacement in (b"truncated\n", marker + marker, marker.rstrip(b"\n"),
                            b"x" * (MAX_LOG_BYTES + 1)):
            with self.subTest(replacement_size=len(replacement)):
                def execute(root, binary, log_dir, name, seconds):
                    log = log_dir / (name + ".log")
                    log.write_text(f"APOLLO_CI_PROCESS_COMPLETE {name}\n", encoding="utf-8")
                    if name == next_suite:
                        (log_dir / (target + ".log")).write_bytes(replacement)
                    return name, 0, 0.1, log

                with tempfile.TemporaryDirectory() as directory, redirect_stdout(io.StringIO()) as output:
                    result = run_all(Path(directory), Path("/bin/daemon"), Path(directory), execute=execute)
                    report = output.getvalue()
                self.assertEqual(result, 1)
                self.assertIn(f"{target} log evidence unavailable or invalid", report)
                self.assertIn("6/7 passed", report)
                self.assertEqual(report.count("::endgroup::"), 7)

    def test_special_log_paths_fail_without_blocking_or_following_links(self):
        # A subprocess watchdog also bounds the regression if any open path
        # accidentally returns to blocking FIFO I/O.
        script = r"""
import os
from pathlib import Path
import tempfile
from ci_process_acceptance import LANES, open_regular_log, run_all

target, next_suite = (name for name, _ in LANES[0][:2])
with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    outside = root / "ordinary"
    outside.write_bytes(b"untouched")
    fifo = root / "fifo"
    os.mkfifo(fifo)
    link = root / "link"
    link.symlink_to(outside)
    for path in (fifo, link):
        for mode in ("rb", "wb", "ab"):
            try:
                with open_regular_log(path, mode):
                    raise AssertionError("special path was accepted")
            except OSError:
                pass
    assert outside.read_bytes() == b"untouched"
    with open_regular_log(outside, "wb") as log:
        log.write(b"positive")
    with open_regular_log(outside, "ab") as log:
        log.write(b" control")
    with open_regular_log(outside, "rb") as log:
        assert log.read() == b"positive control"

    def execute(root, binary, log_dir, name, seconds):
        path = log_dir / (name + ".log")
        if name == target:
            os.mkfifo(path)
            raise OSError("fixture launch error")
        path.write_text(f"APOLLO_CI_PROCESS_COMPLETE {name}\n")
        if name == next_suite:
            path.unlink()
            path.symlink_to(outside)
        return name, 0, 0.1, path

    assert run_all(root, root / "binary", root, execute=execute) == 1
    assert outside.read_bytes() == b"positive control"
"""
        result = subprocess.run(
            [sys.executable, "-c", script],
            cwd=Path(__file__).resolve().parent,
            capture_output=True, text=True, timeout=10,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("5/7 passed", result.stdout)
        self.assertEqual(result.stdout.count("::endgroup::"), 7)

    def test_all_gates_run_in_two_lanes(self):
        code, report = self.exercise()
        self.assertEqual(code, 0)
        self.assertIn("7/7 passed", report)

    def test_timeout_does_not_skip_other_gates(self):
        code, report = self.exercise(failure="steward_final_merge_acceptance.py")
        self.assertEqual(code, 1)
        self.assertIn("6/7 passed", report)
        self.assertIn("exit=124", report)

    def test_launcher_failure_time_and_log_replay_are_accounted_separately(self):
        clock = threading.local()
        failed = LANES[0][0][0]

        def now():
            return getattr(clock, "value", 100.0)

        def execute(root, binary, log_dir, name, seconds):
            if name == failed:
                clock.value = now() + 3.25
                raise OSError("fixture launch error")
            log = log_dir / (name + ".log")
            log.write_text(f"APOLLO_CI_PROCESS_COMPLETE {name}\n", encoding="utf-8")
            return name, 0, 0.1, log

        def replay(log, *, expected_name=None):
            self.assertTrue(log.is_file())
            clock.value = now() + 2.0
            return True

        with tempfile.TemporaryDirectory() as directory, redirect_stdout(io.StringIO()) as output, \
                patch("ci_process_acceptance.time.monotonic", side_effect=now), \
                patch("ci_process_acceptance.replay_log", side_effect=replay):
            result = run_all(Path(directory), Path("/bin/daemon"), Path(directory), execute=execute)
            report = output.getvalue()
        self.assertEqual(result, 1)
        self.assertIn(f"{failed} (exit=-1, elapsed=3.250s)", report)
        self.assertIn("6/7 passed; wall=14.000s; sum=3.850s;", report)
        self.assertIn("execution_wall=0.000s; replay_wall=14.000s", report)

    def test_launch_error_does_not_skip_other_gates(self):
        code, report = self.exercise(exception="watcher_inbox_acceptance.py")
        self.assertEqual(code, 1)
        self.assertIn("6/7 passed", report)
        self.assertIn("fixture launch error", report)


if __name__ == "__main__":
    unittest.main()
