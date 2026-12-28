#!/usr/bin/env python3
"""Offline Linux signer for the private Windows/Linux distribution. No upload."""
import argparse
import base64
import hashlib
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from quality.operational_json import loads
from scripts.private_release import ASSETS, LINUX, MAX_SIZE, WINDOWS, digest, identity, validate

OPENSSL = "/usr/bin/openssl"
CLEAN_ENV = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}
ED25519_SPKI = bytes.fromhex("302a300506032b6570032100")


def local(path):
    if not path.is_absolute() or path.resolve(strict=True) != path:
        raise ValueError("use an absolute local path with no symlinks")
    return path


def regular(path, limit, private=False):
    local(path)
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError("a regular file is required")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
                or not 1 <= info.st_size <= limit or info.st_mode & 0o6000):
            raise ValueError("unsafe input file")
        if private and (info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) not in (0o400, 0o600)):
            raise ValueError("unsafe signing key permissions")
        return os.fdopen(fd, "rb")
    except BaseException:
        os.close(fd)
        raise


def call(args, work, descriptor, public=None, *, also=()):
    env = dict(CLEAN_ENV)
    if public is not None:
        env["APOLLO_OFFICE_UPDATE_PUBKEY"] = public
    return subprocess.run(args, cwd=work, env=env, stdin=subprocess.DEVNULL,
                          capture_output=True, timeout=90, check=True, pass_fds=(descriptor, *also)).stdout


def write(path, data, mode=0o600):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode)
    with os.fdopen(fd, "wb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())


def stage(source, stage_dir, expected):
    if {p.name for p in source.iterdir()} != ASSETS:
        raise ValueError("incorrect unsigned package inventory")
    for name in sorted(ASSETS):
        with regular(source / name, MAX_SIZE) as stream:
            payload = stream.read(MAX_SIZE + 1)
        if (not 0 < len(payload) <= MAX_SIZE
                or hashlib.sha256(payload).hexdigest() != expected[name]):
            raise ValueError("artifact differs from the independently selected digest")
        write(stage_dir / name, payload, 0o700 if name == LINUX else 0o600)


def sign_bytes(body, key_path, public, work):
    # Sign the validated bytes from an anonymous handle. Do not reopen an
    # operator-controlled input by name between validation and signing.
    with regular(key_path, 16384, private=True) as key, tempfile.TemporaryFile(dir=work) as statement:
        fd = key.fileno()
        key_file = f"/proc/self/fd/{fd}"
        der = call([OPENSSL, "pkey", "-in", key_file, "-pubout", "-outform", "DER"], work, fd)
        if der != ED25519_SPKI + bytes.fromhex(public):
            raise ValueError("signer differs from the independent Ed25519 key")
        statement.write(body)
        statement.seek(0)
        data = statement.fileno()
        signature = call([OPENSSL, "pkeyutl", "-sign", "-rawin", "-inkey", key_file,
                          "-in", f"/proc/self/fd/{data}"], work, fd, also=(data,))
    if len(signature) != 64:
        raise ValueError("incorrect signature size")
    return signature


def sign(args):
    if sys.platform != "linux" or not sys.flags.isolated:
        raise ValueError("use python3 -I on the offline Linux signer")
    identity(args.version, args.source_commit)
    expected = {WINDOWS: args.windows_sha256, LINUX: args.linux_sha256}
    public = os.environ.get("APOLLO_OFFICE_UPDATE_PUBKEY")
    if not all(map(digest, [public, args.verifier_sha256, *expected.values()])):
        raise ValueError("independent public key and all SHA-256 values required")
    key_path = local(Path(os.environ.get("APOLLO_SIGNING_KEY_FILE", "")))
    source = local(args.directory)
    verifier_path = local(args.verifier)
    target = args.destination
    parent = local(target.parent)
    if (not target.name or target.name == ".." or os.path.lexists(target) or parent.is_relative_to(source)
            or key_path.is_relative_to(ROOT) or key_path.is_relative_to(source)
            or verifier_path.is_relative_to(source)):
        raise ValueError("separate key, trusted verifier, input and new output directory required")
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix=".apollo-sign-", dir=parent) as tmp:
        work = Path(tmp)
        stage_dir = work / "package"
        stage_dir.mkdir(mode=0o700)
        stage(source, stage_dir, expected)
        with regular(verifier_path, MAX_SIZE) as verifier:
            if (os.fstat(verifier.fileno()).st_mode & 0o022 or
                    hashlib.file_digest(verifier, "sha256").hexdigest() != args.verifier_sha256):
                raise ValueError("untrusted verifier")
            tool = f"/proc/self/fd/{verifier.fileno()}"
            flags = ["--directory", str(stage_dir), "--version", args.version, "--source-commit", args.source_commit]
            body = call([tool, "release-manifest", *flags], work, verifier.fileno())
            if not 0 < len(body) <= 65536:
                raise ValueError("invalid private release manifest size")
            manifest = loads(body.decode("utf-8"))
            validate(manifest, args.version, args.source_commit)
            if (manifest["files"] != expected or
                    any(manifest["sizes"][n] != (stage_dir / n).stat().st_size for n in ASSETS)):
                raise ValueError("incorrect manifest inventory")
            index = stage_dir / "latest.json"
            write(index, body)
            signature = sign_bytes(body, key_path, public, work)
            write(stage_dir / "latest.json.sig", base64.b64encode(signature))
            verified = call([tool, "verify-release", *flags], work, verifier.fileno(), public)
            if verified != body:
                raise ValueError("signed readback mismatch")
        if os.path.lexists(target):
            raise ValueError("destination exists")
        stage_dir.rename(target)
    return hashlib.sha256(body).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("directory", "destination", "verifier"):
        parser.add_argument("--" + name, type=Path, required=True)
    for name in ("version", "source-commit", "verifier-sha256", "linux-sha256", "windows-sha256"):
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()
    try:
        print("verified manifest SHA-256", sign(args))
    except (ValueError, OSError, subprocess.SubprocessError, RecursionError) as error:
        print(str(error) if isinstance(error, ValueError) else "private signing failed", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
