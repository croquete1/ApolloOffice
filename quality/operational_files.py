"""Read stable regular files without following a final symbolic link."""
from contextlib import contextmanager
import os
import stat


def shared_fields(info):
    return (info.st_dev, info.st_ino, info.st_mode, info.st_size,
            info.st_mtime_ns, info.st_nlink)


def identity(info):
    return (*shared_fields(info), info.st_ctime_ns)


@contextmanager
def regular_file(path, maximum):
    named = os.lstat(path)
    if not stat.S_ISREG(named.st_mode) or not 0 < named.st_size <= maximum:
        raise ValueError("invalid evidence file")
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_NONBLOCK", 0)
                 | getattr(os, "O_NOFOLLOW", 0))
    with os.fdopen(fd, "rb") as stream:
        before = os.fstat(stream.fileno())
        # Windows can report creation time for lstat and change time for fstat.
        # Compare ctime within each source, and keep the full POSIX cross-check.
        if (shared_fields(named) != shared_fields(before)
                or (os.name != "nt" and named.st_ctime_ns != before.st_ctime_ns)
                or identity(os.lstat(path)) != identity(named)):
            raise ValueError("invalid evidence file")
        yield stream
        after = os.fstat(stream.fileno())
        if (identity(after) != identity(before)
                or identity(os.lstat(path)) != identity(named)):
            raise ValueError("evidence changed while reading")
