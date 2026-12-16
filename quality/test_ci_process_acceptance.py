"""CI orchestration regression tests without privileges or a daemon."""
from contextlib import redirect_stdout
import io
from pathlib import Path
import tempfile
import threading
import unittest
from unittest.mock import patch

from ci_process_acceptance import BOOTSTRAP, LANES, command, run_all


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
                self.assertEqual(args[-6:], ["123", "456", "/source/" + name, "/bin/daemon", name, "/capacity"])
        self.assertIn('env -i PATH=/usr/bin:/bin', BOOTSTRAP)
        self.assertIn('size=8m,mode=0700,uid=$1,gid=$2,nosuid,nodev,noexec', BOOTSTRAP)
        self.assertIn('trap cleanup EXIT', BOOTSTRAP)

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
                log.write_text(name, encoding="utf-8")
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

    def test_all_gates_run_in_two_lanes(self):
        code, report = self.exercise()
        self.assertEqual(code, 0)
        self.assertIn("7/7 passed", report)

    def test_timeout_does_not_skip_other_gates(self):
        code, report = self.exercise(failure="steward_final_merge_acceptance.py")
        self.assertEqual(code, 1)
        self.assertIn("6/7 passed", report)
        self.assertIn("exit=124", report)

    def test_launch_error_does_not_skip_other_gates(self):
        code, report = self.exercise(exception="watcher_inbox_acceptance.py")
        self.assertEqual(code, 1)
        self.assertIn("6/7 passed", report)
        self.assertIn("fixture launch error", report)


if __name__ == "__main__":
    unittest.main()
