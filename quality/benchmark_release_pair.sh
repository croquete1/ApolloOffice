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
overall_comparison="$comparison"
[[ "$baseline" =~ ^[0-9a-f]{40}$ && "$candidate" != "$baseline" ]]
[[ "$(git cat-file -t "$baseline")" == commit ]]
git merge-base --is-ancestor "$baseline" "$candidate"
git diff --exit-code HEAD --
candidate_tree="$(git rev-parse HEAD^{tree})"
runner_head="$candidate"
runner_tree="$candidate_tree"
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
  APOLLO_OFFICE_BUILD_COMMIT="$baseline" CARGO_TARGET_DIR="$work/target" cargo build --release --locked --offline
)
baseline_bin="$work/target/release/apollo-office"
[[ -f "$baseline_bin" && -x "$baseline_bin" ]]
baseline_hash="$(sha256sum "$baseline_bin" | cut -d' ' -f1)"
# A stable file hash cannot establish which checkout produced the binary.
# Only the pinned historical builds predate release-identity.
bash "$root/quality/run_isolated_benchmark.sh" "$root/quality/check_release_identity.py" \
  "$candidate_bin" "$candidate" >/dev/null
if [[ "$comparison" == *incremental || -f "$work/source/quality/check_release_identity.py" ]]; then
  bash "$root/quality/run_isolated_benchmark.sh" "$work/source/quality/check_release_identity.py" \
    "$baseline_bin" "$baseline" >/dev/null
fi
[[ "$(sha256sum "$candidate_bin" | cut -d' ' -f1)" == "$candidate_hash" ]]
verify_binaries() {
  [[ "$(sha256sum "$candidate_bin" | cut -d' ' -f1)" == "$candidate_hash" ]]
  [[ "$(sha256sum "$baseline_bin" | cut -d' ' -f1)" == "$baseline_hash" ]]
  [[ "$(git rev-parse HEAD)" == "$runner_head" ]]
  [[ "$(git rev-parse HEAD^{tree})" == "$runner_tree" ]]
  git diff --exit-code HEAD --
}
reports=()
run_pair() {
  local scenario="$1"
  shift
  local fixture_scenario="$scenario"
  local script="$root/quality/benchmark_queue.py"
  local options=(--samples 7 --rounds 2 --include-cost --active-intake)
  if [[ "$scenario" == websocket ]]; then
    script="$root/quality/benchmark_websocket.py"
    options=(--rounds 2 --updates 3)
  elif [[ "$scenario" == representative ]]; then
    options+=(--runtime-ready-hosts 16)
  elif [[ "$scenario" == p411_runtime ]]; then
    options+=(--runtime-ready-hosts 16 --soak-seconds 300)
    fixture_scenario=representative
  elif [[ "$scenario" == dense_queue ]]; then
    options=(--samples 5 --rounds 2 --admission-history --active-intake)
  fi
  # Check both executables before and after each independently isolated case.
  verify_binaries
  bash "$root/quality/capture_benchmark_output.sh" "$work/$scenario.json" \
      bash "$root/quality/run_isolated_benchmark.sh" "$script" "$candidate_bin" \
      --baseline "$baseline_bin" "${options[@]}" "$@"
  verify_binaries
  python3 - "$work/$scenario.json" "$scenario" "$fixture_scenario" "$baseline" "$candidate" "$baseline_tree" "$candidate_tree" "$baseline_hash" "$candidate_hash" "$version" "$comparison" "${pr_head:-}" > "$work/$scenario.validated.json" <<'PY'
import json
import platform
import sys
from pathlib import Path
from quality.ci_metrics import decode_json

(path, scenario, fixture_scenario, base, candidate, base_tree, candidate_tree,
 base_hash, candidate_hash, rust, comparison, pr_head) = sys.argv[1:]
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
validate_report(report, fixture_scenario)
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
run_historical_p411() {
  local p411_base=c7c35bdb929d36b643a11cb45e5036c2eb634c5e
  local p411_pr_head=27e004059d398ae6a52d9b41af1fe48b19f02a35
  local p411_merge=2967b8386449e650c1d04fa3c77cd3c0cf61e828
  read -r p411_merge_commit p411_merge_parent p411_extra_parent <<< "$(git rev-list --parents -n 1 "$p411_merge")"
  [[ "$p411_merge_commit" == "$p411_merge" && "$p411_merge_parent" == "$p411_base" && -z "${p411_extra_parent:-}" ]] || {
    echo "P4.11 squash merge parent identity mismatch" >&2; exit 1;
  }
  [[ "$(git rev-list --count "$p411_base..$p411_merge")" == 1 ]]
  git diff --quiet "$p411_merge" "$p411_pr_head" -- || {
    echo "P4.11 squash tree differs from the exact PR head" >&2; exit 1;
  }
  git merge-base --is-ancestor "$p411_merge" "$runner_head"
  [[ "$(git show "$p411_base:quality/rust-version.txt")" == "$version" ]]
  [[ "$(git show "$p411_merge:quality/rust-version.txt")" == "$version" ]]
  local -a p411_sources=()
  mapfile -t p411_sources < <(git diff --name-only "$p411_base" "$p411_merge" | awk 'substr($0, 1, 4) == "src/"')
  [[ "${p411_sources[*]}" == "src/pipe_impl.rs src/pipe_tests.rs src/web.rs" ]] || {
    echo "P4.11 source diff changed; historical comparison needs review" >&2; exit 1;
  }
  local p411_base_tree="$(git rev-parse "$p411_base^{tree}")"
  local p411_merge_tree="$(git rev-parse "$p411_merge^{tree}")"
  local p411_base_source="$work/p411-base-source"
  local p411_merge_source="$work/p411-merge-source"
  mkdir "$p411_base_source" "$p411_merge_source"
  git archive "$p411_base" | tar -xf - -C "$p411_base_source"
  git archive "$p411_merge" | tar -xf - -C "$p411_merge_source"
  (
    cd "$p411_base_source"
    CARGO_TARGET_DIR="$work/p411-base-target" cargo build --release --locked --offline
  )
  (
    cd "$p411_merge_source"
    CARGO_TARGET_DIR="$work/p411-merge-target" cargo build --release --locked --offline
  )
  baseline_bin="$work/p411-base-target/release/apollo-office"
  candidate_bin="$work/p411-merge-target/release/apollo-office"
  [[ -f "$baseline_bin" && -x "$baseline_bin" ]]
  [[ -f "$candidate_bin" && -x "$candidate_bin" ]]
  baseline_hash="$(sha256sum "$baseline_bin" | cut -d' ' -f1)"
  candidate_hash="$(sha256sum "$candidate_bin" | cut -d' ' -f1)"
  baseline="$p411_base"
  candidate="$p411_merge"
  baseline_tree="$p411_base_tree"
  candidate_tree="$p411_merge_tree"
  comparison=p411_source_diff
  run_pair p411_runtime --jobs 500 --history 10000 --cost-rows 20000 --repos 20 --dashboard-rows 10000
  comparison="$overall_comparison"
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
if [[ "$comparison" == incremental && "${PERF_P411_READINESS:-false}" == true ]]; then
  run_historical_p411
fi
verify_binaries
# Do not publish a partial batch if a later scenario, the final identity
# check or cleanup fails. Each staged report is bounded by the reader.
bundle="$(cat -- "${reports[@]}")"
cleanup
trap - EXIT
printf '%s\n' "$bundle"
printf 'P4 benchmark batch complete: %s (%s reports)\n' "$comparison" "${#reports[@]}"
