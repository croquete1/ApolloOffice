"""Manifest contract for the manual Linux x64 fork publisher."""
import hashlib
import re
from pathlib import Path

FORK_ASSETS = frozenset({"apollo-office-linux-x64"})


def valid_commit(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None


def commit_claim(manifest, expected=None):
    """Validate a signed claim, not reproducibility or the build environment."""
    if expected is not None and not valid_commit(expected):
        raise ValueError("invalid expected source commit")
    if "source_commit" not in manifest:
        if expected is not None:
            raise ValueError("signed source commit absent")
        return None
    claim = manifest["source_commit"]
    if not valid_commit(claim) or frozenset(manifest["files"]) != FORK_ASSETS:
        raise ValueError("invalid signed source commit")
    if expected is not None and claim != expected:
        raise ValueError("signed source commit mismatch")
    return claim


def fork_manifest(directory: Path, version: str, source_commit: str):
    if not re.fullmatch(r"[0-9]{1,6}\.[0-9]{1,6}\.[0-9]{1,6}", version) or not valid_commit(source_commit):
        raise ValueError("invalid fork release version or commit")
    if {p.name for p in directory.glob("apollo-office-*")} != FORK_ASSETS:
        raise ValueError("invalid fork release inventory")
    name = next(iter(FORK_ASSETS))
    path = directory / name
    if path.is_symlink() or not path.is_file() or path.stat().st_size == 0:
        raise ValueError("invalid fork release asset")
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return {"v": version, "files": {name: digest}, "source_commit": source_commit}
