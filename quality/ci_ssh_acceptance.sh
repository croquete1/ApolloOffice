#!/usr/bin/env bash
# Real SSH acceptance: no writes to the runner's SSH configuration or agent.
set -euo pipefail
[[ $# == 0 && $(id -u) != 0 ]] || { echo 'expected non-root CI runner' >&2; exit 2; }
root="$(cd -- "$(dirname -- "$0")/.." && pwd -P)"
uid=$(id -u)
gid=$(id -g)
user=$(id -un)
[[ "$user" =~ ^[a-zA-Z0-9_.-]+$ ]] || exit 2
# Preserve only the explicit Cargo profile switch across the clean environment.
# Reject invalid values before creating the fixture or invoking sudo.
incremental=${CARGO_INCREMENTAL-}
if [[ ${CARGO_INCREMENTAL+x} && "$incremental" != 0 && "$incremental" != 1 ]]; then
  echo 'invalid CARGO_INCREMENTAL' >&2
  exit 2
fi
home=${HOME:?}
[[ -d "$home" && ! -L "$home" && ! -L "$home/.ssh" ]] || exit 2
fixture=$(mktemp -d "${RUNNER_TEMP:?}/apollo-ssh.XXXXXX")
created_ssh=0
cleanup() {
  local status=$?
  trap - EXIT
  if ! rm -rf -- "$fixture" || [[ -e "$fixture" || -L "$fixture" ]]; then
    echo 'CI SSH fixture cleanup failed' >&2
    if (( status == 0 )); then status=1; fi
  fi
  if (( created_ssh )); then
    # Never remove files someone else put in a newly created mount point.
    if ! rmdir -- "$home/.ssh"; then
      echo 'CI SSH mount point cleanup failed' >&2
      if (( status == 0 )); then status=1; fi
    fi
  fi
  exit "$status"
}
trap cleanup EXIT
if [[ ! -e "$home/.ssh" ]]; then
  mkdir -m 700 -- "$home/.ssh"
  created_ssh=1
fi
[[ -d "$home/.ssh" && ! -L "$home/.ssh" ]] || exit 2
mkdir -m 700 -- "$fixture/.ssh" "$fixture/tmp"
ssh-keygen -q -t ed25519 -N '' -f "$fixture/host"
ssh-keygen -q -t ed25519 -N '' -f "$fixture/client"
cp "$fixture/client.pub" "$fixture/authorized_keys"
chmod 600 "$fixture/authorized_keys"
printf '[127.0.0.1]:22222 %s\n' "$(cat "$fixture/host.pub")" > "$fixture/known_hosts"
cat > "$fixture/sshd_config" <<CONFIG
Port 22222
ListenAddress 127.0.0.1
HostKey "$fixture/host"
PidFile "$fixture/sshd.pid"
AuthorizedKeysFile "$fixture/authorized_keys"
PasswordAuthentication no
KbdInteractiveAuthentication no
PubkeyAuthentication yes
AuthenticationMethods publickey
PermitRootLogin no
AllowUsers $user
UsePAM yes
AllowAgentForwarding yes
AcceptEnv APOLLO_FIXTURE_API_KEY NPM_TOKEN
CONFIG
cat > "$fixture/.ssh/config" <<CONFIG
Host apollo-ci-ssh
  HostName 127.0.0.1
  Port 22222
  User $user
  IdentityFile "$fixture/client"
  IdentitiesOnly yes
  UserKnownHostsFile "$fixture/known_hosts"
  StrictHostKeyChecking yes
  ForwardAgent yes
  SendEnv APOLLO_FIXTURE_API_KEY NPM_TOKEN
CONFIG
chmod 600 "$fixture/.ssh/config"
if [[ ! -x /usr/sbin/sshd ]]; then
  sudo apt-get update
  sudo apt-get install -y openssh-server
fi
sudo mkdir -p /run/sshd
# Kill namespace PID 1 on cancellation; all its detached children then die.
# Mount and network namespaces ensure neither host SSH config nor port is shared.
sudo timeout --kill-after=10s 600s \
  unshare --net --pid --fork --kill-child --mount --propagation private --mount-proc -- \
  bash "$root/quality/ci_ssh_namespace.sh" "$fixture" "$home" "$uid" "$gid" "$user" \
  "$PATH" "${CARGO_HOME:-$home/.cargo}" "${RUSTUP_HOME:-$home/.rustup}" \
  "$root" "${RUSTUP_TOOLCHAIN:-}" "${CARGO_TARGET_DIR:-$root/target}" "$incremental"
