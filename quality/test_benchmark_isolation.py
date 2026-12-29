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
        self.assertIn("report = decode_json(raw)", source)
        self.assertIn("stream.read(4 * 1024 * 1024 + 1)", source)

    def test_pair_checks_the_two_build_identities_before_measurement(self):
        source = (ROOT / "quality/benchmark_release_pair.sh").read_text()
        build = source[source.index('(\n  cd "$work/source"'):source.index("verify_binaries()")]
        setup = r'''
set -euo pipefail
root=$1
work=$root/temp
comparison=$2
candidate=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
baseline=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
export APOLLO_OFFICE_BUILD_COMMIT=$candidate
candidate_bin="$root/candidate"
printf '%s' "$3" >"$candidate_bin"
candidate_hash="$(sha256sum "$candidate_bin" | cut -d' ' -f1)"
mkdir -p "$work/source" "$work/target"
cargo() {
  [[ "$*" == "build --release --locked --offline" ]]
  mkdir "$CARGO_TARGET_DIR/release"
  printf '%s' "$APOLLO_OFFICE_BUILD_COMMIT" >"$CARGO_TARGET_DIR/release/apollo-office"
  chmod 700 "$CARGO_TARGET_DIR/release/apollo-office"
}
bash() {
  [[ "$1" == "$root/quality/run_isolated_benchmark.sh" ]]
  [[ "$2" == */quality/check_release_identity.py ]]
  [[ "$(cat "$3")" == "$4" ]]
  printf '%s\n' "$4" >>"$root/checked"
  [[ "$4" != "$reject" ]]
}
reject=$4
'''
        base, candidate = "a" * 40, "b" * 40
        for comparison, stamp, reject, expected in (
                ("historical", candidate, "", [candidate]),
                ("incremental", candidate, "", [candidate, base]),
                ("websocket_incremental", candidate, "", [candidate, base]),
                ("incremental", base, "", None),
                ("incremental", candidate, base, None)):
            with self.subTest(comparison=comparison, stamp=stamp, reject=reject), tempfile.TemporaryDirectory() as tmp:
                result = subprocess.run(["bash", "-c", setup + build, "_", tmp, comparison, stamp, reject],
                                        capture_output=True, text=True, timeout=10)
                if expected is None:
                    self.assertNotEqual(result.returncode, 0)
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual((Path(tmp) / "checked").read_text().splitlines(), expected)

    def test_exact_report_reader_rejects_ambiguous_evidence_before_provenance(self):
        source = (ROOT / "quality/benchmark_release_pair.sh").read_text()
        reader = source.split("<<'PY'\n", 1)[1].split("\nPY\n", 1)[0]
        baseline_hash, candidate_hash = "a" * 64, "b" * 64
        from quality.benchmark_report import validate_report
        from copy import deepcopy
        stat = {"samples": 14, "p50": 1, "p95": 2}
        endpoints = {path: {metric: dict(stat) for metric in
                            ("wall_ms", "process_cpu_ms", "body_bytes")}
                     for path in ("/api/queue", "/api/state", "/api/cost")}
        memory = [{"rss_kib": 1, "peak_rss_kib": 2}] * 2
        report = {"fixture": {"jobs": 100, "history": 1000, "cost_rows": 1000,
                              "repos": 10, "samples_per_endpoint": 7, "rounds": 2,
                              "include_cost": True, "dashboard_rows_per_inventory": 80,
                              "admission_history": False, "runtime_ready_hosts": 0,
                              "soak_seconds": 0},
                  "scope": "synthetic fixture",
                  "measurements": {
                      name: {"sha256": digest, "runs": 2, "seed_sha256": "d" * 64,
                             "ledger_sha256": "e" * 64, "memory_kib": memory,
                             "endpoints": deepcopy(endpoints)}
                      for name, digest in (("baseline", baseline_hash), ("candidate", candidate_hash))}}
        for endpoint in report["measurements"]["candidate"]["endpoints"].values():
            endpoint["p50_speedup"] = 1.0
        validate_report(report, "control")
        bad = deepcopy(report)
        del bad["measurements"]["candidate"]["endpoints"]["/api/state"]
        wrong_count = deepcopy(report)
        wrong_count["measurements"]["baseline"]["endpoints"]["/api/queue"]["wall_ms"]["samples"] = 13
        wrong_fixture = deepcopy(report)
        wrong_fixture["fixture"]["jobs"] = 99
        wrong_speedup = deepcopy(report)
        wrong_speedup["measurements"]["candidate"]["endpoints"]["/api/state"]["p50_speedup"] = 2
        expanded = deepcopy(report)
        expanded["scope"] = "\u00e9" * 750_000
        valid = json.dumps(report)
        cases = (
            (valid, True),
            (json.dumps(expanded, ensure_ascii=False), False),
            (json.dumps({"measurements": {"baseline": {"sha256": baseline_hash},
                                           "candidate": {"sha256": candidate_hash}}}), False),
            (json.dumps(bad), False),
            (json.dumps(wrong_count), False),
            (json.dumps(wrong_fixture), False),
            (json.dumps(wrong_speedup), False),
            (valid[:-1] + ', "provenance": {"x": NaN}}', False),
            (valid[:-1] + ', "provenance": {}}', False),
            (valid[:-1] + ', "x": Infinity}', False),
            (valid[:-1] + ', "x": -Infinity}', False),
            (valid[:-1] + ', "x": 1e309}', False),
            (valid[:-1] + ', "x": {"dup": 1, "dup": 2}}', False),
            (valid.replace(candidate_hash, "c" * 64), False),
        )
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "report.json"
            for raw, success in cases:
                with self.subTest(raw=raw[-100:]):
                    path.write_text(raw, encoding="utf-8")
                    result = subprocess.run(
                        [sys.executable, "-c", reader, str(path), "control", "control",
                         "base", "candidate", "base-tree", "candidate-tree",
                         baseline_hash, candidate_hash, "1.100.1", "incremental", "head"],
                        cwd=ROOT, capture_output=True, timeout=10)
                    if success:
                        self.assertEqual(result.returncode, 0, result.stderr)
                        output = json.loads(result.stdout)
                        self.assertEqual(output["provenance"]["scenario"], "control")
                        self.assertEqual(output["measurements"], report["measurements"])
                    else:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertEqual(result.stdout, b"")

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

    def test_batch_publication_requires_all_scenarios_identity_and_cleanup(self):
        source = (ROOT / "quality/benchmark_release_pair.sh").read_text()
        # Exercise the actual orchestration and redirection, replacing only
        # expensive external commands and the independently tested reader.
        tail = source[source.index("reports=()\nrun_pair() {"):]
        preamble = r'''
set -euo pipefail
work="$1"; comparison="$2"; fault="$3"
root="$work"; baseline_bin=base; candidate_bin=candidate
baseline=base; candidate=candidate; baseline_tree=base_tree
candidate_tree=candidate_tree; baseline_hash=base_hash
candidate_hash=candidate_hash; version=1.100.1
checks=0
verify_binaries() {
  checks=$((checks + 1))
  if [[ "$fault" == verify && "$checks" == 7 ]]; then return 8; fi
}
bash() { :; }
python3() {
  printf 'report:%s\n' "$3"
  if [[ "$fault" == scenario && "$3" == representative ]]; then return 7; fi
}
cleanup() {
  if [[ "$fault" == cleanup ]]; then return 9; fi
  rm -rf -- "$work"
}
trap cleanup EXIT
'''
        cases = (
            ("historical", "none", ["control", "representative"]),
            ("incremental", "none", ["control", "representative", "dense_queue"]),
            ("websocket_pre_merge", "none", ["control", "representative", "websocket"]),
            ("websocket_incremental", "none", ["control", "representative", "websocket"]),
            ("incremental", "scenario", []),
            ("incremental", "verify", []),
            ("incremental", "cleanup", []),
        )
        with tempfile.TemporaryDirectory() as directory:
            for i, (comparison, fault, scenarios) in enumerate(cases):
                with self.subTest(comparison=comparison, fault=fault):
                    work = Path(directory) / str(i)
                    work.mkdir()
                    result = subprocess.run(
                        ["bash", "-c", preamble + tail, "_", str(work), comparison, fault],
                        capture_output=True, text=True, timeout=10)
                    if scenarios:
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(result.stdout.splitlines(),
                                         ["report:" + name for name in scenarios]
                                         + [f"P4 benchmark batch complete: {comparison} ({len(scenarios)} reports)"])
                        self.assertFalse(work.exists())
                    else:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertEqual(result.stdout, "")
