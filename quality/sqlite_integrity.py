"""Validate disposable SQLite snapshots before accepting evidence from them."""
import sqlite3


def require_integrity(db: sqlite3.Connection) -> None:
    # Stop on the first error. Success still requires the complete index check.
    if db.execute("pragma main.integrity_check(1)").fetchall() != [("ok",)]:
        raise ValueError("database integrity check failed")
    links = db.execute("pragma main.foreign_key_check")
    # Unsupported PRAGMAs can return an empty result without column metadata.
    if not links.description or len(links.description) != 4 or links.fetchone() is not None:
        raise ValueError("database relationship check failed")
