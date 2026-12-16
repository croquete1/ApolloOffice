"""Exercise the CI gate with a real shell and deterministic fake Cargo."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("run_required_rust_test.sh")
TEST = "sh::t::real_docker_worker_lifecycle"


@unittest.skipUnless(os.name == "posix" and shutil.which("bash"), "POSIX CI gate")
class RequiredRustTestTests(unittest.TestCase):
    def run_gate(self, mode, name=TEST):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cargo = root / "cargo"
            cargo.write_text('''#!/bin/sh
set -eu
printf '%s\\n' "$*" >> "$CALLS"
[ "$1" = test ] && [ "$2" = --locked ] && [ "$3" = --bin ] && [ "$4" = apollo-office ] || exit 90
[ "$5" = "$EXPECTED" ] && [ "$6" = -- ] && [ "$7" = --ignored ] && [ "$8" = --exact ] || exit 90
[ "$9" = --color ] && [ "${10}" = never ] || exit 90
case "${11}" in
  --list)
    case "$MODE" in
      missing) echo '0 tests, 0 benchmarks';;
      renamed) printf 'other: test\\n\\n1 test, 0 benchmarks\\n';;
      duplicate) printf '%s: test\\n%s: test\\n\\n2 tests, 0 benchmarks\\n' "$EXPECTED" "$EXPECTED";;
      list_error) exit 7;;
      *) printf '%s: test\\n\\n1 test, 0 benchmarks\\n' "$EXPECTED";;
    esac;;
  --format)
    [ "${12}" = pretty ] && [ -z "${RUST_TEST_NOCAPTURE+x}" ] || exit 91
    case "$MODE" in
      empty) echo 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0s';;
      ignored) echo 'test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0s';;
      failed) echo 'test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0s'; exit 3;;
      no_summary) echo 'no result';;
      summary_only) echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1s';;
      wrong_test) printf 'running 1 test\\n test other ... ok\\n' | sed 's/^ //'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1s';;
      duplicate_test) printf 'running 1 test\\ntest %s ... ok\\ntest %s ... ok\\n' "$EXPECTED" "$EXPECTED"; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1s';;
      wrong_order) printf 'test %s ... ok\\nrunning 1 test\\n' "$EXPECTED"; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1s';;
      wrong_count) printf 'running 2 tests\\ntest %s ... ok\\n' "$EXPECTED"; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1s';;
      duplicate_result) printf '%s\\n' 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;' 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;';;
      *) printf 'running 1 test\\ntest %s ... ok\\n' "$EXPECTED"; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1s';
         if [ "$MODE" = transport_failure ]; then exit 9; fi;;
    esac;;
  *) exit 99;;
esac
''', encoding="utf-8")
            cargo.chmod(0o700)
            calls = root / "calls"
            env = {**os.environ, "PATH": str(root) + os.pathsep + os.environ["PATH"],
                   "MODE": mode, "CALLS": str(calls), "EXPECTED": TEST,
                   "RUST_TEST_NOCAPTURE": "1"}
            result = subprocess.run(["bash", str(SCRIPT), name], env=env,
                                    capture_output=True, text=True, timeout=10)
            return result, calls.read_text().splitlines() if calls.exists() else []

    def test_exact_gate_passes(self):
        result, calls = self.run_gate("pass")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(calls), 2)
        self.assertTrue(calls[0].endswith("--list"))
        self.assertTrue(calls[1].endswith("--format pretty"))

    def test_wrong_inventory_stops_before_execution(self):
        for mode in ("missing", "renamed", "duplicate", "list_error"):
            with self.subTest(mode=mode):
                result, calls = self.run_gate(mode)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(len(calls), 1)

    def test_incomplete_or_failed_execution_cannot_pass(self):
        for mode in ("empty", "ignored", "failed", "no_summary", "duplicate_result",
                     "transport_failure", "summary_only", "wrong_test", "duplicate_test",
                     "wrong_order", "wrong_count"):
            with self.subTest(mode=mode):
                result, calls = self.run_gate(mode)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(len(calls), 2)

    def test_invalid_name_never_invokes_cargo(self):
        for name in ("", "real_docker_worker_lifecycle", "--help", "sh::t::real_docker_*"):
            with self.subTest(name=name):
                result, calls = self.run_gate("pass", name)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(calls, [])


if __name__ == "__main__":
    unittest.main()
