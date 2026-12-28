"""Common checks on untrusted build evidence."""
import hashlib
import json
import math
import os
import stat

WORKER_TOOLS = "2026.12.27.2"
TOOLS_LABEL = "io.apollo-office.worker-tools"


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def sha256(path):
    with path.open("rb") as src:
        return hashlib.file_digest(src, "sha256").hexdigest()


def no_duplicates(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, "duplicate JSON property")
        result[key] = value
    return result


def finite_number(text):
    number = float(text)
    require(math.isfinite(number), "non-finite JSON number")
    return number


def decode(raw):
    return json.loads(raw, object_pairs_hook=no_duplicates, parse_float=finite_number,
                      parse_constant=lambda value: require(False, "invalid JSON constant"))


def read_evidence(path, limit):
    """Read one bounded, unchanged regular file from the private capture directory."""
    def identity(info):
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1
                and not (getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)
                and 0 < info.st_size <= limit, "expected one bounded report")
        return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, getattr(info, "st_birthtime_ns", None)

    try:
        info = path.lstat()
        expected = identity(info)
        flags = os.O_RDONLY | getattr(os, "O_BINARY", 0)
        flags |= getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        with os.fdopen(os.open(path, flags), "rb", buffering=0) as stream:
            # On Windows path stat and descriptor stat can expose different
            # ctime semantics. Compare change times on each interface separately.
            opened = os.fstat(stream.fileno())
            require(identity(opened) == expected, "evidence changed before read")
            data = stream.read(info.st_size + 1)
            current = os.fstat(stream.fileno())
            saved = path.lstat()
            require(len(data) == info.st_size and identity(current) == identity(saved) == expected
                    and opened.st_ctime_ns == current.st_ctime_ns and info.st_ctime_ns == saved.st_ctime_ns,
                    "evidence changed during read")
        return data
    except OSError as exc:
        raise ValueError("unavailable evidence file") from exc
