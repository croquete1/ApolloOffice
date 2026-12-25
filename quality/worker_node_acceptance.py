"""Additional F01 checks on the disposable Docker worker created by CI."""
import os
from pathlib import Path
import re
import shlex
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def docker_inspect(*args):
    return subprocess.run(["docker", *args], text=True, check=True,
                          capture_output=True, timeout=30).stdout.strip()


def shell_constant(path, name):
    source = (ROOT / path).read_text(encoding="utf-8")
    matches = re.findall(r'const ' + re.escape(name) + r': &str = r#"(.*?)"#;', source, re.S)
    if len(matches) != 1:
        raise ValueError(f"Expected one shell constant: {name}")
    return matches[0]


def worker_image_size(name):
    """Measure the image actually used by the disposable container."""
    image_id = worker_image_id(name)
    size = docker_inspect("image", "inspect", "-f", "{{.Size}}", image_id)
    if not re.fullmatch(r"[1-9][0-9]{0,15}", size):
        raise RuntimeError("Unexpected worker image size")
    return int(size)


def worker_image_id(name):
    image_id = docker_inspect("inspect", "-f", "{{.Image}}", name)
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", image_id):
        raise RuntimeError("Unexpected worker image ID")
    return image_id


def mount_posthook_acceptance(name, image_id):
    """Prove failed helpers cannot mutate a mount target in the real image."""
    if not re.fullmatch(r"apollo-ci-[0-9]+-[0-9]+", name):
        raise ValueError("Unexpected disposable worker name")
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", image_id):
        raise ValueError("Unexpected immutable worker image ID")
    probe_name = name + "-util-linux"
    script = r'''set -eu
assert_equal() {
    label=$1 expected=$2 actual=$3
    if [ "$actual" != "$expected" ]; then
        printf 'assertion failed: %s expected=%s actual=%s\n' "$label" "$expected" "$actual" >&2
        exit 1
    fi
}
assert_equal 'mount is SUID root' '4755:0:0' "$(stat -c '%a:%u:%g' /usr/bin/mount)"
cp /usr/bin/id /tmp/apollo-suid-id
chown 0:0 /tmp/apollo-suid-id
chmod 4755 /tmp/apollo-suid-id
assert_equal 'SUID is honored' '0' "$(setpriv --reuid=65534 --regid=65534 --clear-groups /tmp/apollo-suid-id -u)"
mkdir -p /srv/apollo-util-linux-target
: > /srv/apollo-util-linux-source
chown 0:0 /srv/apollo-util-linux-target /srv/apollo-util-linux-source
chmod 0755 /srv/apollo-util-linux-target
target_before=$(stat -c '%d:%i:%u:%g:%a' /srv/apollo-util-linux-target)
cat > /sbin/mount.apollofail <<'HELPER'
#!/bin/sh
printf '%s:%s\n' "$(id -ru)" "$(id -u)" > /tmp/apollo-util-linux-failed-helper-ran
exit 1
HELPER
chmod 0755 /sbin/mount.apollofail
printf '%s\n' '/srv/apollo-util-linux-source /srv/apollo-util-linux-target apollofail user,noauto,nosuid,nodev,noexec,X-mount.owner=65534,X-mount.group=65534,X-mount.mode=0700 0 0' > /etc/fstab
chown 0:0 /etc/fstab
chmod 0644 /etc/fstab
if setpriv --reuid=65534 --regid=65534 --clear-groups /usr/bin/mount /srv/apollo-util-linux-target; then
    status=0
else
    status=$?
fi
assert_equal 'failed helper status' '1' "$status"
assert_equal 'failed helper ran without privilege' '65534:65534' "$(cat /tmp/apollo-util-linux-failed-helper-ran)"
if /usr/bin/mountpoint -q /srv/apollo-util-linux-target; then
    printf '%s\n' 'assertion failed: failed helper created a mount' >&2
    exit 1
fi
target_state=$(stat -c '%u:%g:%a' /srv/apollo-util-linux-target)
assert_equal 'failed helper leaves physical target unchanged' '0:0:755' "$target_state"
assert_equal 'failed helper preserves target inode' "$target_before" "$(stat -c '%d:%i:%u:%g:%a' /srv/apollo-util-linux-target)"
printf 'failed_helper status=%s target=%s\n' "$status" "$target_state"
chown 0:0 /srv/apollo-util-linux-target
chmod 0755 /srv/apollo-util-linux-target
cat > /sbin/mount.apollosuccess <<'HELPER'
#!/bin/sh
printf '%s:%s\n' "$(id -ru)" "$(id -u)" > /tmp/apollo-util-linux-success-helper-ran
exit 0
HELPER
chmod 0755 /sbin/mount.apollosuccess
printf '%s\n' '/srv/apollo-util-linux-source /srv/apollo-util-linux-target apollosuccess user,noauto,nosuid,nodev,noexec,X-mount.owner=65534,X-mount.group=65534,X-mount.mode=0700 0 0' > /etc/fstab
if setpriv --reuid=65534 --regid=65534 --clear-groups /usr/bin/mount /srv/apollo-util-linux-target; then
    status=0
else
    status=$?
fi
assert_equal 'successful helper status' '0' "$status"
assert_equal 'successful helper ran without privilege' '65534:65534' "$(cat /tmp/apollo-util-linux-success-helper-ran)"
target_state=$(stat -c '%u:%g:%a' /srv/apollo-util-linux-target)
assert_equal 'successful helper applies the requested post-hook' '65534:65534:700' "$target_state"
printf 'successful_helper status=%s target=%s\n' "$status" "$target_state"
printf '%s\n' 'CVE-2026-76642: failed helper preserved target; successful helper post-hook passed'
'''
    result = subprocess.run(
        ["docker", "run", "--rm", "--name", probe_name, "--network", "none",
         "--security-opt", "no-new-privileges=false", image_id,
         "/bin/sh", "-ec", script],
        text=True, capture_output=True, timeout=90,
    )
    if result.returncode != 0:
        raise RuntimeError(
            "util-linux mount post-hook acceptance failed: "
            f"exit={result.returncode}; stdout={result.stdout[-2000:]!r}; "
            f"stderr={result.stderr[-2000:]!r}"
        )
    if "CVE-2026-76642: failed helper preserved target; successful helper post-hook passed" not in result.stdout:
        raise RuntimeError("util-linux mount post-hook acceptance did not report completion")
    print(result.stdout.strip(), flush=True)


