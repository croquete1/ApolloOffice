"""Match a running Linux binary against independently trusted release metadata."""
import argparse
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile

from operational_identity import fingerprint
from operational_json import loads
from operational_listener import fingerprint_listener

# Reuse the repository's existing Ed25519 verifier; never import a release key
# from the manifest or contact a release server.
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.release_manifest import EXPECTED_ASSETS, verify_trusted_signature

LINUX_ASSETS = ("apollo-office-linux-x64", "apollo-office-linux-arm64")
from scripts.fork_release_manifest import FORK_ASSETS, commit_claim
from scripts.private_release import LINUX, validate as validate_private


def bounded_read(path, limit):
    fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or not 0 < info.st_size <= limit:
            raise ValueError("invalid metadata file")
        raw = stream.read(limit + 1)
    if not 0 < len(raw) <= limit:
        raise ValueError("invalid metadata size")
    return raw


def trusted_reference(directory, key, asset, version, expected_commit=None):
    if asset not in LINUX_ASSETS or not re.fullmatch(r"[0-9]{1,6}\.[0-9]{1,6}\.[0-9]{1,6}", version):
        raise ValueError("invalid expected asset/version")
    raw = bounded_read(directory / "latest.json", 65536)
    signature = bounded_read(directory / "latest.json.sig", 256)
    # Verify a private snapshot of the exact bytes that will be parsed.
    with tempfile.TemporaryDirectory() as temp:
        snapshot = Path(temp)
        (snapshot / "latest.json").write_bytes(raw)
        (snapshot / "latest.json.sig").write_bytes(signature)
        verify_trusted_signature(snapshot, key)
    manifest = loads(raw.decode("utf-8"))
    if isinstance(manifest, dict) and "format" in manifest:
        validate_private(manifest, version, expected_commit)
        if asset != LINUX:
            raise ValueError("unexpected private release asset")
        return manifest["files"][asset], manifest["source_commit"]
    if (not isinstance(manifest, dict) or set(manifest) not in ({"v", "files"}, {"v", "files", "source_commit"})
            or manifest["v"] != version or not isinstance(manifest["files"], dict)
            or frozenset(manifest["files"]) not in (EXPECTED_ASSETS, FORK_ASSETS)
            or asset not in manifest["files"]
            or any(not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest)
                   for digest in manifest["files"].values())):
        raise ValueError("invalid signed release manifest")
    return manifest["files"][asset], commit_claim(manifest, expected_commit)


def trusted_digest(directory, key, asset, version):
    return trusted_reference(directory, key, asset, version)[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pid", type=int, required=True)
    parser.add_argument("--metadata", type=Path, required=True)
    parser.add_argument("--public-key", required=True, help="independently trusted raw Ed25519 public key (hex)")
    parser.add_argument("--asset", choices=LINUX_ASSETS, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--port", type=int, help="observe ownership of this IPv4 loopback listener")
    parser.add_argument("--expected-source-commit", help="independently selected 40-character Git SHA")
    args = parser.parse_args()
    try:
        expected, claim = trusted_reference(args.metadata, args.public_key, args.asset, args.version,
                                            args.expected_source_commit)
        result = (fingerprint(args.pid, expected) if args.port is None else
                  fingerprint_listener(args.pid, args.port, expected))
    except (OSError, ValueError, subprocess.SubprocessError, RecursionError):
        print("signed executable identity unavailable", file=sys.stderr)
        return 2
    print(json.dumps({**result, "asset": args.asset, "version": args.version,
                      "reference": "signed_release_manifest", "signed_source_commit": claim,
                      "source_commit_verified": (result["status"] == "match" and claim is not None
                                                 and args.expected_source_commit is not None),
                      "source_commit_evidence": "signed_publisher_claim" if claim else None,
                      "listener_observed": result.get("listener_observed")}, allow_nan=False))
    return 0 if result["status"] == "match" else 1


if __name__ == "__main__":
    raise SystemExit(main())
