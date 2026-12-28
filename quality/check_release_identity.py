"""Independent acceptance of the native executable's release identity."""
import argparse
import hashlib
from pathlib import Path
import platform
import subprocess
import sys
import tomllib

from operational_json import loads

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.private_release import LINUX, WINDOWS, identity


def verify(binary, commit=None, *, env=None):
    if platform.machine().lower() not in ("amd64", "x86_64") or sys.platform not in ("win32", "linux"):
        raise ValueError("unsupported private release platform")
    result = subprocess.run([binary, "release-identity"], env=env, check=True, timeout=30, capture_output=True)
    observed = loads(result.stdout.decode("utf-8"))
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    if commit is None:
        commit = observed["source_commit"]
    identity(version, commit)
    with binary.open("rb") as stream:
        checksum = hashlib.file_digest(stream, "sha256").hexdigest()
    expected = {"asset": WINDOWS if sys.platform == "win32" else LINUX,
                "v": version, "source_commit": commit,
                "size": binary.stat().st_size, "sha256": checksum}
    if expected != observed or type(observed["size"]) is not int:
        raise ValueError("native release identity mismatch")
    return expected


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("commit")
    args = parser.parse_args()
    print(verify(args.binary.resolve(strict=True), args.commit))


if __name__ == "__main__":
    main()
