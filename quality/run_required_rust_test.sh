#!/usr/bin/env bash
# A successful cargo invocation is not evidence that an ignored test ran.
set -euo pipefail
[[ $# == 1 && "$1" =~ ^sh::t::real_(docker_[a-z_]+|ssh_[a-z_]+)$ ]] || {
  echo 'expected an exact real-transport test name' >&2
  exit 2
}
test_name="$1"
export CARGO_TERM_COLOR=never
# Keep successful test stdout captured by libtest, even if the caller set
# RUST_TEST_NOCAPTURE. Failed test diagnostics remain visible by default.
unset RUST_TEST_NOCAPTURE
args=(test --locked --bin apollo-office "$test_name" -- --ignored --exact --color never)
listed="$(cargo "${args[@]}" --list)"
printf '%s\n' "$listed"
# Libtest lists one exact ignored test and the total, separated by a blank line.
# Reject missing, renamed, no-longer-ignored or ambiguous tests before execution.
[[ "$(printf '%s\n' "$listed" | sed '/^[[:space:]]*$/d')" == "$test_name: test"$'\n''1 test, 0 benchmarks' ]] || {
  echo "required ignored test not uniquely selected: $test_name" >&2
  exit 1
}
# Require the named test result between the single-test header and summary.
# A summary alone is not evidence of the selected test. Preserve cargo failure
# via pipefail; normal libtest capture avoids mixing successful fixture stdout
# with these structural lines. This is not a boundary against hostile binaries.
cargo "${args[@]}" --format pretty | awk -v expected="$test_name" '
  { print; fflush() }
  /^running [0-9]+ tests?$/ {
    if (stage != 0 || $0 != "running 1 test") invalid = 1
    stage = 1
  }
  /^test .* \.\.\. / {
    if (stage != 1 || $0 != "test " expected " ... ok") invalid = 1
    stage = 2
  }
  /^test result:/ {
    if (stage != 2 || $0 !~ /^test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; [0-9]+ filtered out;/) invalid = 1
    stage = 3
  }
  END {
    if (invalid || stage != 3) {
      print "required ignored test did not report the exact ordered pass: " expected > "/dev/stderr"
      exit 1
    }
  }
'
