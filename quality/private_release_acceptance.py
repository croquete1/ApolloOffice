"""Run a signed upgrade and a crash recovery in a disposable local office.

Supply two previously verified, operator-approved test packages. The release
key is independent. No remote account, provider, or real office is used.
The manual Windows drill creates and deletes unique synthetic WinCred entries.
"""
import argparse
import base64
from contextlib import contextmanager, closing
import ctypes
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time

from operational_json import loads
from check_release_identity import WINDOWS, LINUX
from scripts.private_release import digest, validate
from sqlite_integrity import require_integrity

ASSET = WINDOWS if sys.platform == "win32" else LINUX
OTHER = LINUX if ASSET == WINDOWS else WINDOWS


def require(condition, message):
    if not condition:
        raise ValueError(message)


def checksum(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def isolated(root, public, package):
    home = root / "home"
    home.mkdir(mode=0o700)
    env = {"HOME": str(home), "USERPROFILE": str(home), "TEMP": str(root), "TMP": str(root),
           "APPDATA": str(home), "LOCALAPPDATA": str(home), "GH_CONFIG_DIR": str(home / "gh"),
           "GIT_CONFIG_NOSYSTEM": "1", "PATH": str(home), "APOLLO_OFFICE_FAST": "1",
           "APOLLO_OFFICE_UPDATE_PUBKEY": public, "APOLLO_OFFICE_UPDATE_DIR": str(package)}
    for name in ("SystemRoot", "WINDIR", "ComSpec"):
        if name in os.environ:
            env[name] = os.environ[name]
    for tool in ("GH", "CLAUDE", "CODEX", "OPENCODE", "DOCKER", "GIT", "SSH"):
        env["APOLLO_OFFICE_" + tool] = str(home / "disabled")
    return env


def invoke(binary, root, env, *args, success=True):
    proc = subprocess.run([binary, "--data", root / "data", *args], env=env, cwd=root,
                          capture_output=True, timeout=40, stdin=subprocess.DEVNULL)
    require((proc.returncode == 0) == success, f"unexpected result for {args[0]} ({proc.returncode})")
    return proc.stdout


def flags(package, version, commit):
    return ["--directory", package, "--version", version, "--source-commit", commit]


def verify_package(tool, root, env, package, version, commit):
    options = flags(package, version, commit)
    result = loads(invoke(tool, root, env, "verify-release", *options).decode("utf-8"))
    validate(result, version, commit)
    for name in (ASSET, OTHER):
        require(checksum(package / name) == result["files"][name], "asset checksum mismatch")
    invoke(tool, root, {**env, "APOLLO_OFFICE_UPDATE_PUBKEY": "0" * 64}, "verify-release", *options, success=False)
    wrong = "1" * 40 if commit != "1" * 40 else "2" * 40
    invoke(tool, root, env, "verify-release", *flags(package, version, wrong), success=False)
    return result


def negative_cases(tool, root, env, package, version, commit):
    location = root / "rejected"
    shutil.copytree(package, location)
    options = flags(location, version, commit)
    extra = location / "extra"
    extra.write_bytes(b"additional executable")
    invoke(tool, root, env, "verify-release", *options, success=False)
    extra.unlink()
    for name in [ASSET, OTHER, "latest.json", "latest.json.sig"]:
        path = location / name
        original = path.read_bytes()
        path.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
        invoke(tool, root, env, "verify-release", *options, success=False)
        path.write_bytes(original)
    invoke(tool, root, env, "verify-release", *options)
    (location / "latest.json").unlink()
    (location / "latest.json.sig").unlink()
    invoke(tool, root, env, "release-manifest", *options)
    for name in [WINDOWS, LINUX]:
        path = location / name
        saved = path.read_bytes()
        wrong = bytearray(saved)
        machine = int.from_bytes(saved[60:64], "little") + 4 if name == WINDOWS else 18
        wrong[machine:machine + 2] = (0xaa64 if name == WINDOWS else 183).to_bytes(2, "little")
        path.write_bytes(wrong)
        invoke(tool, root, env, "release-manifest", *options, success=False)
        path.write_bytes(saved)
        link = root / "other-link"
        os.link(path, link)
        invoke(tool, root, env, "release-manifest", *options, success=False)
        link.unlink()
    invoke(tool, root, env, "release-manifest", *options)


def windows_job(child):
    from ctypes import wintypes
    dll = ctypes.WinDLL("kernel32", use_last_error=True)
    handle = wintypes.HANDLE
    dll.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
    dll.CreateJobObjectW.restype = handle
    dll.OpenProcess.restype = handle
    dll.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    dll.CloseHandle.argtypes = [handle]
    dll.AssignProcessToJobObject.argtypes = [handle, handle]
    dll.TerminateJobObject.argtypes = [handle, wintypes.UINT]
    job = dll.CreateJobObjectW(None, None)
    if not job:
        raise ctypes.WinError(ctypes.get_last_error())
    process = dll.OpenProcess(0x100 | 0x1, False, child.pid)  # SET_QUOTA | TERMINATE
    try:
        if not process or not dll.AssignProcessToJobObject(job, process):
            error = ctypes.get_last_error()
            dll.CloseHandle(job)
            raise ctypes.WinError(error)
    finally:
        if process:
            dll.CloseHandle(process)

    def stop():
        try:
            if not dll.TerminateJobObject(job, 0):
                raise ctypes.WinError(ctypes.get_last_error())
        finally:
            dll.CloseHandle(job)

    return stop


@contextmanager
def service(binary, root, env, port):
    log = root / "daemon.log"
    with log.open("wb") as stream:
        child = subprocess.Popen([binary, "--data", root / "data", "--port", str(port), "--quiet"],
                                 stdin=subprocess.DEVNULL, stdout=stream, stderr=stream, cwd=root, env=env,
                                 start_new_session=os.name != "nt")
        stop = None
        try:
            if os.name == "nt":
                stop = windows_job(child)
            yield log
        finally:
            if stop:
                stop()
            elif os.name == "nt":
                child.kill()
            else:
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            child.wait(timeout=15)


def request(port, path, cookie=None, data=None):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
    try:
        headers = {"Origin": f"http://127.0.0.1:{port}", "Sec-Fetch-Site": "same-origin"}
        if cookie:
            headers.update({"Cookie": cookie, "X-AO": "1", "Content-Type": "application/json"})
        connection.request("POST", path, "" if data is None else json.dumps(data), headers)
        response = connection.getresponse()
        return response.status, response.headers, response.read()
    finally:
        connection.close()


def wait_until(predicate, label, timeout=40):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate():
            return
        time.sleep(0.05)
    raise RuntimeError(f"unconfirmed {label}")


def listening(port):
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=1):
            return True
    except OSError:
        return False


