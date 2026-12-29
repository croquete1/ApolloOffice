"""Run selected Apollo acceptance checks locally. Never publish GitHub statuses."""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timedelta, timezone

from operational_json import loads

ROOT = Path(__file__).resolve().parents[1]
# Only execute the reviewed shell blocks. A workflow change requires review here too.
WORKFLOW_SHA256 = "c9adf829721ddda0c0844629e5a2114d4614122d4c7da67d71de3123f3133d85"
STEPS = {
    "release": ("Release build", "Embedded release resources"),
    "process": "Process acceptance (seven isolated Linux suites)",
    "firefox": "Private dashboard TLS and tunnel loss in Firefox",
    "docker": "Real Docker worker lifecycle (isolated hosted runner)",
    "ssh": "Real SSH worker transport (isolated loopback)",
}
PROFILES = ("chromium", *STEPS)
PRIVILEGED = {"process", "ssh", "docker"}
MINUTES = {"release": 50, "process": 25, "firefox": 5, "docker": 240, "ssh": 10}
RETENTION_DAYS = 30
# Every workflow step has an explicit class. A new or renamed step fails the
# coverage test until somebody decides how a local executor must run it.
COVERAGE = {
    "actions/checkout": "setup",
    "Confirm exact CI checkout": "required",
    "Control Room frontend tests (Node.js)": "required",
    "Read pinned development toolchain": "required",
    "dtolnay/rust-toolchain": "setup",
    "Confirm development toolchain": "required",
    "Rustfmt": "required",
    "Independent acceptance and optional adapter tests": "linux",
    "Swatinem/rust-cache": "cache",
    "Dependency advisories (RustSec)": "linux",
    "Clippy": "linux",
    "Rust tests (bounded execution)": "required",
    "Release build": "required",
    "Embedded release resources": "required",
    "Process acceptance (seven isolated Linux suites)": "linux",
    "Control Room browser smoke test (Chromium)": "linux",
    "Private dashboard TLS and tunnel loss in Firefox": "linux",
    "Upload Control Room visual reference": "artifact",
    "Real Docker worker lifecycle (isolated hosted runner)": "linux",
    "Real SSH worker transport (isolated loopback)": "linux",
    "Retain Docker security evidence": "artifact",
    "P4 release A/B acceptance (isolated network)": "conditional",
}


def workflow_steps(source):
    """List every step in order, named steps by name and the others by action."""
    names = re.findall(r"(?m)^      - (?:name|uses): ([^@#\n]+)", source)
    if len(names) != len(re.findall(r"(?m)^      - ", source)):
        raise ValueError("Workflow step without a name or action")
    return [name.strip() for name in names]


def git(*args):
    return subprocess.check_output(
        ["git", "--no-replace-objects", *args], cwd=ROOT, text=True
    ).strip()


def check_checkout(expected):
    if not re.fullmatch("[0-9a-f]{40}", expected) or git("rev-parse", "HEAD") != expected:
        raise ValueError("Expected the approved full HEAD SHA")
    if git("status", "--porcelain", "--untracked-files=all"):
        raise ValueError("Use a clean checkout")


def step_block(source, name):
    block = source.split("      - name: " + name + "\n")[1]
    block = re.split(r"\n      - (?:name|uses):", block, maxsplit=1)[0]
    head, separator, body = block.partition("        run: ")
    if not separator:
        raise ValueError("Missing command in " + name)
    if not body.startswith("|\n"):
        return body.split("\n", 1)[0]
    lines = body.splitlines()[1:]
    return "\n".join(line[10:] for line in lines if line.startswith("          "))


def shell_block(source, profile):
    if hashlib.sha256(source.encode()).hexdigest() != WORKFLOW_SHA256:
        raise ValueError("Workflow changed. Review the commands before updating the pin.")
    names = STEPS[profile]
    names = (names,) if isinstance(names, str) else names
    # Separate subshells keep the options and traps of each step independent.
    return "\n".join("(\n" + step_block(source, name) + "\n)" for name in names) \
        if len(names) > 1 else step_block(source, names[0])


