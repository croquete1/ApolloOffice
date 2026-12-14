"""Fingerprint a selected running Linux executable without starting it."""
import argparse
import hashlib
import hmac
import json
import os
import re
import stat
import sys

MAX_BYTES = 1024 * 1024 * 1024


def start_ticks(proc_fd):
    with os.fdopen(os.open("stat", os.O_RDONLY, dir_fd=proc_fd), "rb") as stream:
        raw = stream.read(8193)
    # The comm field can contain spaces and parentheses. Field 22 follows it.
    fields = raw.rpartition(b") ")[2].split()
    if len(raw) > 8192 or len(fields) < 20 or not fields[19].isdigit():
        raise ValueError("invalid process stat")
    return int(fields[19])


def file_identity(info):
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns)


def fingerprint(pid, expected=None):
    if sys.platform != "linux":
        raise ValueError("running executable inspection requires Linux")
    if type(pid) is not int or not 1 <= pid <= 2**31 - 1:
        raise ValueError("invalid process ID")
    if expected is not None and (not isinstance(expected, str)
                                 or not re.fullmatch(r"[0-9a-f]{64}", expected)):
        raise ValueError("invalid expected digest")
    proc_fd = os.open(f"/proc/{pid}", os.O_RDONLY | os.O_DIRECTORY)
    try:
        before_ticks = start_ticks(proc_fd)
        with os.fdopen(os.open("exe", os.O_RDONLY | os.O_NONBLOCK, dir_fd=proc_fd), "rb") as stream:
            before = os.fstat(stream.fileno())
            if not stat.S_ISREG(before.st_mode) or not 0 < before.st_size <= MAX_BYTES:
                raise ValueError("invalid executable size/type")
            digest = hashlib.sha256()
            read = 0
            while chunk := stream.read(1024 * 1024):
                read += len(chunk)
                if read > MAX_BYTES or read > before.st_size:
                    raise ValueError("executable changed during read")
                digest.update(chunk)
            if (read != before.st_size or file_identity(before) != file_identity(os.fstat(stream.fileno()))
                    or file_identity(before) != file_identity(os.stat("exe", dir_fd=proc_fd))
                    or before_ticks != start_ticks(proc_fd)):
                raise ValueError("process or executable changed during read")
        actual = digest.hexdigest()
        status = "fingerprinted" if expected is None else (
            "match" if hmac.compare_digest(actual, expected) else "mismatch")
        return {"sha256": actual, "bytes": read, "status": status}
    finally:
        os.close(proc_fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pid", type=int, required=True)
    parser.add_argument("--expected-sha256", help="digest from independently trusted build evidence")
    args = parser.parse_args()
    try:
        result = fingerprint(args.pid, args.expected_sha256)
    except (OSError, ValueError):
        print("running executable identity unavailable", file=sys.stderr)
        return 2
    print(json.dumps(result, allow_nan=False))
    return 1 if result["status"] == "mismatch" else 0


if __name__ == "__main__":
    raise SystemExit(main())