def login(binary, root, env, port):
    result = invoke(binary, root, env, "login-link").decode("ascii").splitlines()[-1]
    origin = f"http://127.0.0.1:{port}"
    require(result.startswith(origin + "/auth/link?c="), "unexpected login origin")
    status, headers, _ = request(port, result[len(origin):])
    require(status == 303 and headers.get("Set-Cookie"), "login not confirmed")
    return headers["Set-Cookie"].split(";", 1)[0]


def update(port, cookie, operation, status=200):
    code, _, raw = request(port, "/api/update", cookie, {"op": operation})
    require(code == status, f"update {operation} returned {code} instead of {status}")
    return loads(raw)


def check_queue(db):
    job = db.execute("select id, repo, st, d from jobs order by id").fetchall()
    require(job == [(51, "fixture/suspended", "approve", "{}")], "queue changed")
    receipt = db.execute("select repo_id, run, attempt, payload, job from actions_failures").fetchall()
    require(receipt == [(101, 202, 2, '{"fixture":true}', 51)], "run receipt lost or duplicated")
    require(db.execute("pragma quick_check").fetchall() == [("ok",)], "database validation failed")
    require_integrity(db)


def signed_startup(binary, root, env, package, version, commit, automatic):
    command = ["register-release", *flags(package, version, commit)]
    invoke(binary, root, env, *command)
    invoke(binary, root, env, *command)
    data = root / "data"
    receipt = data / "installed-release.json"
    old = receipt.read_bytes()
    invoke(binary, root, {**env, "APOLLO_SIGNING_KEY_FILE": "forbidden"}, "status", success=False)
    require(not (data / "office.db").exists(), "service accepted signing credentials")
    receipt.write_bytes(b"{}")
    invoke(binary, root, env, "status", success=False)
    require(not (data / "office.db").exists(), "database opened before release verification")
    receipt.write_bytes(old)
    invoke(binary, root, env, "status")
    with closing(sqlite3.connect(data / "office.db")) as db, db:
        db.execute("update hs set on_=0")
        db.execute("insert into rp(full,on_,hunt,auto_merge) values('fixture/suspended',0,0,0)")
        db.execute("insert into jobs(id,repo,kind,st,t0,t1) values(51,'fixture/suspended','fix','approve',1,1)")
        db.execute("insert into actions_failures(repo_id,owner_id,full,run,attempt,payload,batch,job) "
                   "values(101,77,'fixture/suspended',202,2,?,'fixture',51)", ('{"fixture":true}',))
        if automatic:
            db.execute("insert into kv(k,v) values('set',?) on conflict(k) do update set v=excluded.v",
                       (json.dumps({"updates": True}),))
            db.execute("insert into kv(k,v) values('man','false') on conflict(k) do update set v='false'")
        check_queue(db)
        db.execute("insert into kv(k,v) values('acceptance_sentinel','17')")


