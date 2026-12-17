"""Bind operational summaries to the exact stable bytes consumed."""
from contextlib import contextmanager
import hashlib
import os
import stat

from operational_summary import MAX_LINE, MAX_ROWS

MAX_REPORT = 1024 * 1024


def identity(info):
    return (info.st_dev, info.st_ino, info.st_mode, info.st_size,
            info.st_mtime_ns, info.st_ctime_ns)


@contextmanager
def regular_file(path, maximum):
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_NONBLOCK", 0)
                 | getattr(os, "O_NOFOLLOW", 0))
    with os.fdopen(fd, "rb") as stream:
        before = os.fstat(stream.fileno())
        if (not stat.S_ISREG(before.st_mode) or not 0 < before.st_size <= maximum
                or identity(os.lstat(path)) != identity(before)):
            raise ValueError("invalid evidence file")
        yield stream
        after = os.fstat(stream.fileno())
        if (identity(after) != identity(before)
                or identity(os.lstat(path)) != identity(before)):
            raise ValueError("evidence changed while reading")


class DigestReader:
    """Hash only the bytes read by the summarizer; reject incomplete streams."""

    def __init__(self, stream):
        self.stream = stream
        self.digest = hashlib.sha256()
        self.rows = 0
        self.bytes_read = 0
        self.eof = False

    def readline(self, limit):
        raw = self.stream.readline(limit)
        if not raw:
            self.eof = True
            return raw
        self.rows += 1
        self.bytes_read += len(raw)
        if len(raw) > MAX_LINE or self.rows > MAX_ROWS:
            raise ValueError("sample bounds exceeded")
        self.digest.update(raw)
        return raw

    def hexdigest(self):
        if not self.eof or self.bytes_read != os.fstat(self.stream.fileno()).st_size:
            raise ValueError("sample stream was not completely consumed")
        return self.digest.hexdigest()


def validate_session(summary, elapsed, exit_code):
    if (type(elapsed) not in (int, float) or not 0 <= elapsed <= 1e15
            or type(exit_code) is not int or exit_code not in (0, 2)):
        raise ValueError("invalid collection timing or exit")
    last = summary["last_completed_elapsed_s"]
    if (last is None or elapsed + 0.002 < last
            or not summary["session_bound"] or not summary["sequence_bound"]
            or summary["terminal_sample_observed"] is not True):
        raise ValueError("collection envelope does not match terminal session")
    if ((exit_code == 2) != (summary["statuses"]["authentication_lost"] == 1)
            or (exit_code == 0 and summary["duration_reached"] is not True)):
        raise ValueError("collector exit does not match session")
