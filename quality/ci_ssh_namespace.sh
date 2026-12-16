#!/usr/bin/env bash
# Only called as namespace PID 1 by the CI launcher.
set -euo pipefail
[[ $# == 12 && $EUID == 0 && $$ == 1 ]] || { echo 'expected private root PID namespace' >&2; exit 2; }
fixture=$1 home=$2 uid=$3 gid=$4 user=$5 path=$6 cargo_home=$7 rustup_home=$8 root=$9
shift 9
toolchain=$1 target_dir=$2 incremental=$3
[[ -z "$incremental" || "$incremental" == 0 || "$incremental" == 1 ]]
[[ "$uid" =~ ^[1-9][0-9]*$ && "$gid" =~ ^[0-9]+$ ]]
[[ -d "$fixture/.ssh" && ! -L "$fixture/.ssh" && -d "$home/.ssh" && ! -L "$home/.ssh" ]]
# Avoid inherited mount propagation even if the launcher changes later.
mount --make-rprivate /
mount --bind "$fixture/.ssh" "$home/.ssh"
ip link set lo up
/usr/sbin/sshd -t -f "$fixture/sshd_config"
/usr/sbin/sshd -f "$fixture/sshd_config" -E "$fixture/sshd.log"
# Run the actual ignored Rust test as the runner, not root. The cache and
# toolchain were prepared by the earlier gates; no external network is needed.
environment=("HOME=$home" "USER=$user" "LOGNAME=$user" "PATH=$path"
  "CARGO_HOME=$cargo_home" "RUSTUP_HOME=$rustup_home" "CARGO_TARGET_DIR=$target_dir"
  CARGO_NET_OFFLINE=true "TMPDIR=$fixture/tmp" "SSH_AUTH_SOCK=$fixture/agent.sock"
  APOLLO_FIXTURE_API_KEY=synthetic-ci-fixture NPM_TOKEN=apollo-synthetic-npm
  APOLLO_OFFICE_REAL_SSH=1 "APOLLO_OFFICE_SSH_CONTROL_DIR=$fixture")
if [[ -n "$toolchain" ]]; then environment+=("RUSTUP_TOOLCHAIN=$toolchain"); fi
if [[ -n "$incremental" ]]; then environment+=("CARGO_INCREMENTAL=$incremental"); fi
# Do not inherit SSH_AGENT_PID, GITHUB_TOKEN, provider credentials or proxies.
# The agent and server belong to this namespace; no host PID is ever killed.
setpriv --reuid "$uid" --regid "$gid" --clear-groups -- env -i "${environment[@]}" bash -c '
  set -euo pipefail
  cd "$1"
  ssh-agent -a "$SSH_AUTH_SOCK" -s >/dev/null
  ssh-add "$2/client"
  # Positive control: the fixture actually forwards all synthetic credentials.
  ssh -o BatchMode=yes apollo-ci-ssh '\''test -n "$SSH_AUTH_SOCK" && test "$APOLLO_FIXTURE_API_KEY" = synthetic-ci-fixture && test "$NPM_TOKEN" = apollo-synthetic-npm'\''
  bash quality/run_required_rust_test.sh sh::t::real_ssh_worker_transport
' _ "$root" "$fixture"
