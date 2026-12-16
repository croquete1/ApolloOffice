"""Atomic state and bounded mutation serialization for the fake GitHub CLI."""
from contextlib import contextmanager
import json
from pathlib import Path
import time
import uuid


def load_json(root, name, default):
    try:
        with (Path(root) / name).open(encoding="utf-8") as source:
            return json.load(source)
    except FileNotFoundError:
        return default


def save_json(root, name, value):
    target = Path(root) / name
    pending = target.with_name(f".{target.name}.{uuid.uuid4().hex}.tmp")
    try:
        with pending.open("x", encoding="utf-8") as stream:
            json.dump(value, stream)
        # Windows can refuse replacement while a concurrent reader holds the
        # old file. Bound retries; never truncate the published destination.
        deadline = time.monotonic() + 5
        while True:
            try:
                pending.replace(target)
                break
            except PermissionError:
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.01)
    finally:
        pending.unlink(missing_ok=True)


@contextmanager
def mutation(root, *, timeout=10):
    lock = Path(root) / ".fake-gh-mutation"
    deadline = time.monotonic() + timeout
    while True:
        try:
            lock.mkdir()
            break
        except FileExistsError:
            if time.monotonic() >= deadline:
                raise TimeoutError("fake GitHub mutation lock unavailable")
            time.sleep(0.01)
    try:
        yield
    finally:
        # Never recover a lock from another process by guessing its age.
        lock.rmdir()
