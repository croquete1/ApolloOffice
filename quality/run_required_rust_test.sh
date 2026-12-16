#!/usr/bin/env bash
# A successful cargo invocation is not evidence that an ignored test ran.
set -euo pipefail
[[ $# == 1 && "$1" =~ ^sh::t::real_(docker_[a-z_]+|ssh_[a-z_]+)$ ]] || {
  echo 'expected an exact real-transport test name' >&2
  exit 2
}
test_name="$1"
export CARGO_TERM_COLOR=never
args=(test --locked --bin apollo-office "$test_name" -- --ignored --exact --color never)
listed="$(cargo "${args[@]}" --list)"
printf '%s\n' "$listed"
# Libtest lists one exact ignored test and the total, separated by a blank line.
# Reject missing, renamed, no-longer-ignored or ambiguous tests before execution.
[[ "$(printf '%s\n' "$listed" | sed '/^[[:space:]]*$/d')" == "$test_name: test"$'\n''1 test, 0 benchmarks' ]] || {
  echo "required ignored test not uniquely selected: $test_name" >&2
  exit 1
}
# Preserve live output and the cargo exit status (pipefail). A zero-test run
# must fail even when Cargo exits successfully after the list preflight.
cargo "${args[@]}" --nocapture | awk '
  { print; fflush() }
  /^test result:/ {
    summaries++
    if ($0 ~ /^test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; [0-9]+ filtered out;/) passed++
  }
  END {
    if (summaries != 1 || passed != 1) {
      print "required ignored test did not report exactly one pass" > "/dev/stderr"
      exit 1
    }
  }
'
