#!/usr/bin/env bash
# Build the pinned ancestor or the exact PR base using the candidate toolchain.
# Only execute the two binaries under the existing unprivileged network fixture.
set -euo pipefail
export GIT_NO_REPLACE_OBJECTS=1
root="$(git rev-parse --show-toplevel)"
cd "$root"
candidate="$(git rev-parse HEAD)"
[[ "${1:-}" == "$candidate" ]] || { echo "candidate checkout mismatch" >&2; exit 1; }
[[ "$(git rev-parse --is-shallow-repository)" == false ]]
case "$#" in
  1)
    baseline="$(cat quality/performance-baseline.txt)"
    comparison=historical
    ;;
  3)
    # GitHub's PR merge checkout must be exactly the two event commits,
    # not an arbitrary ancestor or a newer base observed after the run.
    baseline="$2"
    pr_head="$3"
    [[ "$baseline" =~ ^[0-9a-f]{40}$ && "$pr_head" =~ ^[0-9a-f]{40}$ ]] || {
      echo "invalid PR identity" >&2; exit 1;
    }
    [[ "$(git rev-list --parents -n 1 "$candidate")" == "$candidate $baseline $pr_head" ]] || {
      echo "PR merge parents mismatch" >&2; exit 1;
    }
    comparison=incremental
    ;;
  *)
    echo "expected checkout SHA, optionally exact PR base and head SHAs" >&2
    exit 1
    ;;
esac
if [[ "${PERF_WEBSOCKET:-false}" == true ]]; then
  if [[ "$comparison" == incremental ]]; then
    comparison=websocket_incremental
  else
    baseline="$(cat quality/websocket-performance-baseline.txt)"
    comparison=websocket_pre_merge
  fi
