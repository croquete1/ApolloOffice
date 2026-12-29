"""Atomic state and bounded mutation serialization for the fake GitHub CLI."""
from contextlib import contextmanager, nullcontext
from contextvars import ContextVar
import errno
import json
from pathlib import Path
import sys
import time
from typing import Callable, TypeVar
import uuid


_Result = TypeVar("_Result")
_SHARING_TIMEOUT = 5
_POLL_INTERVAL = 0.01
_MUTATIONS: ContextVar[tuple[Path, ...]] = ContextVar("fake_gh_mutations", default=())


def _windows_sharing_error(error: PermissionError) -> bool:
    return sys.platform == "win32" and error.errno == errno.EACCES


def _retry_sharing(operation: Callable[[], _Result]) -> _Result:
    deadline = time.monotonic() + _SHARING_TIMEOUT
    while True:
        try:
            return operation()
        except PermissionError as error:
            if error.errno != errno.EACCES or time.monotonic() >= deadline:
                raise
            time.sleep(_POLL_INTERVAL)


def load_json(root, name, default):
    target = Path(root) / name

    def open_snapshot():
        return target.open(encoding="utf-8")

    try:
        source = open_snapshot()
    except (FileNotFoundError, PermissionError) as error:
        missing = isinstance(error, FileNotFoundError)
        if missing and sys.platform != "win32":
            return default
        if not missing and not _windows_sharing_error(error):
            raise
        # Windows can report either error during replacement. Confirm absence
        # with the writer excluded. A denied read must never seed empty state.
        owned = Path(root).absolute() in _MUTATIONS.get()
        with nullcontext() if owned else mutation(root, timeout=_SHARING_TIMEOUT):
            if missing:
                try:
                    source = open_snapshot()
                except FileNotFoundError:
                    return default
            else:
                source = _retry_sharing(open_snapshot)
    with source:
        return json.load(source)


def save_json(root, name, value):
    target = Path(root) / name
    pending = target.with_name(f".{target.name}.{uuid.uuid4().hex}.tmp")
    try:
        with pending.open("x", encoding="utf-8") as stream:
            json.dump(value, stream)
        # Windows can refuse replacement while a concurrent reader holds the
        # old file. Bound retries; never truncate the published destination.
        _retry_sharing(lambda: pending.replace(target))
    finally:
        pending.unlink(missing_ok=True)


@contextmanager
def mutation(root, *, timeout=10):
    directory = Path(root).absolute()
    lock = directory / ".fake-gh-mutation"
    deadline = time.monotonic() + timeout
    while True:
        try:
            lock.mkdir()
            break
        except (FileExistsError, PermissionError) as error:
            # On Windows a just-removed directory may still deny creation.
            # Only a successful mkdir grants this process a lock to release.
            denied = isinstance(error, PermissionError)
            if denied and not _windows_sharing_error(error):
                raise
            if time.monotonic() >= deadline:
                if denied:
                    raise
                raise TimeoutError("fake GitHub mutation lock unavailable")
            time.sleep(_POLL_INTERVAL)
    try:
        token = _MUTATIONS.set((*_MUTATIONS.get(), directory))
        try:
            yield
        finally:
            _MUTATIONS.reset(token)
    finally:
        # Never recover a lock from another process by guessing its age.
        lock.rmdir()
