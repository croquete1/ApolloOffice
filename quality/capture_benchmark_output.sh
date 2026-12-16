#!/usr/bin/env bash
# Bound stdout during production, not after writing an unbounded report.
# The caller owns a private temporary directory and supplies a fresh path.
set -euo pipefail
[[ $# -ge 2 ]] || exit 2
output=$1
shift
[[ ! -e "$output" && ! -L "$output" ]] || exit 2
limit=$((4 * 1024 * 1024))
# Read one extra byte to distinguish an exact-limit report from truncation.
# pipefail rejects a producer that fails, including a broken pipe.
if ! "$@" | head -c "$((limit + 1))" > "$output"; then
  rm -f -- "$output"
  echo "Benchmark output capture failed" >&2
  exit 1
fi
if ! size=$(wc -c < "$output") || (( size > limit )); then
  rm -f -- "$output"
  echo "Benchmark output exceeds size limit or cannot be measured" >&2
  exit 1
fi