fi
[[ "$baseline" =~ ^[0-9a-f]{40}$ && "$candidate" != "$baseline" ]]
[[ "$(git cat-file -t "$baseline")" == commit ]]
git merge-base --is-ancestor "$baseline" "$candidate"
git diff --exit-code HEAD --
candidate_tree="$(git rev-parse HEAD^{tree})"
baseline_tree="$(git rev-parse "$baseline^{tree}")"
version="$(cat quality/rust-version.txt)"
[[ "$(git show "$baseline:quality/rust-version.txt")" == "$version" ]]
[[ "$(rustc --version)" == "rustc $version "* ]]
candidate_bin="$root/target/release/apollo-office"
[[ -f "$candidate_bin" && -x "$candidate_bin" ]]
candidate_hash="$(sha256sum "$candidate_bin" | cut -d' ' -f1)"
df -h "$root"
work="$(mktemp -d "${RUNNER_TEMP:-/tmp}/apollo-perf-pair.XXXXXX")"
cleanup() {
  rm -rf -- "$work"
  df -h "$root"
}
trap cleanup EXIT
mkdir "$work/source"
git archive "$baseline" | tar -xf - -C "$work/source"
# Candidate CI has already built its release. Use separate build storage,
# never overwrite the candidate or its cached artefacts. No network downloads.
(
  cd "$work/source"
  CARGO_TARGET_DIR="$work/target" cargo build --release --locked --offline
)
baseline_bin="$work/target/release/apollo-office"
[[ -f "$baseline_bin" && -x "$baseline_bin" ]]
baseline_hash="$(sha256sum "$baseline_bin" | cut -d' ' -f1)"
[[ "$(sha256sum "$candidate_bin" | cut -d' ' -f1)" == "$candidate_hash" ]]
verify_binaries() {
  [[ "$(sha256sum "$candidate_bin" | cut -d' ' -f1)" == "$candidate_hash" ]]
  [[ "$(sha256sum "$baseline_bin" | cut -d' ' -f1)" == "$baseline_hash" ]]
  [[ "$(git rev-parse HEAD)" == "$candidate" ]]
  [[ "$(git rev-parse HEAD^{tree})" == "$candidate_tree" ]]
  git diff --exit-code HEAD --
}
reports=()
run_pair() {
  local scenario="$1"
  shift
  local script="$root/quality/benchmark_queue.py"
  local options=(--samples 7 --rounds 2 --include-cost --active-intake)
  if [[ "$scenario" == websocket ]]; then
    script="$root/quality/benchmark_websocket.py"
    options=(--rounds 2 --updates 3)
  elif [[ "$scenario" == representative ]]; then
    options+=(--runtime-ready-hosts 16 --soak-seconds 120)
  elif [[ "$scenario" == dense_queue ]]; then
    options=(--samples 5 --rounds 2 --admission-history --active-intake)
  fi
  # Check both executables before and after each independently isolated case.
  verify_binaries
  bash "$root/quality/capture_benchmark_output.sh" "$work/$scenario.json" \
      bash "$root/quality/run_isolated_benchmark.sh" "$script" "$candidate_bin" \
      --baseline "$baseline_bin" "${options[@]}" "$@"
  verify_binaries
  python3 - "$work/$scenario.json" "$scenario" "$baseline" "$candidate" "$baseline_tree" "$candidate_tree" "$baseline_hash" "$candidate_hash" "$version" "$comparison" "${pr_head:-}" > "$work/$scenario.validated.json" <<'PY'
import json
import platform
import sys
from pathlib import Path
from quality.ci_metrics import decode_json

(path, scenario, base, candidate, base_tree, candidate_tree, base_hash,
 candidate_hash, rust, comparison, pr_head) = sys.argv[1:]
with Path(path).open("rb") as stream:
    raw = stream.read(4 * 1024 * 1024 + 1)
if len(raw) > 4 * 1024 * 1024:
    raise SystemExit("benchmark report exceeds size limit")
report = decode_json(raw)
if not isinstance(report, dict) or "provenance" in report:
    raise SystemExit("invalid benchmark report or preexisting provenance")
measured = report["measurements"]
if (set(measured) != {"baseline", "candidate"}
        or measured["baseline"]["sha256"] != base_hash
        or measured["candidate"]["sha256"] != candidate_hash):
    raise SystemExit("measured executable identity mismatch")
# Bind the declared workload and aggregate sample inventory to the selected
# scenario, not merely the identities of the two executables.
from quality.benchmark_report import validate_report
validate_report(report, scenario)
report["provenance"] = {
    "scenario": scenario, "comparison": comparison,
    "baseline_commit": base, "candidate_checkout_commit": candidate,
    "pull_request_head": pr_head or None,
    "baseline_tree": base_tree, "candidate_tree": candidate_tree,
    "rust_version": rust, "machine": platform.machine(), "kernel": platform.release(),
}
encoded = json.dumps(report, indent=2, allow_nan=False)
if len(encoded.encode("utf-8")) > 4 * 1024 * 1024:
    raise SystemExit("validated benchmark report exceeds size limit")
print(encoded)
PY
  reports+=("$work/$scenario.validated.json")
}
# Small control and populated dashboard + linked historical costs, measured
# using the same runner, alternating order and identical fixtures.
run_pair control --jobs 100 --history 1000 --cost-rows 1000 --repos 10 --dashboard-rows 80
run_pair representative --jobs 500 --history 10000 --cost-rows 20000 --repos 20 --dashboard-rows 10000
# The incremental queue comparison exercises retained admissions and an
# inventory much larger than the normal representative control.
if [[ "$comparison" == incremental ]]; then
  run_pair dense_queue --jobs 20000 --history 50000 --cost-rows 0 --repos 20
fi
if [[ "$comparison" == websocket_pre_merge || "$comparison" == websocket_incremental ]]; then
  run_pair websocket
fi
verify_binaries
# Do not publish a partial batch if a later scenario, the final identity
# check or cleanup fails. Each staged report is bounded by the reader.
bundle="$(cat -- "${reports[@]}")"
cleanup
trap - EXIT
printf '%s\n' "$bundle"
printf 'P4 benchmark batch complete: %s (%s reports)\n' "$comparison" "${#reports[@]}"
