"""Read-only owner checks or opt-in acceptance on disposable control refs.

Use only the owner's authenticated gh session. No service data, production
claim, workflow, tag or default branch can be a target. This checks the API
contract independently of the daemon and does not attest two installations.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from http.client import HTTPException
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
from threading import Barrier
from urllib.error import HTTPError
from urllib.request import build_opener, HTTPRedirectHandler, ProxyHandler, Request

from worker_evidence import decode


REPOSITORY = "croquete1/ApolloOffice-coordination"
API = "https://api.github.com/repos/" + REPOSITORY
BASE = "9ddeedddcaf585d2f83cc4e3c3f034d2b2ab27a3"
TREE = "6336234105541323438bbdd2c9fab080fd50742d"
OWNER = 16_768_315
REPOSITORY_ID = 1_512_018_827
MAX = 1024 * 1024
OID = re.compile("[0-9a-f]{40}")


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


class Direct(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def response_data(res, url):
    headers = res.headers
    require(res.geturl() == url and not headers.get_all("Link"), "unexpected response or pagination")
    media = headers.get_all("Content-Type", [])
    require(len(media) == 1 and media[0].partition(";")[0].strip().lower() in
            ("application/json", "application/vnd.github+json"), "unexpected response format")
    lengths = headers.get_all("Content-Length", [])
    encodings = headers.get_all("Transfer-Encoding", [])
    require(not headers.get_all("Content-Encoding")
            and ((len(lengths) == 1 and not encodings) or (not lengths and encodings == ["chunked"])),
            "ambiguous response framing")
    if lengths:
        require(re.fullmatch(r"[1-9][0-9]{0,6}", lengths[0]) and int(lengths[0]) <= MAX,
                "invalid response size")
    data = res.read(MAX + 1)
    require(len(data) <= MAX and (not lengths or len(data) == int(lengths[0])), "unexpected response size")
    return decode(data.decode("utf-8"))


def git_env():
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("GIT_", "GH_DEBUG"))}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, GIT_TERMINAL_PROMPT="0")
    return env


def request(method, path, body=None):
    token = subprocess.run(["gh", "auth", "token", "--hostname", "github.com"], capture_output=True,
                           check=True, timeout=15, env=git_env()).stdout.decode("ascii").strip()
    require(bool(re.fullmatch(r"[A-Za-z0-9_.-]{20,512}", token)), "invalid gh credential")
    url = "https://api.github.com/user" if path == "user" else API + path
    payload = None if body is None else json.dumps(body).encode()
    req = Request(url, payload, headers={"Accept": "application/vnd.github+json",
                  "Content-Type": "application/json", "Authorization": "Bearer " + token,
                  "User-Agent": "ApolloOffice-protocol-acceptance"}, method=method)
    try:
        res = build_opener(ProxyHandler({}), Direct()).open(req, timeout=25)
    except HTTPError as exc:
        with exc:
            if exc.code in (404, 409, 422):
                return exc.code, {}
            raise RuntimeError(f"GitHub status {exc.code}") from None
    with res:
        return res.status, response_data(res, url)


def read(path):
    code, data = request("GET", path)
    require(code == 200 and isinstance(data, dict), "required object unavailable")
    return data


def ref(name):
    code, data = request("GET", "/git/ref/heads/" + name)
    if code == 404:
        return None
    obj = data["object"]
    require(code == 200 and data["ref"] == "refs/heads/" + name and obj["type"] == "commit"
            and data["url"] == API + "/git/refs/heads/" + name and OID.fullmatch(obj["sha"])
            and obj["url"] == API + "/git/commits/" + obj["sha"], "incorrect reference")
    return obj["sha"]


def owner(account):
    return (isinstance(account, dict) and type(account.get("id")) is int and account["id"] == OWNER
            and account.get("login") == "croquete1" and account.get("type") == "User"
            and account.get("url") == "https://api.github.com/users/croquete1")


def source():
    user = read("user")
    require(owner(user), "unexpected control account")
    repo = read("")
    require(owner(repo["owner"]) and repo["url"] == API and type(repo["id"]) is int
            and repo["id"] == REPOSITORY_ID and repo["full_name"] == REPOSITORY and repo["private"] is True
            and repo["visibility"] == "private" and repo["default_branch"] == "main"
            and repo["fork"] is False and repo["archived"] is False and repo["disabled"] is False
            and repo["permissions"]["push"] is True, "unexpected control repository")
    require(ref("main") == BASE and read("/actions/permissions")["enabled"] is False, "control policy changed")
    root = read("/git/commits/" + BASE)
    require(root["sha"] == BASE and root["parents"] == [] and root["tree"]["sha"] == TREE
            and root["url"] == API + "/git/commits/" + BASE and root["tree"]["url"] == API + "/git/trees/" + TREE,
            "unexpected root")
    return repo


def inventory(path):
    code, rows = request("GET", path)
    require(code == 200 and isinstance(rows, list), "required inventory unavailable")
    return rows


def policy():
    require(source()["permissions"]["admin"] is True, "owner permissions required")
    collaborators = inventory("/collaborators?affiliation=all&per_page=100")
    require(len(collaborators) == 1 and owner(collaborators[0])
            and collaborators[0]["permissions"]["admin"] is True
            and collaborators[0]["permissions"]["push"] is True, "unexpected control collaborator")
    for path in ("/invitations", "/keys", "/hooks"):
        require(not inventory(path + "?per_page=100"), "additional access or integration requires review")
    require(source()["permissions"]["admin"] is True, "owner permissions changed")
    return {
        "format": "apollo-office.coordination-policy/v1", "scope": "operator_observation_only",
        "observed_at": datetime.now(timezone.utc).isoformat(), "repository_id": REPOSITORY_ID,
        "owner_id": OWNER, "base": BASE, "tree": TREE, "actions_enabled": False,
        "other_collaborators": 0, "pending_invitations": 0, "deploy_keys": 0, "webhooks": 0,
        "review_required": ["rules_and_ref_updates", "installed_apps", "separate_scoped_credentials"],
        "production_authorized": False,
    }


def check_commit(row, sha, message, parent):
    require(OID.fullmatch(sha) and sha == row["sha"] and row["message"] == message
            and row["url"] == API + "/git/commits/" + sha and row["tree"]["sha"] == TREE
            and row["tree"]["url"] == API + "/git/trees/" + TREE and len(row["parents"]) == 1
            and row["parents"][0]["sha"] == parent and row["parents"][0]["url"] == API + "/git/commits/" + parent,
            "commit did not round-trip")


def candidate(parent):
    message = json.dumps({"acceptance": 1, "nonce": secrets.token_hex(16)}, separators=(",", ":"))
    author = {"name": "Apollo Office", "email": "coordination@apollo.invalid"}
    code, row = request("POST", "/git/commits", {"tree": TREE, "parents": [parent], "message": message,
                                               "author": author, "committer": author})
    require(code == 201, "commit not created")
    sha = row["sha"]
    check_commit(row, sha, message, parent)
    check_commit(read("/git/commits/" + sha), sha, message, parent)
    return sha


def race(names, parent, candidates):
    gate = Barrier(2, timeout=55)

    def contender(at):
        name = names[at]
        require(ref(name) == parent, "reference changed before contest")
        gate.wait()
        if parent is None:
            code, response = request("POST", "/git/refs", {"ref": "refs/heads/" + name, "sha": candidates[at]})
        else:
            code, response = request("PATCH", "/git/refs/heads/" + name, {"sha": candidates[at], "force": False})
        if code in (200, 201):
            require(response["ref"] == "refs/heads/" + name and response["object"]["sha"] == candidates[at],
                    "incorrect write response")
        return code

    with ThreadPoolExecutor(2) as pool:
        statuses = list(pool.map(contender, (0, 1)))
    success = 201 if parent is None else 200
    require(all(s in (409, 422, success) for s in statuses)
            and statuses.count(success) == len(set(names)), "unexpected race result")
    for pos, code in enumerate(statuses):
        if code == success:
            require(ref(names[pos]) == candidates[pos], "incorrect readback")
    return statuses


def cleanup(name, nonce, owned):
    require(name in {f"apollo-acceptance/{nonce}/{n}" for n in ("same", "a", "b")}, "unsafe cleanup ref")
    sha = ref(name)
    if sha is None:
        return
    require(sha in owned, "candidate no longer owned")
    target = "refs/heads/" + name
    # Conditional deletion only. A changed ref must be retained for review.
    with tempfile.TemporaryDirectory() as work:
        options = {"env": git_env(), "cwd": work, "capture_output": True, "timeout": 60, "check": True}
        subprocess.run(["git", "init", "--bare", "."], **options)
        subprocess.run(["git", "-c", "credential.helper=!gh auth git-credential", "-c", "http.followRedirects=false",
                        "-c", "core.hooksPath=" + os.devnull, "push", "--force-with-lease=" + target + ":" + sha,
                        "https://github.com/" + REPOSITORY + ".git", ":" + target], **options)
    require(ref(name) is None, "reference still exists after cleanup")


def exercise():
    nonce = secrets.token_hex(16)
    names = [f"apollo-acceptance/{nonce}/{n}" for n in ("same", "a", "b")]
    print("Private acceptance namespace", nonce, flush=True)
    policy()
    require(all(ref(name) is None for name in names), "namespace already exists")
    owned = set()
    result = {"observed_at": datetime.now(timezone.utc).isoformat(), "base": BASE, "nonce": nonce}
    try:
        for label, scope, parent in [("create", names[:1] * 2, None),
                                     ("independent", names[1:], None)]:
            policy()
            candidates = [candidate(parent or BASE) for _ in scope]
            owned.update(candidates)
            policy()
            result[label] = race(scope, parent, candidates)
            print(label, result[label], flush=True)
        parent = ref(names[0])
        require(parent in owned, "unexpected update parent")
        policy()
        candidates = [candidate(parent) for _ in range(2)]
        owned.update(candidates)
        policy()
        result["advance"] = race(names[:1] * 2, parent, candidates)
        print("advance", result["advance"], flush=True)
    finally:
        source()
        failed = []
        for name in names:
            try:
                cleanup(name, nonce, owned)
            except Exception:
                failed.append(name)
        require(not failed, "cleanup needs verification for " + ", ".join(failed))
    result["cleaned"] = True
    print(json.dumps(result, sort_keys=True))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check-policy", action="store_true", help="inspect only, without modifying GitHub")
    mode.add_argument("--exercise-private-refs", action="store_true", help="write and remove disposable refs")
    args = parser.parse_args(argv)
    if args.check_policy:
        try:
            observation = policy()
        except (OSError, ValueError, LookupError, TypeError, RuntimeError, HTTPException, subprocess.SubprocessError):
            raise SystemExit("Control repository policy unavailable or refused") from None
        print(json.dumps(observation, sort_keys=True))
    else:
        exercise()


if __name__ == "__main__":
    main()
