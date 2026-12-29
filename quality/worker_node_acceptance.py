"""Additional F01 checks on the disposable Docker worker created by CI."""
import os
from pathlib import Path
import re
import shlex
import subprocess
import tempfile

from worker_docker import run_docker
from worker_evidence import WORKER_TOOLS, decode, require

ROOT = Path(__file__).resolve().parents[1]


def docker_inspect(*args):
    return run_docker(args, text=True, check=True, capture_output=True, timeout=30).stdout.strip()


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
    # Wolfi ships no mount helper. Require its absence, including aliases
    # and BusyBox applets, and reject privileged executables anywhere on disk.
    script = r'''set -eu
grep -Fx ID=wolfi /etc/os-release
test "$(apk --no-network --no-cache info -v --installed util-linux)" = util-linux-2.42.4-r4
test "$(id -u)" = 0
test "$(stat -c '%u:%g:%a' /usr/libexec/Xorg.wrap)" = 0:0:755
test -x /usr/bin/busybox
for binary in mount umount; do
    if command -v "$binary"; then exit 1; fi
    if busybox "$binary" --help > /tmp/command 2>&1; then exit 1; fi
    grep -F 'applet not found' /tmp/command
done
busybox --list > /tmp/applets
grep -Fx mountpoint /tmp/applets
if grep -Ex 'mount|umount|wget|ssh' /tmp/applets; then exit 1; fi
find / -xdev -type f \( -perm -4000 -o -perm -2000 -o \( -perm /111 \( -name mount -o -name umount -o -name 'mount.*' \) \) \) > /tmp/matches
test ! -s /tmp/matches
test ! -e /bin/mount && test ! -e /usr/bin/mount
touch /tmp/control
chmod 4755 /tmp/control
test "$(find /tmp -type f -perm -4000)" = /tmp/control
printf '%s\n' 'CVE-2026-76642: no mount, helper, SUID or SGID executable'
'''
    result = run_docker(
        ["run", "--rm", "--name", probe_name, "--network", "none",
         "--read-only", "--security-opt", "no-new-privileges", "--cap-drop=ALL",
         "--user", "0:0", "--cap-add=DAC_OVERRIDE", "--tmpfs", "/tmp:nosuid,nodev,noexec,size=8m",
         image_id, "/bin/sh", "-ec", script],
        text=True, capture_output=True, timeout=90,
    )
    if result.returncode or "CVE-2026-76642: no mount, helper, SUID or SGID executable" not in result.stdout:
        raise RuntimeError(f"mount exposure check failed: {result.returncode} {result.stderr[-2000:]!r}")
    print(result.stdout.strip(), flush=True)


