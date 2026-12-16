#!/usr/bin/env bash
# The benchmark runs in its own PID and network namespaces. Killing namespace
# PID 1 also kills detached fixture children; mount /proc for that namespace.
set -euo pipefail
[[ $# -ge 2 ]] || { echo "expected benchmark script and executable" >&2; exit 2; }
# The outer workflow retains its existing 25-minute limit. This bound is a
# secondary guard, not a shorter application-level request/fixture timeout.
exec sudo timeout --kill-after=10s 1500s \
  unshare --net --pid --fork --kill-child --mount --propagation private --mount-proc -- \
  bash -c '
    set -euo pipefail
    ip link set lo up
    uid="$1"; gid="$2"; shift 2
    exec setpriv --reuid "$uid" --regid "$gid" --clear-groups -- env -i PATH=/usr/bin:/bin python3 "$@"
  ' _ "$(id -u)" "$(id -g)" "$@"
