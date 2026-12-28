#!/usr/bin/env python3
"""Offline transport at the production Steward close boundary."""
import json
from pathlib import Path
import sqlite3
import sys


root = Path(__file__).resolve().parent
args = sys.argv[1:]
with (root / "calls").open("a") as out:
    print(json.dumps(args), file=out)
mode = (root / "case").read_text()
owner = {"login": "o", "id": 1}
repo = {"id": 2, "node_id": "R_2", "full_name": "o/r", "owner": owner, "default_branch": "main",
        "private": True, "archived": False, "disabled": False, "fork": False}
closed = root / "closed"
posted = root / "posted"
at = "2026-02-01T00:01:00Z"


def respond(value):
    print(json.dumps(value))
    sys.exit(0)


def reserved(state):
    conn = sqlite3.connect((root / "store.db").as_uri() + "?mode=ro", uri=True)
    try:
        row = conn.execute("select state,payload from steward_closures where repo='o/r' and num=8").fetchone()
        assert row[0] == state, row
        receipt = json.loads(row[1])
        assert receipt["replacement"] == 9 and receipt["issue"] == 1
        assert receipt["head"] == "a" * 40 and receipt["repository_id"] == 2 and receipt["owner_id"] == 1
        return receipt
    finally:
        conn.close()


def pull(number, done, merged=False):
    return {"number": number, "node_id": f"PR_{number}", "user": owner, "body": "Closes #1",
            "state": "closed" if done else "open", "updated_at": at if done else "2026-02-01T00:00:00Z",
            "merged": merged, "merged_at": at if merged else None, "merged_by": owner if merged else None,
            "base": {"ref": "main", "repo": repo}, "head": {"sha": "a" * 40, "repo": repo}}


if args == ["api", "user"]:
    respond(owner)
if args == ["api", "repos/o/r"]:
    respond(repo)
if args == ["api", "repos/o/r/pulls/8"]:
    respond(pull(8, closed.exists()))
if args == ["api", "repos/o/r/pulls/9"]:
    respond(pull(9, True, True))
if args == ["api", "repos/o/r/issues/1"]:
    respond({"number": 1, "state": "closed", "node_id": "I_1", "user": owner,
             "html_url": "https://github.com/o/r/issues/1", "repository_url": "https://api.github.com/repos/o/r"})
if args[:6] == ["pr", "list", "-R", "o/r", "--state", "merged"] and args[-2:] == ["--json", "number"]:
    respond([{"number": 9}])
if args[:2] == ["api", "graphql"]:
    identity = {"nameWithOwner": "o/r", "id": "R_2"}
    closer = {"__typename": "PullRequest", "id": "PR_5" if mode == "foreign" else "PR_9",
              "number": 9, "repository": identity, "merged": True}
    issue = {"number": 1, "id": "I_1", "closed": True, "timelineItems": {
        "pageInfo": {"hasNextPage": False}, "nodes": [{"closer": closer}]}}
    respond({"data": {"repository": {**identity, "issue": issue}}})
if args == ["api", "-X", "PATCH", "repos/o/r/pulls/8", "-f", "state=closed"]:
    reserved("uncertain")
    closed.touch(exist_ok=False)
    if mode == "lost-patch":
        sys.exit(1)
    respond(pull(8, True))
if args == ["api", "-X", "POST", "repos/o/r/issues/8/comments", "--input", "-"]:
    intent = reserved("comment_uncertain")
    body = json.load(sys.stdin)["body"]
    assert body == intent["comment"] and "apollo-office-closure:" in body
    comment = {"id": 80, "user": owner, "body": body, "issue_url": "https://api.github.com/repos/o/r/issues/8"}
    with posted.open("x") as out:
        json.dump(comment, out)
    if mode == "lost-post":
        sys.exit(1)
    respond(comment)
if args[:2] == ["api", "--paginate"] and args[-1] == "repos/o/r/issues/8/comments?per_page=100":
    respond([json.loads(posted.read_text())])
sys.exit(64)