def python_security_acceptance(image_id):
    """Exercise Python TLS checks and tar extraction in the final image."""
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", image_id):
        raise ValueError("Unexpected immutable worker image ID")
    script = r'''import gc
import html.parser
import io
import os
import pathlib
import ssl
import subprocess
import tarfile
import tempfile
import weakref
import xml.parsers.expat as pyexpat

version = subprocess.run(
    ["apk", "--no-network", "--no-cache", "info", "-v", "--installed", "python-3.13-base"],
    check=True, capture_output=True, text=True,
).stdout.strip()
if version != "python-3.13-base-3.13.18_git20261228-r0":
    raise RuntimeError(f"unexpected patched Python package version: {version}")

class CountingHTMLParser(html.parser.HTMLParser):
    def __init__(self):
        super().__init__()
        self.goahead_calls = 0
        self.comments = []

    def goahead(self, end):
        self.goahead_calls += 1
        return super().goahead(end)

    def handle_comment(self, data):
        self.comments.append(data)

parser = CountingHTMLParser()
parser.feed("<!--")
chunk = "x" * 8
for _ in range(10_000):
    parser.feed(chunk)
parser.feed("-->")
parser.close()
if parser.goahead_calls > 32 or parser.comments != [chunk * 10_000]:
    raise RuntimeError(
        "CVE-2026-15308: incremental HTML parsing rescanned or lost data"
    )
print("CVE-2026-15308: bounded incremental rescans; comment preserved")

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
    cert = root / "certificate.pem"
    key = root / "private-key.pem"
    subprocess.run(
        [
            "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
            "-days", "1", "-subj", "/CN=worker.example",
            "-keyout", str(key), "-out", str(cert),
        ],
        check=True, capture_output=True, timeout=30,
    )
    client_context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    client_context.check_hostname = False
    client_context.verify_mode = ssl.CERT_NONE
    client_context.minimum_version = ssl.TLSVersion.TLSv1_3
    leaf_context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    leaf_context.minimum_version = ssl.TLSVersion.TLSv1_3
    leaf_context.load_cert_chain(cert, key)
    calls = []

    def make_server():
        dispatch_context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        dispatch_context.minimum_version = ssl.TLSVersion.TLSv1_3
        dispatch_context.load_cert_chain(cert, key)
        dispatch_context.set_ecdh_curve("secp384r1")

        def sni_callback(ssl_object, server_name, context):
            calls.append(server_name)
            ssl_object.context = leaf_context

        dispatch_context.sni_callback = sni_callback
        server_in, server_out = ssl.MemoryBIO(), ssl.MemoryBIO()
        server = dispatch_context.wrap_bio(
            server_in, server_out, server_side=True
        )
        return server, server_in, server_out, weakref.ref(dispatch_context)

    server, server_in, server_out, dispatch_ref = make_server()
    client_in, client_out = ssl.MemoryBIO(), ssl.MemoryBIO()
    client = client_context.wrap_bio(
        client_in, client_out, server_hostname="worker.example"
    )
    for _ in range(10):
        for ssl_object, outgoing_bio, incoming_bio in (
            (client, client_out, server_in),
            (server, server_out, client_in),
        ):
            try:
                ssl_object.do_handshake()
            except ssl.SSLWantReadError:
                pass
            if outgoing_bio.pending:
                incoming_bio.write(outgoing_bio.read())
    for ssl_object in (client, server):
        try:
            ssl_object.do_handshake()
        except ssl.SSLWantReadError:
            pass
    gc.collect()
    if dispatch_ref() is not None:
        raise RuntimeError("CVE-2026-19445: callback context stayed referenced")
    if not calls or calls[0] != "worker.example":
        raise RuntimeError("CVE-2026-19445: SNI callback did not run")
    if server.context is not leaf_context or client.cipher() is None:
        raise RuntimeError("CVE-2026-19445: TLS context switch failed")
print("CVE-2026-19445: released SNI context survived TLS 1.3 retry")

with tempfile.TemporaryDirectory() as temporary:
    root = pathlib.Path(temporary)
    probe_source = root / "expat_probe.c"
    probe_library = root / "libexpat_probe.so"
    probe_source.write_text(
        r"""#define _GNU_SOURCE
#include <dlfcn.h>
#include <expat.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <unistd.h>

typedef XML_Bool (*set_salt_fn)(XML_Parser, const uint8_t[16]);

XML_Bool XML_SetHashSalt16Bytes(XML_Parser parser, const uint8_t entropy[16]) {
    set_salt_fn original = (set_salt_fn)dlsym(RTLD_NEXT,
                                                "XML_SetHashSalt16Bytes");
    if (original == NULL) _exit(70);
    uint8_t combined = 0;
    for (size_t index = 0; index < 16; ++index) combined |= entropy[index];
    if (combined == 0) _exit(71);
    XML_Bool result = original(parser, entropy);
    if (result != XML_TRUE) _exit(75);
    const char *path = getenv("APOLLO_EXPAT_PROBE");
    if (path == NULL) _exit(72);
    int fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0600);
    if (fd < 0) _exit(73);
    if (write(fd, "x\n", 2) != 2) _exit(74);
    close(fd);
    return result;
}
""",
        encoding="utf-8",
    )
    subprocess.run(
        [
            "cc", "-shared", "-fPIC", "-Wall", "-Wextra", "-Werror",
            "-o", str(probe_library), str(probe_source), "-ldl",
            # The Wolfi extension loads Expat with local symbol scope.
            "-Wl,--no-as-needed", "-lexpat",
        ],
        check=True, capture_output=True, timeout=30,
    )
    probe_env = os.environ.copy()
    probe_env["LD_PRELOAD"] = str(probe_library)
    probe_cases = (
        (
            "pyexpat",
            "from xml.parsers import expat; "
            "p=expat.ParserCreate(); p.Parse('<root/>', True)",
        ),
        (
            "ElementTree",
            "from xml.etree import ElementTree; "
            "assert ElementTree.fromstring('<root/>').tag == 'root'",
        ),
    )
    for consumer, probe_code in probe_cases:
        marker = root / f"expat_calls_{consumer}"
        probe_env["APOLLO_EXPAT_PROBE"] = str(marker)
        subprocess.run(
            ["python3", "-c", probe_code], env=probe_env, check=True,
            capture_output=True, timeout=30,
        )
        if not marker.read_text(encoding="utf-8").splitlines():
            raise RuntimeError(
                f"CVE-2026-7210: {consumer} skipped 16-byte hash salt"
            )
if pyexpat.EXPAT_VERSION != "expat_2.11.0":
    raise RuntimeError(f"unexpected Expat runtime: {pyexpat.EXPAT_VERSION}")
print("CVE-2026-7210: pyexpat and ElementTree used 16-byte hash salt")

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
    result = run_docker(
        ["run", "--rm", "--network", "none", "--user", "65534:65534",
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
        "CVE-2026-15308: bounded incremental rescans; comment preserved",
        "CVE-2026-19445: released SNI context survived TLS 1.3 retry",
        "CVE-2026-19553: hostname required; valid hostname accepted",
        "CVE-2026-7210: pyexpat and ElementTree used 16-byte hash salt",
        "CVE-2026-82049: symlink escape blocked; regular hard link preserved",
    ):
        if marker not in result.stdout:
            raise RuntimeError(f"Python security acceptance did not report: {marker}")
    print(result.stdout.strip(), flush=True)


def verify_worker_cli(image_id):
    binary = ROOT / "target/release" / ("apollo-office.exe" if os.name == "nt" else "apollo-office")
    keys = ("SYSTEMROOT", "WINDIR", "PATH", "USERPROFILE", "HOME", "DOCKER_HOST",
            "TMP", "TEMP", "TMPDIR", "PROGRAMDATA", "PROGRAMFILES", "APPDATA", "LOCALAPPDATA")
    env = {key: os.environ[key] for key in keys if key in os.environ}
    env["APOLLO_OFFICE_WORKER_IMAGE_ID"] = image_id
    with tempfile.TemporaryDirectory() as work:
        data = Path(work) / "unused"
        result = subprocess.run([binary, "--data", data, "verify-worker"], cwd=work, env=env,
                                capture_output=True, timeout=90, check=True)
        require(not data.exists() and not result.stderr, "unexpected worker inspection side effect")
    report = decode(result.stdout)
    require(report["image_id"] == image_id and report["worker_tools"] == WORKER_TOOLS
            and report["architecture"] == docker_inspect("image", "inspect", "-f", "{{.Architecture}}", image_id)
            and report["linux_kernel"] == docker_inspect("info", "--format", "{{.KernelVersion}}")
            and report["docker_server"] == docker_inspect("info", "--format", "{{.ServerVersion}}")
            and report["cgroup_version"] == 2 and report["seccomp"] == "builtin"
            and type(report["cpus"]) is int and report["cpus"] > 0
            and type(report["memory_bytes"]) is int and report["memory_bytes"] >= 7 * 1024**3,
            "inconsistent Docker worker preflight")


def private_project_checks():
    # Exercise the actual embedded script separately from optional legacy fnm.
    script = (ROOT / "src/sh/private/toolchain.py").read_text(encoding="utf-8")
    return r"""set -eu
check_versions() {
    /usr/bin/python3 -I -S -c SCRIPT
}
reject() {
  if check_versions >out 2>&1; then exit 1; else test "$?" -eq 1; fi
    grep -q '^Private worker requires compatible' out
}
mkdir private-project
cd private-project
check_versions
printf 'v24.24.0\n' >.node-version
printf '24\n' >.nvmrc
printf '{"engines":{"node":">=24 <25","npm":"12","pnpm":"12.31.0","yarn":"1"}}\n' >package.json
check_versions
ln package.json alias
reject
rm alias
mv package.json manifest
ln -s manifest package.json
reject
rm package.json
mkfifo package.json
reject
rm package.json
mkdir package.json
reject
rmdir package.json
mv manifest package.json
truncate -s 1025 .nvmrc
reject
printf '24\n' >.nvmrc
printf '\377\n' >.node-version
reject
rm .node-version
printf '{"engines":{"node":">=25"}}\n' >package.json
reject
printf '{"engines":{"npm":"<12"}}\n' >package.json
reject
printf '{"devEngines":{"packageManager":{"name":"pnpm","version":"^11"}}}\n' >package.json
reject
printf '{}%*s' 1048574 '' >package.json
check_versions
printf ' ' >>package.json
reject
printf '{"packageManager":"pnpm@12.31.0"}\n' >package.json
check_versions
""".replace("SCRIPT", shlex.quote(script))


def run_acceptance():
    name = os.environ.get("APOLLO_OFFICE_CONTAINER", "")
    if os.environ.get("APOLLO_OFFICE_REAL_DOCKER") != "1" or not re.fullmatch(r"apollo-ci-[0-9]+-[0-9]+", name):
        raise SystemExit("Requires an explicitly authorized disposable CI Docker worker")
    pre = shell_constant("src/sh.rs", "NODE_PRE")
    select = shell_constant("src/pipe_impl.rs", "NODE_VERSION_SELECTION")

    def execute(script):
        # bash consumes LF even when the Docker client runs on Windows.
        return run_docker(["exec", "-i", name, "bash", "-s"],
                              input=script.encode("utf-8"), check=True, capture_output=True,
                              timeout=90).stdout.decode("utf-8")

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
    verify_worker_cli(image_id)
    mount_posthook_acceptance(name, image_id)
    python_security_acceptance(image_id)
    root = execute("set -eu; mktemp -d /work/apollo-f01-node.XXXXXXXX\n").strip()
    if not re.fullmatch(r"/work/apollo-f01-node\.[a-zA-Z0-9]{8}", root):
        raise RuntimeError("Unexpected fixture directory")
    fixture = shlex.quote(root)
    try:
        execute(f"cd {fixture} || exit 1\n" + private_project_checks())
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
