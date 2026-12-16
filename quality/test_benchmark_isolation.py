"""Benchmark launcher contract without sudo, a network namespace or real binaries."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "quality/run_isolated_benchmark.sh"


@unittest.skipUnless(os.name == "posix" and shutil.which("bash"), "Linux benchmark launcher")
class BenchmarkIsolationTests(unittest.TestCase):
    def invoke(self, args, exit_code=0):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            calls = root / "calls.json"
            sudo = root / "sudo"
            sudo.write_text("#!/usr/bin/env python3\nimport json, os, sys\n"
                            "with open(os.environ['CALLS'], 'w') as f: json.dump(sys.argv[1:], f)\n"
                            "sys.exit(int(os.environ['EXIT_CODE']))\n")
            sudo.chmod(0o700)
            env = dict(os.environ, PATH=str(root) + os.pathsep + os.environ["PATH"],
                       CALLS=str(calls), EXIT_CODE=str(exit_code))
            result = subprocess.run(["bash", str(SCRIPT), *args], env=env,
                                    capture_output=True, text=True, timeout=10)
            return result, json.loads(calls.read_text()) if calls.exists() else None

    def test_namespace_and_unprivileged_environment(self):
        args = ["/source with spaces/bench.py", "/binary", "--baseline", "/base", "--samples", "7"]
        result, calls = self.invoke(args)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(calls[:13], ["timeout", "--kill-after=10s", "1500s",
                         "unshare", "--net", "--pid", "--fork", "--kill-child",
                         "--mount", "--propagation", "private", "--mount-proc", "--"])
        self.assertEqual(calls[13:15], ["bash", "-c"])
        self.assertIn("ip link set lo up", calls[15])
        self.assertIn('setpriv --reuid "$uid" --regid "$gid" --clear-groups -- env -i PATH=/usr/bin:/bin python3 "$@"', calls[15])
        self.assertEqual(calls[16:19], ["_", str(os.getuid()), str(os.getgid())])
        self.assertEqual(calls[19:], args)

    def test_failure_and_timeout_are_not_success(self):
        for status in (1, 124, 137):
            with self.subTest(status=status):
                result, calls = self.invoke(["bench.py", "binary"], status)
                self.assertEqual(result.returncode, status)
                self.assertIsNotNone(calls)

    def test_missing_arguments_never_launch_sudo(self):
        for args in ([], ["bench.py"]):
            result, calls = self.invoke(args)
            self.assertEqual(result.returncode, 2)
            self.assertIsNone(calls)

    def test_wrapper_retains_all_scenarios_and_checks_both_executables(self):
        source = (ROOT / "quality/benchmark_release_pair.sh").read_text()
        self.assertIn('run_pair control ', source)
        self.assertIn('run_pair representative ', source)
        self.assertIn('run_pair dense_queue ', source)
        self.assertIn('run_pair websocket', source)
        self.assertIn('sha256sum "$candidate_bin"', source)
        self.assertIn('sha256sum "$baseline_bin"', source)
        self.assertIn('verify_binaries\n  bash "$root/quality/capture_benchmark_output.sh"', source)
        self.assertIn('bash "$root/quality/run_isolated_benchmark.sh"', source)
        self.assertIn('"$@"\n  verify_binaries', source)
        self.assertIn("object_pairs_hook=unique_object", source)
        self.assertIn("stream.read(4 * 1024 * 1024 + 1)", source)

    def test_capture_is_bounded_and_discards_failed_output(self):
        capture = ROOT / "quality/capture_benchmark_output.sh"
        limit = 4 * 1024 * 1024
        producers = (
            ("exact", "import sys; sys.stdout.buffer.write(b'x' * (4 * 1024 * 1024))", True),
            ("excess", "import sys; sys.stdout.buffer.write(b'x' * (4 * 1024 * 1024 + 1))", False),
            ("continuous", "import os; exec('while True: os.write(1, b\"x\" * 65536)')", False),
            ("failure", "import sys; print('{}'); sys.exit(7)", False),
        )
        with tempfile.TemporaryDirectory() as directory:
            for name, producer, success in producers:
                with self.subTest(name=name):
                    output = Path(directory) / (name + ".json")
                    result = subprocess.run(
                        ["bash", str(capture), str(output), sys.executable, "-c", producer],
                        capture_output=True, timeout=15)
                    if success:
                        self.assertEqual(result.returncode, 0)
                        self.assertEqual(output.stat().st_size, limit)
                    else:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertFalse(output.exists())