def vault_drill(binary, root, env, port):
    """Keep the signing and storage drills independent of live credential stores."""
    data = root / "data"
    key = data / "vault.key" if os.name == "nt" else root / "service-key"
    if os.name == "nt":
        env = {**env, "APOLLO_OFFICE_VAULT": "file"}
    else:
        with os.fdopen(os.open(key, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "wb") as stream:
            stream.write(base64.b64encode(os.urandom(32)))
        env = {**env, "APOLLO_OFFICE_VAULT_KEY_FILE": str(key)}
    value = os.urandom(32).hex()

    def save(cookie, credential, expected):
        code, _, raw = request(port, "/api/prov", cookie, {"id": "anthropic", "key": credential})
        require(code == expected, f"credential request returned {code} instead of {expected}")
        require(value.encode() not in raw, "disclosed credential")

    def stored():
        with closing(sqlite3.connect(data / "office.db")) as db:
            return db.execute("select v from kv where k='sec:anthropic'").fetchone()

    with service(binary, root, env, port) as log:
        wait_until(lambda: listening(port), "credential startup")
        cookie = login(binary, root, env, port)
        save(cookie, value, 200)
        row = stored()
        require(row and loads(row[0]).startswith("v2:") and value not in row[0], "unexpected credential record")
        for invalid in [True, None, "two\nlines", "   ", "a" * 8193]:
            save(cookie, invalid, 400)
            require(stored() == row, "invalid input replaced the credential")
        require(value.encode() not in log.read_bytes(), "credential in daemon log")
    saved = key.read_bytes()
    require(len(saved) == 44, "unexpected key length")
    require(os.name == "nt" or not (data / "vault.key").exists(), "unexpected key fallback")
    with service(binary, root, env, port):
        wait_until(lambda: listening(port), "credential restart")
        cookie = login(binary, root, env, port)
        key.unlink()
        save(cookie, "do-not-create", 500)
        require(not key.exists() and stored() == row, "lost key authorized replacement")
        with os.fdopen(os.open(key, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "wb") as stream:
            stream.write(saved)
        save(cookie, "recovered", 200)
        require(stored() != row and key.read_bytes() == saved, "restored key not used")
        save(cookie, "", 200)
        require(stored() is None, "explicit removal ignored")
    key.unlink()
    print(ASSET, "vault persistence, rejection, missing key, recovery and removal passed", flush=True)


def stage_proof(env, manifest):
    package = Path(env["APOLLO_OFFICE_UPDATE_DIR"])

    def read(name, limit):
        with (package / name).open("rb") as stream:
            raw = stream.read(limit + 1)
        require(0 < len(raw) <= limit, "invalid signed package metadata size")
        return raw

    raw = read("latest.json", 128 * 1024)
    signed = loads(raw)
    validate(signed, manifest["v"], manifest["source_commit"])
    require(signed == manifest, "signed package changed before staging")
    channel = f"dir:{package}\n{env['APOLLO_OFFICE_UPDATE_PUBKEY']}"
    return {
        "ready": manifest["v"],
        "latest": manifest["v"],
        "sha": manifest["files"][ASSET],
        "latest_manifest_sha256": hashlib.sha256(raw).hexdigest(),
        "manifest_body": base64.b64encode(raw).decode("ascii"),
        "manifest_sig": read("latest.json.sig", 4096).decode("utf-8"),
        "channel": hashlib.sha256(channel.encode()).hexdigest(),
    }


def confirmed_stage(db, staged, expected):
    def committed():
        row = db.execute("select v from kv where k='upd'").fetchone()
        if row is None:
            return False
        state = loads(row[0])
        require(isinstance(state, dict), "invalid update state")
        if "ready" not in state:
            return False
        require(all(state.get(k) == v for k, v in expected.items()), "wrong staged receipt")
        return True

    # Atomic rename precedes verification and commit. Existence alone is too early.
    if not committed():
        return False
    require(checksum(staged) == expected["sha"], "stage checksum mismatch")
    require(committed(), "staged receipt lost while reading executable")
    return True


def apply(binary, root, env, port, new, automatic):
    data = root / "data"
    staged = data / ("update.exe" if os.name == "nt" else "update.bin")
    proof = stage_proof(env, new)
    expected = proof["sha"]
    with service(binary, root, env, port) as log:
        wait_until(lambda: listening(port), "initial startup")
        cookie = login(binary, root, env, port)
        uri = (data / "office.db").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(uri, uri=True, isolation_level=None)) as db:
            if automatic:
                # Exercise the production six-hour watcher at its first two actual
                # 60-second ticks. Do not fast-forward or call a helper to install.
                require(db.execute("select v from kv where k='man'").fetchone() == ("false",), "office paused")
                wait_until(lambda: confirmed_stage(db, staged, proof), "watcher download", 100)
            else:
                require(update(port, cookie, "check")["ok"] is True, "download rejected")
                require(confirmed_stage(db, staged, proof), "unconfirmed manual stage")
        update(port, cookie, "apply", 409)
        if not automatic:
            code, _, _ = request(port, "/api/act", cookie, {"a": "pause", "on": True})
            require(code == 200, "manual pause failed")
            staged.write_bytes(b"not the authorized candidate")
            update(port, cookie, "apply", 409)
            require(not list(data.glob("update-backup-*")), "premature backup")
            require(update(port, cookie, "check")["ok"] is True, "restaging failed")
            with closing(sqlite3.connect(uri, uri=True, isolation_level=None)) as db:
                require(confirmed_stage(db, staged, proof), "unconfirmed replacement")
            require(update(port, cookie, "apply")["ok"] is True, "restart refused")
        wait_until(lambda: b"confirmed healthy" in log.read_bytes() and listening(port), "updated process", 100 if automatic else 40)
        require(checksum(binary) == expected and not staged.exists(), "incorrect installed executable")
        require(not (data / "update-pending.json").exists(), "installation still pending")
        login(binary, root, env, port)
        require(cookie.encode() not in log.read_bytes(), "session exposed")
    wait_until(lambda: not listening(port), "process termination")
    with closing(sqlite3.connect(data / "office.db")) as db:
        check_queue(db)
        record = loads(db.execute("select v from kv where k='upd_confirmed'").fetchone()[0])
        require(record["version"] == new["v"] and record["executable_sha256"] == expected, "incorrect installation receipt")
        require(db.execute("select v from kv where k='acceptance_sentinel'").fetchone() == ("17",), "lost data")
    return record


def check_recovery_record(binary, root, env, record, require_bound):
    bound = "recovery_sha256" in record
    require(bound or not require_bound, "previous build did not bind the recovery receipt")
    prefix = "update-backup-v2-" if bound else "update-backup-"
    name = record["recovery"]
    require(re.fullmatch(prefix + "[0-9a-f]{32}", name), "invalid recovery directory name")
    receipt = root / "data" / name / "recovery.json"
    stored = loads(receipt.read_bytes())
    version = stored["format"]
    require(type(version) is int and version == (2 if bound else 1), "wrong recovery format")
    if bound:
        pin = record["recovery_sha256"]
        require(checksum(receipt) == pin, "confirmed a different recovery receipt")
        require(stored["previous_release_sha256"] == checksum(receipt.parent / "installed-release.json"),
                "recovery did not bind the previous signed release")
        status = invoke(binary, root, env, "status")
        require(f"Last confirmed recovery: {name}  Receipt SHA-256: {pin}".encode() in status,
                "status did not report the captured identity")
        target = root / "rejected-export"
        for flags in ([], ["--receipt-sha256", "0" * 64]):
            invoke(binary, root, env, "recover-update", "--backup", receipt.parent,
                   "--destination", target, *flags, success=False)
            require(not target.exists(), "created an unverified export")
    print(ASSET, "verified recovery format", version, flush=True)


def export_pair(binary, root, env, record, backup, target):
    flags = ["--receipt-sha256", record["recovery_sha256"]] if "recovery_sha256" in record else []
    invoke(binary, root, env, "recover-update", "--backup", backup, "--destination", target, *flags)
    for name in ("recovery.json", "office.db", "office.exe" if os.name == "nt" else "office"):
        require(checksum(backup / name) == checksum(target / name), "recovery export mismatch")


def pending_marker(old, record, starts):
    marker = {"format": 1, "from": old["v"], "recovery": record["recovery"],
              "starts": starts, "executable_sha256": record["executable_sha256"]}
    if "recovery_sha256" in record:
        marker.update(format=2, recovery_sha256=record["recovery_sha256"])
    return marker


def reject_inherited_backup(candidate, fixture, env, port, record, untouched):
    # A plain file copy loses the protected Windows DACL. On POSIX, model
    # the corresponding mistake with a group-readable recovery directory.
    data = fixture / "data"
    backup = data / record["recovery"]
    if os.name != "nt":
        backup.chmod(0o750)
    rejected = subprocess.run([candidate, "--data", data, "--port", str(port), "--quiet"],
                              cwd=fixture, env=env, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=40)
    require(rejected.returncode != 0 and b"unsafe" in rejected.stderr.split(b"; rolling back the update in place")[0]
            and b"; rolling back the update in place" in rejected.stderr
            and b"Private Docker worker unavailable" not in rejected.stderr
            and b"update rollback failed: unsafe" in rejected.stderr,
            "expected rejection of unsafe recovery storage before Docker and during rollback")
    require(checksum(candidate) == record["executable_sha256"]
            and (data / "office.db").read_bytes() == untouched
            and not list(data.glob("update-failed-*"))
            and not listening(port), "unsafe recovery changed the installation")
    marker = json.loads((data / "update-pending.json").read_bytes())
    require(marker["starts"] == 1, "missing first-start reservation")
    backup.rename(fixture / "rejected-backup")


def worker_recovery(binary, root, env, port, old, record):
    # Keep the original interrupted-start drill independent. Seed a first boot
    # from its real signed backup with Docker unavailable and an unreadable DB.
    # Only worker validation *before* opening SQLite can produce this reason.
    fixture = root / "worker-unavailable"
    for path in (fixture, fixture / "installed", fixture / "data"):
        subprocess.run([binary, "--data", path, "init-storage"], env=env, cwd=root,
                       capture_output=True, timeout=40, stdin=subprocess.DEVNULL, check=True)
    candidate = fixture / "installed" / binary.name
    shutil.copy(binary, candidate)
    data = fixture / "data"
    backup = root / "data" / record["recovery"]
    shutil.copytree(backup, data / backup.name)
    shutil.copy(backup / "installed-release.json", data / "installed-release.json")
    untouched = b"sentinel: incompatible SQLite data"
    (data / "office.db").write_bytes(untouched)
    pending = data / "update-pending.json"
    first = json.dumps(pending_marker(old, record, 0))
    pending.write_text(first, encoding="ascii")
    if os.name != "nt":
        (data / "office.db").chmod(0o600)
        pending.chmod(0o600)
    # Prevent even the restored service from looking up operator credentials.
    isolated_env = {**env, "APOLLO_OFFICE_PRIVATE_INSTALLATION": os.urandom(16).hex(),
                    "APOLLO_OFFICE_WORKER_IMAGE_ID": "sha256:" + "a" * 64,
                    "APOLLO_OFFICE_ACTIONS_POLL": "0"}
    reject_inherited_backup(candidate, fixture, isolated_env, port, record, untouched)
    # Re-seed a first boot from a real protected export. The recovery CLI
    # exports the previous release, so restore the candidate proof as well.
    protected = data / backup.name
    export_pair(binary, root, env, record, backup, protected)
    shutil.copy(backup / "next-release.json", protected / "next-release.json")
    pending.write_text(first, encoding="ascii")
    with service(candidate, fixture, isolated_env, port) as log:
        wait_until(lambda: b"rolled back in place" in log.read_bytes(), "unavailable worker rollback")
        trace = log.read_bytes()
        require(b"Private Docker worker unavailable" in trace and b"confirmed healthy" not in trace,
                "candidate did not reject the unavailable engine before database access")
        require(checksum(candidate) == old["files"][ASSET], "worker failure did not restore executable")
    require(not listening(port) and not (data / "update-pending.json").exists(), "unexpected service state")
    failed, = data.glob("update-failed-*")
    require((failed / "office.db").read_bytes() == untouched, "failed database was changed")
    with closing(sqlite3.connect(data / "office.db")) as db:
        check_queue(db)
        require(db.execute("select v from kv where k='acceptance_sentinel'").fetchone() == ("17",),
                "worker failure did not restore the queue")


def check_export_integrity(binary, root, env, record, snapshot):
    """Use disposable copies whose receipts deliberately match their contents."""
    data = root / "data"
    before = checksum(data / "office.db")
    for mode, error in (("index", b"database integrity check failed"),
                        ("reference", b"database relationship check failed")):
        source = root / ("probe-" + mode)
        destination = root / ("recovered-" + mode)
        export_pair(binary, root, env, record, snapshot, source)
        database = source / "office.db"
        receipt = source / "recovery.json"

        def fixture_record():
            # Only these synthetic fixtures get new test pins. Keep the
            # independent receipt of the actual update unchanged.
            body = loads(receipt.read_bytes())
            body["database_sha256"] = checksum(database)
            receipt.write_bytes(json.dumps(body, separators=(",", ":")).encode())
            if "recovery_sha256" in record:
                return {**record, "recovery_sha256": checksum(receipt)}
            return record

        with closing(sqlite3.connect(database)) as db, db:
            if mode == "index":
                # Simulate the collation used by an earlier writer.
                db.create_collation("NOCASE", lambda a, b: (a < b) - (a > b))
                db.execute("create table fixture_values(v text)")
                db.execute("insert into fixture_values values('alpha'),('beta'),('gamma')")
                db.execute("create index fixture_idx on fixture_values(v collate nocase)")
            else:
                db.execute("pragma foreign_keys=off")
                db.execute("create table fixture_link(id integer primary key references jobs(id))")
                db.execute("insert into fixture_link values (91)")
        with closing(sqlite3.connect(database)) as db:
            require(db.execute("pragma quick_check").fetchall() == [("ok",)], "unrelated fixture damage")
            valid = db.execute("pragma integrity_check").fetchall() == [("ok",)]
            links = db.execute("pragma foreign_key_check").fetchall()
            if mode == "index":
                require(not valid and not links, "inactive collation fixture")
            else:
                require(valid and len(links) == 1 and links[0][0] == "fixture_link",
                        "inactive relationship fixture")

        test = fixture_record()
        original = (checksum(database), checksum(receipt))
        command = [binary, "--data", root / "unused", "recover-update", "--backup", source,
                   "--destination", destination]
        if "recovery_sha256" in test:
            command.extend(["--receipt-sha256", test["recovery_sha256"]])
        result = subprocess.run(command, env=env, cwd=root, capture_output=True,
                                input=b"", timeout=40)
        require(result.returncode != 0, "accepted inconsistent recovery " + mode)
        require(result.returncode == 1 and not result.stdout and error in result.stderr,
                "recovery failed at the wrong gate " + mode)
        require(b"fixture_" not in result.stderr and not destination.exists()
                and not (root / "unused").exists() and checksum(data / "office.db") == before
                and original == (checksum(database), checksum(receipt)), "recovery refusal changed state")

        with closing(sqlite3.connect(database)) as db, db:
            if mode == "index":
                db.execute("reindex fixture_idx")
            else:
                db.execute("update fixture_link set id=51 where id=91")
        export_pair(binary, root, env, fixture_record(), source, destination)
        with closing(sqlite3.connect((destination / "office.db").as_uri() + "?mode=ro", uri=True)) as db:
            check_queue(db)
    require(checksum(data / "office.db") == before, "export modified active database")
    print(ASSET, "index and foreign key refusal, preservation and recovery passed", flush=True)


def recovery(binary, root, env, port, old, record):
    data = root / "data"
    snapshot = data / record["recovery"]
    require(snapshot in list(data.glob("update-backup-*")), "missing retained recovery pair")
    check_export_integrity(binary, root, env, record, snapshot)
    export_pair(binary, root, env, record, snapshot, root / "export")
    require((root / "export" / "installed-release.json").is_file(), "missing signed recovery evidence")
    if "recovery_sha256" in record:
        # A detached export has no next-release.json or service settings.
        # Its signed origin must survive even if the proof file goes missing.
        exported = root / "export"
        proof = exported / "installed-release.json"
        held = root / "held-release.json"
        proof.rename(held)
        destination = root / "verified-copy"
        invoke(binary, root, env, "recover-update", "--backup", exported,
               "--receipt-sha256", record["recovery_sha256"], "--destination", destination, success=False)
        require(not destination.exists(), "missing proof still produced an export")
        held.rename(proof)
        export_pair(binary, root, env, record, exported, destination)
        require(checksum(proof) == checksum(destination / "installed-release.json"), "changed signed origin")
        print(ASSET, "detached export required the captured signed proof", flush=True)
    # Seed only the interrupted-start condition, after a real update/backup.
    with closing(sqlite3.connect(data / "office.db")) as db, db:
        db.execute("update kv set v='42' where k='acceptance_sentinel'")
    pending = pending_marker(old, record, 1)
    (data / "update-pending.json").write_text(json.dumps(pending), encoding="ascii")
    if "recovery_sha256" in record:
        raw = snapshot / "recovery.json"
        original = raw.read_bytes()
        before = checksum(data / "office.db")
        raw.write_bytes(original + b"\n")
        invoke(binary, root, env, "--quiet", "--port", str(port), success=False)
        require(checksum(data / "office.db") == before and not list(data.glob("update-failed-*"))
                and checksum(binary) == record["executable_sha256"]
                and loads((data / "update-pending.json").read_bytes()) == pending,
                "rollback accepted a different receipt")
        raw.write_bytes(original)
    receipt = snapshot / "installed-release.json"
    saved = receipt.read_bytes()
    receipt.write_bytes(b"{}")
    invoke(binary, root, env, "--quiet", "--port", str(port), success=False)
    require(not list(data.glob("update-failed-*")), "untrusted rollback modified the database")
    require(checksum(binary) == record["executable_sha256"], "untrusted rollback replaced the executable")
    receipt.write_bytes(saved)
    with service(binary, root, env, port) as log:
        wait_until(lambda: b"rolled back in place" in log.read_bytes() and listening(port), "rollback")
        require(checksum(binary) == old["files"][ASSET], "wrong rollback executable")
        cookie = login(binary, root, env, port)
        require(update(port, cookie, "check")["ok"] is False, "failed candidate accepted again")
        update(port, cookie, "apply", 409)
    wait_until(lambda: not listening(port), "restored process termination")
    with closing(sqlite3.connect(data / "office.db")) as db:
        require(db.execute("select v from kv where k='acceptance_sentinel'").fetchone() == ("17",), "wrong restored data")
        require(db.execute("select v from kv where k='man'").fetchone() == ("true",), "rollback admitted work")
        check_queue(db)
    failed, = data.glob("update-failed-*")
    with closing(sqlite3.connect(failed / "office.db")) as db:
        require(db.execute("select v from kv where k='acceptance_sentinel'").fetchone() == ("42",), "failed data not retained")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verifier", type=Path, required=True)
    parser.add_argument("--require-bound-recovery", action="store_true",
                        help="fail if the previous installer did not capture a format 2 receipt")
    parser.add_argument("--automatic", action="store_true", help="use the real automatic watcher instead of the manual update")
    parser.add_argument("--comparison-approval", type=Path,
                        help="also drill offline comparison with a disposable signed test worker approval")
    parser.add_argument("--verifier-sha256", required=True)
    for name in ["previous", "candidate"]:
        parser.add_argument("--" + name, type=Path, required=True)
        parser.add_argument("--" + name + "-version", required=True)
        parser.add_argument("--" + name + "-commit", required=True)
    args = parser.parse_args()
    tool = args.verifier.resolve(strict=True)
    require(digest(args.verifier_sha256) and checksum(tool) == args.verifier_sha256, "unexpected verifier")
    public = os.environ.get("APOLLO_OFFICE_UPDATE_PUBKEY")
    require(digest(public), "independent public key required")
    with tempfile.TemporaryDirectory(prefix="apollo-update-drill-") as directory:
        root = Path(directory).resolve()
        env = isolated(root, public, args.candidate)
        previous = verify_package(tool, root, env, args.previous, args.previous_version, args.previous_commit)
        candidate = verify_package(tool, root, env, args.candidate, args.candidate_version, args.candidate_commit)
        negative_cases(tool, root, env, args.candidate, args.candidate_version, args.candidate_commit)
        print(ASSET, "verified pair, rejected incorrect key, commit, extra files, mutations, architecture and links", flush=True)
        installed = root / "installed"
        subprocess.run([tool, "--data", installed, "init-storage"], env=env, cwd=root,
                       capture_output=True, timeout=40, stdin=subprocess.DEVNULL, check=True)
        name = "office.exe" if os.name == "nt" else "office"
        exposed = installed / ("shared-" + name)
        shutil.copyfile(args.previous / ASSET, exposed)
        exposed.chmod(0o755)
        if os.name == "nt":
            icacls = Path(os.environ["SystemRoot"]) / "System32" / "icacls.exe"
            subprocess.run([icacls, exposed, "/grant", "*S-1-1-0:R"], env=env, cwd=root,
                           capture_output=True, timeout=20, stdin=subprocess.DEVNULL, check=True)
        invoke(exposed, root, env, "register-release",
               *flags(args.previous, args.previous_version, args.previous_commit), success=False)
        require(not (root / "data" / "installed-release.json").exists(), "registered shared executable")
        require(not (root / "data" / "office.db").exists(), "opened database with shared executable")
        exposed.unlink()
        binary = installed / name
        shutil.copyfile(args.previous / ASSET, binary)
        binary.chmod(0o700)
        require(checksum(binary) == previous["files"][ASSET], "incorrect initial executable")
        signed_startup(binary, root, env, args.previous, args.previous_version, args.previous_commit, args.automatic)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        if not args.automatic:
            if os.name == "nt":
                from windows_credential_acceptance import exercise
                exercise(binary, root, env)
            vault_drill(binary, root, env, port)
        record = apply(binary, root, env, port, candidate, args.automatic)
        check_recovery_record(binary, root, env, record, args.require_bound_recovery)
        from private_inventory_acceptance import installation, vpn_identity
        installation(binary, root, env, candidate, ASSET)
        if args.comparison_approval:
            from private_pair_acceptance import compare
            compare(binary, root, env, args.candidate, candidate, args.comparison_approval)
        if not args.automatic:
            vpn_identity(binary, root, env)
        mode = "automatic watcher" if args.automatic else "manual pause and tampered stage denial"
        print(ASSET, mode, "backup, queue, receipt, relaunch and confirmation passed", flush=True)
        if not args.automatic:
            worker_recovery(binary, root, env, port, previous, record)
            print(ASSET, "seeded first boot with unavailable Docker rolled back before SQLite access", flush=True)
        recovery(binary, root, env, port, previous, record)
        print(ASSET, "seeded unconfirmed start, signed restore, failed-state retention and retry denial passed", flush=True)


if __name__ == "__main__":
    main()