def release_identity(sha):
    from check_release_identity import verify

    return verify((ROOT / "target/release/apollo-office").resolve(strict=True), sha)


def check_artifacts(directory, profile):
    if profile == "chromium":
        from browser_smoke import validate_png

        for name, size in (("desktop", (1656, 1146)), ("mobile", (390, 844))):
            validate_png(directory / "visual-reference" / f"{name}-active.png", size)
    if profile == "docker":
        reports = directory / "worker-trivy"
        for name in ("source", "image", "xdo", "rust", "inventory", "result", "independent"):
            path = reports / f"{name}.json"
            if not path.is_file() or path.is_symlink() or not path.stat().st_size:
                raise ValueError(f"Missing evidence {name}")


def run_profile(profile, directory, source, sha):
    env = {key: os.environ[key] for key in (
        "PATH", "HOME", "USERPROFILE", "SystemRoot", "TEMP", "TMP", "LANG",
        "CARGO_HOME", "RUSTUP_HOME", "CARGO_NET_OFFLINE", "CHROME_BIN",
    ) if key in os.environ}
    env.update(PYTHONUTF8="1", RUNNER_TEMP=str(directory), RUNNER_OS="Linux", GITHUB_SHA=sha,
               APOLLO_OFFICE_BUILD_COMMIT=sha,
               CARGO_PROFILE_DEV_DEBUG="line-tables-only",
               CARGO_PROFILE_TEST_DEBUG="line-tables-only",
               RUSTUP_TOOLCHAIN=(ROOT / "quality/rust-version.txt").read_text().strip())
    if profile == "chromium":
        shots = directory / "visual-reference"
        cmd = [sys.executable, "quality/browser_smoke.py", "--screenshot",
               str(shots / "desktop-active.png"), "--mobile-screenshot",
               str(shots / "mobile-active.png")]
    else:
        if not sys.platform.startswith("linux") or os.getuid() == 0:
            raise ValueError("Requires a non-root Linux user")
        if profile == "firefox" and not all(map(shutil.which, ("firefox", "certutil"))):
            raise ValueError("Install Firefox and libnss3-tools first")
        if profile == "ssh" and not os.access("/usr/sbin/sshd", os.X_OK):
            raise ValueError("Install openssh-server first")
        if profile == "docker":
            env.update(APOLLO_OFFICE_REAL_DOCKER="1",
                       APOLLO_OFFICE_CONTAINER=f"apollo-ci-{secrets.randbits(64)}-1")
        if profile == "process":
            # Never exercise an executable built for another commit.
            release_identity(sha)
        cmd = ["timeout", "--kill-after=30s", f"{MINUTES[profile]}m", "bash", "-ec",
               shell_block(source, profile)]
    with tempfile.TemporaryDirectory(prefix=".apollo-", dir=Path.home()) if profile == "ssh" \
            else contextlib.nullcontext() as short:
        if short:
            # The SSH agent socket has a 107-byte path limit. This also keeps the
            # temporary keys out of the evidence folder.
            env["RUNNER_TEMP"] = short
        with (directory / f"{profile}.log").open("xb") as log:
            subprocess.run(cmd, check=True, cwd=ROOT, env=env, stdout=log, stderr=subprocess.STDOUT,
                           timeout=600 if profile == "chromium" else None)
    check_artifacts(directory, profile)


def inventory(directory):
    hashes = {}
    for path in directory.rglob("*"):
        if path.is_symlink() or not (path.is_dir() or path.is_file()):
            raise ValueError("Unexpected artifact type")
        if path.is_file():
            with path.open("rb") as stream:
                hashes[path.relative_to(directory).as_posix()] = hashlib.file_digest(stream, "sha256").hexdigest()
    return hashes