def python_security_acceptance(image_id):
    """Exercise Python TLS checks and tar extraction in the final image."""
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", image_id):
        raise ValueError("Unexpected immutable worker image ID")
    script = r'''import io
import pathlib
import ssl
import subprocess
import tarfile
import tempfile

version = subprocess.run(
    ["dpkg-query", "-W", "-f=${Version}", "libpython3.13-minimal"],
    check=True, capture_output=True, text=True,
).stdout.strip()
if version != "3.13.5-2+deb13u5+apollo1":
    raise RuntimeError(f"unexpected patched Python package version: {version}")

context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
context.check_hostname = True
incoming, outgoing = ssl.MemoryBIO(), ssl.MemoryBIO()
try:
    context.wrap_bio(incoming, outgoing, server_hostname=None)
except ValueError:
    pass
else:
    raise RuntimeError("CVE-2026-19553: missing server_hostname was accepted")

incoming, outgoing = ssl.MemoryBIO(), ssl.MemoryBIO()
client = context.wrap_bio(incoming, outgoing, server_hostname="worker.example")
if not isinstance(client, ssl.SSLObject):
    raise RuntimeError("valid server_hostname control failed")
print("CVE-2026-19553: hostname required; valid hostname accepted")

with tempfile.TemporaryDirectory() as temporary:
    root = pathlib.Path(temporary)
    (root / "escape").write_text("outside-marker", encoding="utf-8")
    archive_data = io.BytesIO()
    with tarfile.open(fileobj=archive_data, mode="w") as archive:
        entry = tarfile.TarInfo("a/escape")
        entry.size = 5
        archive.addfile(entry, io.BytesIO(b"decoy"))
        link = tarfile.TarInfo("a/b/s")
        link.type = tarfile.SYMTYPE
        link.linkname = "../escape"
        archive.addfile(link)
        link = tarfile.TarInfo("s")
        link.type = tarfile.LNKTYPE
        link.linkname = "a/b/s"
        archive.addfile(link)
    destination = root / "dest"
    destination.mkdir()
    with tarfile.open(fileobj=io.BytesIO(archive_data.getvalue()), mode="r:") as archive:
        archive.extractall(destination, filter="data")
    target = destination / "s"
    if target.is_symlink() or target.read_bytes() != b"decoy":
        raise RuntimeError("CVE-2026-82049: hard link to symlink escaped the destination")

    legitimate = io.BytesIO()
    with tarfile.open(fileobj=legitimate, mode="w") as archive:
        payload = b"positive-control"
        entry = tarfile.TarInfo("file")
        entry.size = len(payload)
        archive.addfile(entry, io.BytesIO(payload))
        link = tarfile.TarInfo("link")
        link.type = tarfile.LNKTYPE
        link.linkname = "file"
        archive.addfile(link)
    positive = root / "positive"
    positive.mkdir()
    with tarfile.open(fileobj=io.BytesIO(legitimate.getvalue()), mode="r:") as archive:
        archive.extractall(positive, filter="data")
    if (positive / "link").read_bytes() != b"positive-control":
        raise RuntimeError("regular hard-link control failed")
print("CVE-2026-82049: symlink escape blocked; regular hard link preserved")
'''
    result = subprocess.run(
        ["docker", "run", "--rm", "--network", "none", "--user", "65534:65534",
         "-i", image_id, "python3", "-"],
        input=script, text=True, capture_output=True, timeout=90,
    )
    if result.returncode != 0:
        raise RuntimeError(
            "Python security acceptance failed: "
            f"exit={result.returncode}; stdout={result.stdout[-2000:]!r}; "
            f"stderr={result.stderr[-2000:]!r}"
        )
    for marker in (
        "CVE-2026-19553: hostname required; valid hostname accepted",
        "CVE-2026-82049: symlink escape blocked; regular hard link preserved",
    ):
        if marker not in result.stdout:
            raise RuntimeError(f"Python security acceptance did not report: {marker}")
    print(result.stdout.strip(), flush=True)


