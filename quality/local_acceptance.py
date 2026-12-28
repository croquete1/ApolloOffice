"""Run selected Apollo acceptance checks locally. Never publish GitHub statuses."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timedelta, timezone

ROOT = Path(__file__).resolve().parents[1]
# Only execute the reviewed shell blocks. A workflow change requires review here too.
WORKFLOW_SHA256 = "1205827ae92df7f6b88d6374f60239bae7c48f0adf40515f2f8baedaa5d83d95"
STEPS = {
    "firefox": "Private dashboard TLS and tunnel loss in Firefox",
    "docker": "Real Docker worker lifecycle (isolated hosted runner)",
    "ssh": "Real SSH worker transport (isolated loopback)",
}
PROFILES = ("chromium", *STEPS)


def git(*args):
    return subprocess.check_output(
        ["git", "--no-replace-objects", *args], cwd=ROOT, text=True
    ).strip()


def check_checkout(expected):
    if not re.fullmatch("[0-9a-f]{40}", expected) or git("rev-parse", "HEAD") != expected:
        raise ValueError("Expected the approved full HEAD SHA")
    if git("status", "--porcelain", "--untracked-files=all"):
        raise ValueError("Use a clean checkout")


def shell_block(source, profile):
    if hashlib.sha256(source.encode()).hexdigest() != WORKFLOW_SHA256:
        raise ValueError("Workflow changed. Review the commands before updating the pin.")
    block = source.split("      - name: " + STEPS[profile] + "\n")[1]
    block = block.split("\n      - name:", 1)[0]
    if profile == "ssh":
        if "        run: bash quality/ci_ssh_acceptance.sh\n" not in block:
            raise ValueError("Missing SSH command")
        return "bash quality/ci_ssh_acceptance.sh"
    lines = block.split("        run: |\n")[1].splitlines()
    return "\n".join(line[10:] for line in lines if line.startswith("          "))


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
    env.update(PYTHONUTF8="1", RUNNER_TEMP=str(directory), APOLLO_OFFICE_BUILD_COMMIT=sha,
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
        minutes = {"docker": 240, "ssh": 10, "firefox": 5}[profile]
        cmd = ["timeout", "--kill-after=30s", f"{minutes}m", "bash", "-ec",
               shell_block(source, profile)]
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
                hashes[str(path.relative_to(directory))] = hashlib.file_digest(stream, "sha256").hexdigest()
    return hashes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sha", required=True)
    parser.add_argument("--evidence", required=True, type=Path)
    parser.add_argument("--profile", choices=PROFILES, action="append", required=True)
    parser.add_argument("--disposable-vm", action="store_true")
    args = parser.parse_args()
    if set(args.profile) & {"ssh", "docker"} and not args.disposable_vm:
        parser.error("Use a disposable Linux VM and confirm with --disposable-vm")
    check_checkout(args.sha)
    base = args.evidence.resolve()
    if base.is_relative_to(ROOT):
        parser.error("Evidence must be outside the checkout")
    base.mkdir(mode=0o700, parents=True, exist_ok=True)
    directory = Path(tempfile.mkdtemp(prefix=args.sha + "-", dir=base))
    print(directory, flush=True)
    source = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    statuses = dict.fromkeys(PROFILES, "NOT_RUN")
    for profile in dict.fromkeys(args.profile):
        check_checkout(args.sha)
        try:
            run_profile(profile, directory, source, args.sha)
        except (OSError, ValueError, AssertionError, subprocess.SubprocessError) as error:
            statuses[profile] = "FAIL"
            print(profile, type(error).__name__, getattr(error, "returncode", ""), file=sys.stderr)
        else:
            statuses[profile] = "PASS"
        print(profile, statuses[profile], flush=True)
    check_checkout(args.sha)
    now = datetime.now(timezone.utc)
    report = dict(sha=args.sha, profiles=statuses, platform=sys.platform,
                  finished=now.isoformat(), retain_until=(now + timedelta(days=30)).isoformat(),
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