def verify_evidence(directory, profiles, **expected):
    """Accept only intact evidence of this exact run identity with every profile passed."""
    path = directory / "manifest.json"
    if path.is_symlink() or not path.is_file():
        raise ValueError("Missing manifest")
    report = loads(path.read_text(encoding="utf-8"))
    for key, value in expected.items():
        if type(report.get(key)) is not type(value) or report[key] != value:
            raise ValueError(f"Evidence belongs to another run: {key}")
    if any(report["profiles"].get(profile) != "PASS" for profile in profiles):
        raise ValueError("A required profile did not pass")
    finished, until = (datetime.fromisoformat(report[key]) for key in ("finished", "retain_until"))
    if until - finished < timedelta(days=RETENTION_DAYS):
        raise ValueError("Retention below the minimum")
    found = inventory(directory)
    found.pop("manifest.json")
    if not found or found != report["sha256"]:
        raise ValueError("Evidence missing, changed or unexpected")
    if set(profiles) & {"release", "process"} and report["executable"]["source_commit"] != report["sha"]:
        raise ValueError("Executable built for another commit")
    return report


def previous_attempts(base, sha):
    return sum(path.is_dir() for path in base.glob(sha + "-*"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sha", required=True)
    parser.add_argument("--evidence", required=True, type=Path,
                        help="private folder for new runs, or one run folder with --verify")
    parser.add_argument("--verify", action="store_true", help="only check existing evidence")
    parser.add_argument("--repository", default="croquete1/ApolloOffice")
    parser.add_argument("--pr", type=int, default=0, help="pull request number, 0 for main")
    parser.add_argument("--profile", choices=PROFILES, action="append", required=True)
    parser.add_argument("--disposable-vm", action="store_true")
    args = parser.parse_args()
    if args.verify:
        try:
            verify_evidence(args.evidence.resolve(strict=True), args.profile, sha=args.sha,
                            repository=args.repository, pr=args.pr)
        except (OSError, KeyError, TypeError, ValueError) as error:
            print("INVALID", error, file=sys.stderr)
            return 1
        print("VERIFIED")
        return 0
    if set(args.profile) & PRIVILEGED and not args.disposable_vm:
        parser.error("Use a disposable Linux VM and confirm with --disposable-vm")
    check_checkout(args.sha)
    base = args.evidence.resolve()
    if base.is_relative_to(ROOT):
        parser.error("Evidence must be outside the checkout")
    base.mkdir(mode=0o700, parents=True, exist_ok=True)
    attempt = previous_attempts(base, args.sha) + 1
    directory = Path(tempfile.mkdtemp(prefix=args.sha + "-", dir=base))
    print(directory, flush=True)
    source = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    statuses = dict.fromkeys(PROFILES, "NOT_RUN")
    executable = None
    for profile in dict.fromkeys(args.profile):
        check_checkout(args.sha)
        try:
            run_profile(profile, directory, source, args.sha)
            if profile in ("release", "process"):
                executable = release_identity(args.sha)
        except (OSError, ValueError, AssertionError, subprocess.SubprocessError) as error:
            statuses[profile] = "FAIL"
            print(profile, type(error).__name__, getattr(error, "returncode", ""), file=sys.stderr)
        else:
            statuses[profile] = "PASS"
        print(profile, statuses[profile], flush=True)
    check_checkout(args.sha)
    now = datetime.now(timezone.utc)
    report = dict(repository=args.repository, pr=args.pr, sha=args.sha, attempt=attempt,
                  platform=sys.platform, machine=platform.machine(), profiles=statuses,
                  executable=executable, workflow_sha256=WORKFLOW_SHA256, finished=now.isoformat(),
                  retain_until=(now + timedelta(days=RETENTION_DAYS)).isoformat(),
                  sha256=inventory(directory))
    pending = directory / ".pending"
    with pending.open("x", encoding="utf-8") as stream:
        json.dump(report, stream, indent=2, sort_keys=True)
    pending.replace(directory / "manifest.json")
    return int(any(statuses[p] != "PASS" for p in args.profile))


if __name__ == "__main__":
    if os.name == "posix":
        os.umask(0o077)
    sys.exit(main())