def run_acceptance():
    name = os.environ.get("APOLLO_OFFICE_CONTAINER", "")
    if os.environ.get("APOLLO_OFFICE_REAL_DOCKER") != "1" or not re.fullmatch(r"apollo-ci-[0-9]+-[0-9]+", name):
        raise SystemExit("Requires an explicitly authorized disposable CI Docker worker")
    pre = shell_constant("src/sh.rs", "NODE_PRE")
    select = shell_constant("src/pipe_impl.rs", "NODE_VERSION_SELECTION")

    def execute(script):
        return subprocess.run(["docker", "exec", "-i", name, "bash", "-s"],
                              input=script, text=True, check=True, capture_output=True, timeout=90).stdout

    # Real proof: the build-only npm cache is absent, but the installed
    # tools still run. Do not warm the persistent per-job npm cache here.
    execute('set -eu\n'
            'test ! -e /tmp/apollo-image-npm-cache\n'
            'test ! -L /tmp/apollo-image-npm-cache\n'
            'pnpm --version\n'
            'yarn --version\n'
            'python3 -m pytest --version\n')
    print(f"CI Docker worker image size_bytes={worker_image_size(name)}", flush=True)
    image_id = worker_image_id(name)
    mount_posthook_acceptance(name, image_id)
    python_security_acceptance(image_id)
    root = execute("set -eu; mktemp -d /work/apollo-f01-node.XXXXXXXX\n").strip()
    if not re.fullmatch(r"/work/apollo-f01-node\.[a-zA-Z0-9]{8}", root):
        raise RuntimeError("Unexpected fixture directory")
    fixture = shlex.quote(root)
    try:
        execute(f"set -eu\ncd {fixture}\nmkdir versioned invalid default\nprintf '20.19.0\\n' > versioned/.node-version\nprintf 'invalid version!\\n' > invalid/.node-version\n")
        # The real lifecycle step has already installed Node 20. Do not install
        # another version or mutate fnm's shared default in this acceptance test.
        execute(pre + f"\nset -eu\ncd {fixture}/versioned\ntest \"$(node --version)\" = v20.19.0\ncd ../default\ntest \"$(node --version)\" = v24.24.0\n")
        execute(pre + f"\nset -eu\ncd {fixture}/invalid\ntest \"$(node --version)\" = v24.24.0\n"
                + f"if timeout 30s bash -c {shlex.quote(select)}; then echo 'Invalid version accepted' >&2; exit 1; else status=$?; test \"$status\" -lt 124; fi\n"
                + "test \"$(node --version)\" = v24.24.0\n")
        setup = 'set -eu; fnm use --silent-if-unchanged 20.19.0; hash -r; test "$(node --version)" = v20.19.0'
        execute(pre + f"\nset -eu\ncd {fixture}/default\nbash -c {shlex.quote(setup)}\n")
        # A new worker shell must not inherit the setup's per-shell override.
        execute(pre + f"\nset -eu\ncd {fixture}/default\ntest \"$(node --version)\" = v24.24.0\n")
    finally:
        execute(f"set -eu\nrm -rf -- {fixture}\n")
    print("F01: Node 20, Node 24, invalid version and isolated setup checks passed")


if __name__ == "__main__":
    run_acceptance()
