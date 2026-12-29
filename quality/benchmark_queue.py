"""Benchmark actual release daemons in a disposable, loopback-only namespace.

Compare two binaries, not two SQL approximations. No real credentials, jobs,
repositories or model calls. Timings are descriptive, never pass/fail thresholds.
"""
import argparse
from contextlib import closing
from datetime import datetime, timezone
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import socket
import statistics
import subprocess
import threading
import time

from operational_deadline import request_deadline
from operational_json import loads
from operational_sample import validate_response_framing

PATHS = ("/api/queue", "/api/state")
COST_PATH = "/api/cost"
SCOUT_INTAKE_AVAILABLE = "Sem tarefa atribuída; entrada de trabalho disponível para avaliação"
DAY = 86_400_000
TOKEN = "fixture-performance-owner"
ROLES = ("scout", "guard", "vet", "watcher", "hunter", "repro",
         "fixer", "ci", "reviewer", "submit")
FIXTURE_HOST_COUNT = 128
FIXTURE_SETUP_PENDING_EVERY = 8
FIXTURE_STATE_REPO_COUNT = 128
FIXTURE_RUNTIME_READY_HOSTS = 16
MIN_SOAK_SECONDS = 60
MAX_SOAK_SECONDS = 300
MAX_BODY = 8 * 1024 * 1024
FIRST_BINDING_SCHEMA = 18
APPROVAL_BLOCKER = "repository_approval_required"
PAUSED_LANES = ("repro", "fixer", "submit")
FIXTURE_STAR_REPO = "fixture/stars"
STAR_QUERY = ("query($owner:String!,$name:String!){repository(owner:$owner,name:$name)"
              "{nameWithOwner visibility viewerHasStarred}}")


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def summarize(samples):
    if not samples or any(not math.isfinite(x) or x < 0 for x in samples):
        raise ValueError("invalid measurement")
    ordered = sorted(samples)
    return {"samples": len(samples), "p50": statistics.median(ordered),
            "p95": ordered[math.ceil(0.95 * len(ordered)) - 1]}


def expected_host_setup():
    return [(f"fixture/host-{index:03}", index % FIXTURE_SETUP_PENDING_EVERY == 0)
            for index in range(FIXTURE_HOST_COUNT)]


def expected_state_repositories():
    return [f"fixture/state-{index:03}" for index in range(FIXTURE_STATE_REPO_COUNT)]


def expected_runtime_ready_hosts(count=FIXTURE_RUNTIME_READY_HOSTS):
    return [f"fixture-ready-{index:03}" for index in range(count)]


def expected_intake_skips():
    # Keep one eligible repo last so active intake must inspect all 128 repos.
    return expected_state_repositories()[:-1]


def bind_fixture_repositories(db):
    # The A/B baseline may predate schema 18. Current builds require explicit
    # numeric identities even in the isolated, synthetic benchmark.
    if db.execute("pragma user_version").fetchone()[0] >= FIRST_BINDING_SCHEMA:
        db.execute("insert into repository_bindings(full,owner_id,repository_id,approved) "
                   "select full,1,id+1,1 from rp where on_=1 and not exists "
                   "(select 1 from repository_bindings where full=rp.full)")


def seed_state_repositories(db, at):
    names = expected_state_repositories()
    db.executemany(
        "insert into rp(full,on_,hunt,iss,auto_merge,ci,maxo,maxd,bud) "
        "values(?,1,1,1,0,'true',0,0,100000.0)",
        ((name,) for name in names),
    )
    db.executemany(
        "insert into kv(k,v) values(?,?)",
        ((f"iscan:{name}", json.dumps({"at": at - index, "cursor": f"cursor-{index}"}))
         for index, name in enumerate(names) if index % 2 == 0),
    )
    empty_report = {"summary": {"total": 0, "blocked": 0}, "prs": []}
    db.executemany(
        "insert into kv(k,v) values(?,?)",
        ((f"steward:{name}", json.dumps(empty_report))
         for index, name in enumerate(names) if index % 8 == 0),
    )
    db.executemany(
        "insert into kv(k,v) values(?,?)",
        ((f"steward:error:{name}", json.dumps("fixture warning"))
         for index, name in enumerate(names) if index % 16 == 0),
    )
    db.execute(
        "insert into kv(k,v) values(?,?)",
        (f"hunt-fail:{names[0]}",
         json.dumps({"failures": 3, "until": at + 3_600_000, "stage": "fixture", "exit_code": 17})),
    )
    db.execute("insert into kv(k,v) values(?,?)", (f"hunt-storage-hold:{names[1]}", "true"))
    db.execute(
        "insert into kv(k,v) values(?,?)",
        (f"hunt-fail:{names[2]}", '{"failures":"bad","until":0}'),
    )


def fixture_approval_contract(db):
    version = db.execute("pragma user_version").fetchone()[0]
    tables = {row[0] for row in db.execute(
        "select name from sqlite_schema where type='table' "
        "and name in ('repository_bindings','repository_jobs')")}
    if version in (16, 17) and not tables:
        return False
    if version < FIRST_BINDING_SCHEMA or tables != {"repository_bindings", "repository_jobs"}:
        raise ValueError("unexpected fixture approval schema")
    if db.execute("""
            select exists(select 1 from repository_jobs)
                or exists(select 1 from repository_bindings b left join rp r on r.full=b.full
                    where r.on_ is not 1 or b.approved is not 1
                    or b.owner_id is not 1 or b.repository_id is not r.id+1)
                or exists(select 1 from rp r where r.on_=1 and not exists(
                    select 1 from repository_bindings b where b.full=r.full))
            """).fetchone() != (0,):
        raise ValueError("fixture repository approvals changed")
    return True


def queue_signature(queue, expected, *, detailed, repository_approvals):
    # Schema 18 added one mandatory denial for every disabled fixture job.
    # Verify both complete contracts before comparing their shared fields.
    blockers = [{"reason": "paused", "lanes": list(PAUSED_LANES)},
                {"reason": "repository_disabled"}]
    if repository_approvals:
        blockers.append({"reason": APPROVAL_BLOCKER})
    if not isinstance(queue, dict):
        raise ValueError("fixture queue diagnostics missing")
    counts = queue.get("blocked_counts")
    if (not isinstance(counts, dict) or counts != {item["reason"]: expected for item in blockers}
            or any(type(value) is not int for value in counts.values())):
        raise ValueError("fixture queue blockers changed")
    totals = {"unassigned_total": expected, "eligible_total": 0, "job_age_known": expected}
    if any(type(queue.get(key)) is not int or queue[key] != value for key, value in totals.items()):
        raise ValueError("fixture eligibility or coverage changed")
    result = {**totals, "blocked_counts": {k: v for k, v in counts.items() if k != APPROVAL_BLOCKER}}
    if not detailed:
        return result
    jobs = queue.get("jobs")
    reconciling = queue.get("reconciling_hunter_results")
    if (type(queue.get("total")) is not int or queue["total"] != expected
            or not isinstance(jobs, list) or len(jobs) != min(expected, 50)
            or queue.get("draining") is not False or type(reconciling) is not int or reconciling != 0
            or queue.get("next", False) is not None or queue.get("paused") != list(PAUSED_LANES)):
        raise ValueError("queue inventory is incomplete or changed")
    result.update({key: queue[key] for key in
                   ("total", "next", "paused", "draining", "reconciling_hunter_results")})
    result["jobs"] = []
    for job in jobs:
        if (not isinstance(job, dict) or job.get("eligible") is not False
                or job.get("blocked") != blockers):
            raise ValueError("fixture job blockers changed")
        observed = {k: v for k, v in job.items() if k != "age_ms"}
        if repository_approvals:
            observed["blocked"] = job["blocked"][:-1]
        result["jobs"].append(observed)
    return result


def semantic_queue(path, payload, expected, *, active_intake=False, runtime_ready_hosts=0,
                   repository_approvals=True):
    if path == "/api/state":
        ops = payload["ops"]
        if type(ops.get("waiting")) is not int or ops["waiting"] != expected or ops["paused"] is not False:
            raise ValueError("state did not evaluate the expected queue")
        if active_intake:
            workers = payload.get("w")
            scout = workers.get("scout") if isinstance(workers, dict) else None
            reason = scout.get("idle_reason") if isinstance(scout, dict) else None
            if reason != SCOUT_INTAKE_AVAILABLE:
                raise ValueError(f"state did not exercise active Scout intake: {reason!r}")
        queue = ops["queue_diagnostics"]
        hosts = payload.get("diag", {}).get("hosts")
        local_hosts = [host for host in hosts if isinstance(host, dict)
                       and host.get("id") == "local"] if isinstance(hosts, list) else []
        if active_intake:
            if len(local_hosts) != 1 or local_hosts[0].get("on") is not True:
                raise ValueError("state local intake host changed")
        elif len(local_hosts) > 1 or any(host.get("on") is not False for host in local_hosts):
            raise ValueError("state local intake host changed")
        expected_hosts = expected_host_setup()
        fixture_hosts = [host for host in hosts if isinstance(host, dict)
                         and isinstance(host.get("id"), str)
                         and host["id"].startswith("fixture/host-")] if isinstance(hosts, list) else []
        if ([(host.get("id"), host.get("setup_pending")) for host in fixture_hosts]
                != expected_hosts):
            raise ValueError("state host setup inventory changed")
        ready_ids = expected_runtime_ready_hosts(runtime_ready_hosts)
        fixture_ready = [host for host in hosts if isinstance(host, dict)
                         and isinstance(host.get("id"), str)
                         and host["id"].startswith("fixture-ready-")] if isinstance(hosts, list) else []
        expected_ready = [(host, True, True, False, False) for host in ready_ids]
        observed_ready = [(host.get("id"), host.get("on"), host.get("up"),
                           host.get("preparing"), host.get("setup_pending"))
                          for host in fixture_ready]
        if observed_ready != expected_ready:
            raise ValueError("state did not exercise runtime Docker readiness")
        expected_hunts = [
            ("fixture/state-000", True, 3, "fixture", 17),
            ("fixture/state-001", True, None, "storage_write_failed", None),
            ("fixture/state-002", True, None, "state_unavailable", None),
        ]
        blocked_hunts = ops.get("blocked_hunts")
        fixture_hunts = [
            (row.get("repo"), row.get("health", {}).get("blocked"),
             row.get("health", {}).get("failures"), row.get("health", {}).get("stage"),
             row.get("health", {}).get("exit_code"))
            for row in blocked_hunts if isinstance(row, dict)
            and isinstance(row.get("repo"), str)
            and row["repo"].startswith("fixture/state-")
        ] if isinstance(blocked_hunts, list) else []
        if fixture_hunts != expected_hunts:
            raise ValueError("state repository breaker inventory changed")
    elif path == "/api/queue":
        queue = payload
    else:
        raise ValueError("unsupported endpoint")
    result = queue_signature(queue, expected, detailed=path == "/api/queue",
                             repository_approvals=repository_approvals)
    if path == "/api/state":
        result["hosts"] = expected_host_setup()
        result["runtime_ready_hosts"] = expected_runtime_ready_hosts(runtime_ready_hosts)
    return hashlib.sha256(json.dumps(result, sort_keys=True,
                                     separators=(",", ":")).encode()).hexdigest()


def request_json(port, path, payload, timeout=30):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        encoded = json.dumps(payload, separators=(",", ":")).encode()
        with request_deadline(connection, timeout) as check:
            connection.request("POST", path, body=encoded, headers={
                "Cookie": "ao=" + TOKEN, "Origin": f"http://127.0.0.1:{port}",
                "X-AO": "1", "Content-Type": "application/json",
            })
            with connection.getresponse() as response:
                validate_response_framing(response)
                raw = response.read(MAX_BODY + 1)
                check()
                if len(raw) > MAX_BODY:
                    raise RuntimeError(f"{path}: fixture setup response exceeded its bound")
                result = loads(raw)
                if response.status != 200:
                    detail = result.get("error", "") if isinstance(result, dict) else ""
                    raise RuntimeError(
                        f"{path}: fixture setup request failed ({response.status}): {detail}"
                    )
        return result
    finally:
        connection.close()


def request(port, path, timeout=30):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        started = time.perf_counter_ns()
        with request_deadline(connection, timeout) as check:
            connection.request("GET", path, headers={"Cookie": "ao=" + TOKEN,
                               "Origin": f"http://127.0.0.1:{port}", "X-AO": "1"})
            with connection.getresponse() as response:
                if response.status != 200:
                    raise RuntimeError(f"{path}: invalid HTTP response ({response.status})")
                validate_response_framing(response)
                raw = response.read(MAX_BODY + 1)
                check()
                elapsed = (time.perf_counter_ns() - started) / 1e6
                # Bounded reads can return valid JSON before the declared EOF.
                if len(raw) > MAX_BODY or response.length not in (None, 0):
                    raise RuntimeError(f"{path}: oversized or truncated HTTP response")
        return loads(raw), elapsed, len(raw)
    finally:
        connection.close()


def cpu_ticks(stat):
    # The comm field may contain spaces and closing parentheses.
    fields = stat.rsplit(") ", 1)[1].split()
    return int(fields[11]) + int(fields[12])


def process_cpu_ms(pid):
    ticks = cpu_ticks(Path(f"/proc/{pid}/stat").read_text())
    return ticks * 1000 / os.sysconf("SC_CLK_TCK")


def memory_kib(pid):
    fields = {}
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith(("VmRSS:", "VmHWM:")):
            key, value, unit = line.split()
            if unit != "kB":
                raise ValueError("unexpected procfs memory unit")
            fields[key[:-1]] = int(value)
    return {"rss_kib": fields["VmRSS"], "peak_rss_kib": fields["VmHWM"]}


def seed(db, jobs, history, cost_rows, repos, day, at, *, admission_history=False,
         active_intake=False):
    db.execute("insert into ses(id,exp) values(?,?)", (TOKEN, at + 3_600_000))
    db.execute("insert into kv(k,v) values('hold',?) on conflict(k) do update set v=excluded.v",
               (json.dumps(expected_worker_holds(active_intake=active_intake)),))
    db.execute("update hs set on_=0")
    if active_intake:
        db.execute(
            "insert into hs(id,ln,on_,no) values('local',1,1,?) "
            "on conflict(id) do update set ln=excluded.ln,on_=excluded.on_,no=excluded.no",
            (",".join(expected_intake_skips()),),
        )
    host_setup = expected_host_setup()
    db.executemany("insert into hs(id,on_) values(?,0)",
                   ((host,) for host, _ in host_setup))
    db.executemany("insert into kv(k,v) values(?,?)",
                   ((f"host_setup:{host}", "{}")
                    for host, pending in host_setup if pending))
    names = [f"fixture/r{i:03}" for i in range(repos)]
    db.executemany("insert into rp(full,on_,hunt,iss,auto_merge,ci,maxo,maxd,bud) "
                   "values(?,0,0,0,0,'true',0,0,100000.0)", [(name,) for name in names])
    seed_state_repositories(db, at)
    bind_fixture_repositories(db)
    db.executemany("insert into jobs(id,repo,num,kind,st,title,d,t0,t1) "
                   "values(?,?,?,'fix',?,'Fixture','{}',?,?)",
                   ((i + 1, names[i % repos], i + 1,
                     "ready" if i < jobs else "done",
                     at - 120000 if admission_history and i >= jobs else at - 60000,
                     at - 10000 if admission_history and i >= jobs else at - 60000)
                    for i in range(jobs + history)))
    db.executemany("insert into cost(day,repo,w,md,sub,usd,state,usage_complete) "
                   "values(?,?,'fixer','fixture',0,0.001,'settled',1)",
                   ((day, names[i % repos]) for i in range(cost_rows)))


def seed_admission_history(db, jobs, history, at):
    """Cover active scheduling fields and retained, per-repo admission history."""
    db.executemany(
        "insert into job_schedule(job,manual_priority,retry_after,retry_reason,admitted_at) "
        "values(?,?,0,'',?)",
        ((i + 1, i % 4 if i < jobs else None,
          0 if i < jobs else at - 30000 - i % 1000)
         for i in range(jobs + history)),
    )


def dashboard_fixture(rows, repos, at):
    groups = {f"fixture/dashboard-{i:04}": [] for i in range(min(rows, repos))}
    for i in range(rows):
        repo = f"fixture/dashboard-{i % len(groups):04}"
        status = "filtered" if i % 3 == 0 else "waiting"
        updated = datetime.fromtimestamp((at - (rows - i) * 1000) / 1000,
                                         timezone.utc).isoformat()
        state, priority = (("draft", 8), ("ci_falhou", 1), ("conflito", 2))[i % 3]
        pr = {"number": i + 1, "title": "Fixture PR", "url": "", "state": state,
              "priority": priority, "next_action": "Fixture review"}
        groups[repo].append((i + 1, status, updated, pr))
    return groups


def seed_dashboard(db, groups, at):
    # No jobs belong to these enabled repositories. All worker roles remain
    # held, hosts disabled, and the harness has no external network.
    for repo, entries in groups.items():
        db.execute("insert into rp(full,on_,hunt,iss,auto_merge,ci,maxo,maxd,bud) "
                   "values(?,1,0,1,0,'true',0,0,100000.0)", (repo,))
        db.executemany("insert into github_issues(repo,num,title,url,updated,skip_reason) "
                       "values(?,?,'Fixture issue','',?,?)",
                       ((repo, num, updated, "fixture" if status == "filtered" else "")
                        for num, status, updated, _ in entries))
        prs = [pr for _, _, _, pr in entries]
        db.execute("insert into kv(k,v) values(?,?)",
                   (f"steward:{repo}", json.dumps({"at": at, "prs": prs})))


def expected_dashboard(groups):
    summary, issues, prs = [], [], []
    states = dict.fromkeys(("draft", "conflito", "duplicado_possivel", "sobreposicao",
                            "ci_falhou", "ci_pendente", "revisao_pendente",
                            "revisao_final_necessaria"), 0)
    for repo, entries in sorted(groups.items()):
        waiting = sum(status == "waiting" for _, status, _, _ in entries)
        summary.append([repo, len(entries), waiting, len(entries) - waiting])
        for num, status, updated, pr in entries:
            issues.append((status != "waiting", updated, repo, num, status))
            prs.append({"repo": repo, "num": pr["number"],
                        **{k: pr[k] for k in ("title", "url", "state", "priority", "next_action")}})
            states[pr["state"]] += 1
    issues.sort()
    prs.sort(key=lambda pr: pr["priority"])
    return {"summary": summary, "issues": [[repo, num, status] for _, _, repo, num, status in issues[:80]],
            "total": len(issues), "states": states, "prs": prs[:40],
            "steward_repos": [[repo, len(entries), len(entries)] for repo, entries in sorted(groups.items())]}


def semantic_dashboard(payload, expected):
    summary = [[row[k] for k in ("repo", "open", "waiting", "filtered")]
               for row in payload["issue_summary"]]
    issues = [[row[k] for k in ("repo", "num", "status")] for row in payload["issue_backlog"]]
    steward = payload["pr_steward"]
    steward_repos = [[row["repo"], row["total"], row["blocked"]] for row in steward["repos"]]
    actual = {"summary": summary, "issues": issues, "total": steward["total"],
              "states": steward["states"], "prs": steward["prs"],
              "steward_repos": steward_repos}
    if actual != expected or steward["blocked"] != expected["total"]:
        raise ValueError("dashboard fixture semantics mismatch")
    return hashlib.sha256(json.dumps({key: payload[key] for key in
                                     ("issue_summary", "issue_backlog", "pr_steward")},
                                    sort_keys=True, separators=(",", ":"),
                                    allow_nan=False).encode()).hexdigest()


def dashboard_ledger(db):
    fingerprint = hashlib.sha256()
    for sql in ("select full,on_,iss,hunt,auto_merge,ci,maxo,maxd,bud from rp "
                "where full like 'fixture/dashboard-%' or full like 'fixture/state-%' order by full",
                "select repo,num,title,url,author,updated,labels,assignees,seen_at,is_open,skip_reason "
                "from github_issues where repo like 'fixture/dashboard-%' order by repo,num",
                "select k,v from kv where k like 'steward:fixture/dashboard-%' "
                "or k like 'steward:error:fixture/dashboard-%' "
                "or k like 'iscan:fixture/state-%' or k like 'steward:fixture/state-%' "
                "or k like 'steward:error:fixture/state-%' or k like 'hunt-fail:fixture/state-%' "
                "or k like 'hunt-storage-hold:fixture/state-%' order by k"):
        for row in db.execute(sql):
            fingerprint.update(json.dumps(row, separators=(",", ":"), allow_nan=False).encode())
            fingerprint.update(b"\n")
    return fingerprint.hexdigest()


def history_group(index):
    """Two retained fix jobs share a PR; cohorts span three age bands."""
    return index // 2, (1, 40, 120)[(index // 2) % 3]


def seed_cost_history(db, jobs, history, repos, at):
    names = [f"fixture/r{i:03}" for i in range(repos)]
    for i in range(history):
        group, age = history_group(i)
        repo, number = names[group % repos], group + 1
        job, started = jobs + i + 1, at - age * DAY
        db.execute("update jobs set repo=?,pr=?,t0=?,t1=? where id=?",
                   (repo, number, started, started + 1, job))
        if i % 2 == 0:
            db.execute("insert into prs(repo,num,st,d,t0) values(?,?,'merged',?,?)",
                       (repo, number, '{"base":"main","default_branch":"main"}', started))
        db.execute("insert into fix_attempts(job,attempt,model,started,finished,elapsed_ms,outcome) "
                   "values(?,1,?,?,?,1,'accepted')",
                   (job, f"fixture-{i % 2}", started, started + 1))
    ids = [row[0] for row in db.execute("select id from cost order by id")]
    for i, receipt in enumerate(ids):
        index = i % history
        group, age = history_group(index)
        stamp = at - age * DAY + 1
        day = datetime.fromtimestamp(stamp / 1000, timezone.utc).date().isoformat()
        # Binary-exact amounts avoid floating-point order artefacts in A/B.
        db.execute("update cost set job=?,repo=?,t=?,day=?,sub=?,usd=0.125 where id=?",
                   (jobs + index + 1, names[group % repos], stamp, day, i % 2, receipt))
    # Insert triggers use wall time. Normalize fixture-only timestamps so
    # every alternating run starts with the same phase history.
    db.execute("update job_phase_log set t=(select t0 from jobs where jobs.id=job_phase_log.job)")


def expected_cost_history(history, cost_rows):
    """Independent expected job, PR, paid-receipt and subscription counts."""
    expected = {age: [0, 0, 0, 0] for age in (1, 40, 120)}
    for i in range(history):
        _, age = history_group(i)
        expected[age][0] += 1
        expected[age][1] += int(i % 2 == 0)
    for i in range(cost_rows):
        _, age = history_group(i % history)
        expected[age][2 + i % 2] += 1
    return expected


COST_BREAKDOWN_KEYS = {
    "stats": ("repo", "w", "md"), "repos": ("repo",),
    "fixer_metrics": ("model",), "first_pass_by_repo": ("repo", "model"),
    "lesson_exposure_metrics": ("repo", "model", "exposure"),
}


def expected_cost_breakdown(history, cost_rows, repos):
    """Independent per-group expectations from the seeded job and receipt schedule."""
    expected = {section: {} for section in COST_BREAKDOWN_KEYS}
    for i in range(history):
        group, age = history_group(i)
        if age > 90:
            continue
        repo, model = f"fixture/r{group % repos:03}", f"fixture-{i % 2}"
        stats = expected["stats"].setdefault((repo, "fixer", "fixture"), {
            "jobs": 0, "prs": 0, "mg": 0, "cl": 0, "usd": 0.0, "sub": 0})
        for field in ("jobs", "prs", "mg"):
            stats[field] += 1
        fixer = expected["fixer_metrics"].setdefault((model,), {
            "attempts": 0, "accepted": 0, "first_pass": 0, "escalated": 0,
            "verification_failures": 0, "ci_failures": 0, "review_rejections": 0,
            "avg_ms": 1.0})
        for field in ("attempts", "accepted", "first_pass"):
            fixer[field] += 1
        first = expected["first_pass_by_repo"].setdefault((repo, model), {
            "samples": 0, "accepted": 0, "avg_ms": 1.0})
        first["samples"] += 1
        first["accepted"] += 1
        # The fixture has no lesson receipts. Missing evidence is not a negative observation.
        exposure = expected["lesson_exposure_metrics"].setdefault((repo, model, "unknown"), {
            "samples": 0, "accepted": 0, "verification_failures": 0, "review_rejections": 0})
        exposure["samples"] += 1
        exposure["accepted"] += 1
        if age <= 30:
            expected["repos"].setdefault((repo,), {"jobs": 0, "usd": None, "val": None})["jobs"] += 1
    for i in range(cost_rows):
        group, age = history_group(i % history)
        if age > 90:
            continue
        repo = f"fixture/r{group % repos:03}"
        stats = expected["stats"][(repo, "fixer", "fixture")]
        stats["usd"] += 0.125
        stats["sub"] = max(stats["sub"], i % 2)
        if age <= 30:
            row = expected["repos"][(repo,)]
            field = "val" if i % 2 else "usd"
            row[field] = (row[field] or 0.0) + 0.125
    return expected


def validate_cost_breakdown(payload, expected):
    """Verify complete group inventory and exact fixture values, not display order."""
    for section, keys in COST_BREAKDOWN_KEYS.items():
        rows = payload.get(section)
        groups = expected[section]
        if not isinstance(rows, list) or len(rows) != len(groups):
            raise ValueError(f"cost breakdown inventory mismatch: {section}")
        seen = set()
        for row in rows:
            if not isinstance(row, dict) or any(type(row.get(k)) is not str for k in keys):
                raise ValueError(f"cost breakdown group mismatch: {section}")
            key = tuple(row[k] for k in keys)
            if key not in groups or key in seen:
                raise ValueError(f"cost breakdown group mismatch: {section}")
            seen.add(key)
            for field, want in groups[key].items():
                got = row.get(field)
                valid_type = (type(got) in (int, float) if type(want) is float
                              else type(got) is type(want))
                if field not in row or not valid_type or got != want:
                    raise ValueError(f"cost breakdown value mismatch: {section}.{field}")


def semantic_cost(payload, jobs, expected, breakdown):
    validate_cost_breakdown(payload, breakdown)
    metrics = dict(payload["ops_metrics"])
    generated = metrics.pop("generated_at")
    for name, age, days in (("current", 1, 30), ("baseline", 40, 60)):
        window = dict(metrics[name])
        metrics[name] = window
        start, end = window.pop("from"), window.pop("to")
        expected_end = generated + 1 if name == "current" else generated - 30 * DAY
        expected_start = generated - (30 if name == "current" else 90) * DAY
        if (start, end, window["days"]) != (expected_start, expected_end, days):
            raise ValueError("metrics window mismatch")
        count, prs, paid, sub = expected[age]
        total = window["total"]
        if (total["jobs"] != count + (jobs if name == "current" else 0)
                or total["prs"]["opened"] != prs or total["validated_fixes"] != prs
                or total["first_pass"]["samples"] != count
                or total["first_pass"]["accepted"] != count
                or total["cost"]["validated_with_complete_cost"] != prs
                or total["cost"]["validated_with_unknown_cost"] != 0):
            raise ValueError("cost history fixture was not fully evaluated")
        consumption = window["consumption_by_repo_model"]
        if (sum(row["receipts"] for row in consumption) != paid + sub
                or any(row["unknown_receipts"] != 0 for row in consumption)):
            raise ValueError("cost receipt coverage mismatch")
        for field, receipt_field, receipts in (
                ("paid_usd_per_validated_fix", "known_paid_usd", paid),
                ("subscription_value_usd_per_validated_fix", "known_subscription_value_usd", sub)):
            amounts = [row[receipt_field] for row in consumption if row[receipt_field] is not None]
            amount = total["cost"][field]
            if (type(amount) not in (int, float) or not math.isfinite(amount)
                    or amount != receipts * 0.125 / prs
                    or any(type(x) not in (int, float) or not math.isfinite(x) or x < 0 for x in amounts)
                    or math.fsum(amounts) != receipts * 0.125):
                raise ValueError("cost amount mismatch")
    # Compare every metric, not just the coverage assertions above. Only the
    # moving window timestamps are omitted after validating their boundaries.
    return hashlib.sha256(json.dumps(metrics, sort_keys=True,
                                     separators=(",", ":"), allow_nan=False).encode()).hexdigest()


def ledger_fingerprint(db, *, seeded_fields_only=False, include_cost=False, admission_history=False):
    """Hash every persisted job and cost row, not just row counts.

    Stream in primary-key order so large fixtures need no additional inventory
    in memory. Compare within each binary's own schema, outside timed requests.
    """
    fingerprint = hashlib.sha256()
    # The explicit seed columns are a shared contract even if the two
    # binaries have different additional schema columns.
    fields = {
        "jobs": "id,repo,num,kind,st,title,d,t0,t1",
        "cost": "id,day,repo,w,md,sub,usd,state,usage_complete",
    }
    order = {"jobs": "id", "cost": "id"}
    if include_cost:
        fields["jobs"] += ",pr"
        fields["cost"] += ",job,t"
        fields.update({
            "prs": "repo,num,st,d,t0",
            "fix_attempts": "id,job,attempt,model,started,finished,elapsed_ms,outcome",
            "job_phase_log": "id,job,st,t,origin",
        })
        order.update({"prs": "repo,num", "fix_attempts": "id", "job_phase_log": "id"})
    if admission_history:
        fields["job_schedule"] = "job,manual_priority,retry_after,retry_reason,admitted_at"
        order["job_schedule"] = "job"
    for table, order_by in order.items():
        columns = fields[table] if seeded_fields_only else "*"
        cursor = db.execute(f"select {columns} from {table} order by {order_by}")
        fingerprint.update(json.dumps([table, [col[0] for col in cursor.description]],
                                      separators=(",", ":")).encode())
        fingerprint.update(b"\n")
        for row in cursor:
            fingerprint.update(json.dumps(row, separators=(",", ":"),
                                          allow_nan=False).encode())
            fingerprint.update(b"\n")
    return fingerprint.hexdigest()


def expected_worker_holds(*, active_intake=False):
    return {role: not active_intake or role != "scout" for role in ROLES}


def fixture_controls(db, groups, *, active_intake=False, runtime_ready_hosts=0,
                     ready_hosts=False):
    row = db.execute("select v from kv where k='hold'").fetchone()
    holds = loads(row[0]) if row is not None else None
    expected_holds = expected_worker_holds(active_intake=active_intake)
    if (not isinstance(holds, dict) or set(holds) != set(ROLES)
            or any(type(holds[role]) is not bool or holds[role] is not expected
                   for role, expected in expected_holds.items())):
        raise RuntimeError("fixture worker holds changed")
    local_hosts = db.execute("select on_,no from hs where id='local'").fetchall()
    if active_intake and local_hosts != [(1, ",".join(expected_intake_skips()))]:
        raise RuntimeError("fixture local intake host state changed")
    if not active_intake and any(row[0] is None or row[0] != 0 for row in local_hosts):
        raise RuntimeError("fixture local intake host state changed")
    ready_ids = set(expected_runtime_ready_hosts(runtime_ready_hosts))
    host_rows = db.execute("select id,on_ from hs where id<>'local' order by id").fetchall()
    host_ids = {row[0] for row in host_rows}
    if ready_hosts and not ready_ids.issubset(host_ids):
        raise RuntimeError("runtime readiness fixture host disappeared")
    for host_id, on in host_rows:
        expected_on = int(ready_hosts and host_id in ready_ids)
        if on is None or on != expected_on:
            raise RuntimeError("fixture host admission changed")
    if ready_hosts:
        for host_id in ready_ids:
            config = db.execute("select dk,raw from hs where id=?", (host_id,)).fetchone()
            durable = db.execute("select count(*) from kv where k=?", (f"up:{host_id}",)).fetchone()
            if config != (1, 0):
                raise RuntimeError("runtime readiness fixture host configuration changed")
            if durable != (0,):
                raise RuntimeError("runtime readiness fixture did not isolate the process map")
    enabled = [row[0] for row in db.execute("select full from rp where on_=1 order by full")]
    if enabled != sorted([*groups, *expected_state_repositories()]):
        raise RuntimeError("fixture enabled repositories changed")


def check_live_holds(payload, *, active_intake=False):
    workers = payload.get("w")
    expected_holds = expected_worker_holds(active_intake=active_intake)
    if not isinstance(workers, dict) or any(
            not isinstance(workers.get(role), dict)
            or workers[role].get("hold") is not expected
            or "job" not in workers[role] or workers[role]["job"] is not None
            for role, expected in expected_holds.items()):
        raise RuntimeError("fixture live worker holds or admissions changed")


def write_fixture_worker_tools(root):
    tools = root / "fixture-bin"
    tools.mkdir()
    docker = tools / "docker"
    docker.write_text(
        """#!/bin/sh
case "$1" in
  info)
    case "$3" in
      '{{.NCPU}}') echo 4 ;;
      '{{.MemTotal}}') echo 8589934592 ;;
      *) echo fixture ;;
    esac ;;
  inspect)
    case "$3" in
      '{{.State.Paused}}') echo false ;;
      '{{.State.Running}}'|'{{.HostConfig.Init}}') echo true ;;
      *) echo '' ;;
    esac ;;
  image) [ "$2" = inspect ] ;;
  images) exit 0 ;;
  update|start|rm|run|build) exit 0 ;;
  *) exit 0 ;;
esac
"""
    )
    ssh = tools / "ssh"
    ssh.write_text("""#!/bin/sh
exec /bin/bash -s
""")
    docker.chmod(0o700)
    ssh.chmod(0o700)
    return tools, docker, ssh


def configure_runtime_ready_hosts(port, count):
    for host in expected_runtime_ready_hosts(count):
        response = request_json(port, "/api/host", {
            "op": "add", "id": host, "ssh": host, "dk": True,
            "ln": 1, "ci": 1, "gb": 5, "on": True, "cpu": 0, "trust": "any",
        })
        if response.get("ok") is not True:
            detail = response.get("m")
            raise RuntimeError(
                f"fixture host setup did not confirm runtime readiness: {detail}"
            )


def clear_fixture_durable_readiness(root, count):
    from watcher_process_acceptance import db_connection
    with closing(db_connection(root)) as db, db:
        db.executemany("delete from kv where k=?",
                       ((f"up:{host}",) for host in expected_runtime_ready_hosts(count)))


def rss_slope_kib_per_minute(samples):
    if len(samples) < 2:
        return 0.0
    times = [sample["elapsed_s"] for sample in samples]
    values = [sample["rss_kib"] for sample in samples]
    mean_time = statistics.mean(times)
    mean_value = statistics.mean(values)
    variance = sum((time_value - mean_time) ** 2 for time_value in times)
    if variance == 0:
        return 0.0
    covariance = sum((time_value - mean_time) * (value - mean_value)
                     for time_value, value in zip(times, values))
    return covariance / variance * 60


def prolonged_soak(port, process, root, duration, semantic, fingerprints):
    writer_stop = threading.Event()
    writer_result = {"commits": 0, "errors": []}
    request_errors = []
    rss_samples = []
    state_only = []
    state_with_cost = []
    cost_samples = []

    def write_loop():
        key = "benchmark:sqlite-soak"
        try:
            from watcher_process_acceptance import db_connection
            with closing(db_connection(root)) as db:
                counter = 0
                while not writer_stop.is_set():
                    with db:
                        db.execute(
                            "insert into kv(k,v) values(?,?) "
                            "on conflict(k) do update set v=excluded.v",
                            (key, str(counter)),
                        )
                    counter += 1
                    writer_result["commits"] = counter
                    writer_stop.wait(0.01)
                with db:
                    db.execute("delete from kv where k=?", (key,))
        except Exception as error:
            writer_result["errors"].append(type(error).__name__)

    writer = threading.Thread(target=write_loop, name="sqlite-soak-writer", daemon=True)
    writer.start()
    started = time.monotonic()
    phase_seconds = duration / 4
    phases = ((False, state_only), (True, state_with_cost),
              (True, state_with_cost), (False, state_only))
    try:
        for with_cost, state_target in phases:
            phase_stop = threading.Event()

            def request_loop(path, target):
                try:
                    while not phase_stop.is_set():
                        payload, elapsed, _ = request(port, path, timeout=30)
                        if semantic(path, payload) != fingerprints[path]:
                            raise RuntimeError("soak endpoint semantics changed")
                        target.append(elapsed)
                        if phase_stop.wait(0.01):
                            break
                except Exception as error:
                    request_errors.append(f"{path}:{type(error).__name__}")
                    phase_stop.set()

            workers = [threading.Thread(target=request_loop,
                                        args=("/api/state", state_target), daemon=True)]
            if with_cost:
                workers.append(threading.Thread(target=request_loop,
                                                args=(COST_PATH, cost_samples), daemon=True))
            for worker in workers:
                worker.start()
            phase_end = time.monotonic() + phase_seconds
            while time.monotonic() < phase_end and not phase_stop.is_set():
                memory = memory_kib(process.pid)
                rss_samples.append({"elapsed_s": time.monotonic() - started,
                                    "rss_kib": memory["rss_kib"],
                                    "peak_rss_kib": memory["peak_rss_kib"]})
                phase_stop.wait(min(1.0, max(0.0, phase_end - time.monotonic())))
            phase_stop.set()
            for worker in workers:
                worker.join(30)
                if worker.is_alive():
                    request_errors.append("request-worker:timeout")
        memory = memory_kib(process.pid)
        rss_samples.append({"elapsed_s": time.monotonic() - started,
                            "rss_kib": memory["rss_kib"],
                            "peak_rss_kib": memory["peak_rss_kib"]})
    finally:
        writer_stop.set()
        writer.join(30)
    if writer.is_alive():
        writer_result["errors"].append("writer-timeout")
    if writer_result["errors"] or request_errors:
        raise RuntimeError("synthetic SQLite soak did not complete cleanly")
    if not state_only or not state_with_cost or not cost_samples or writer_result["commits"] < duration:
        raise RuntimeError("synthetic SQLite soak produced incomplete evidence")
    return {"duration_seconds": duration, "state_only_wall_ms": state_only,
            "state_with_cost_wall_ms": state_with_cost, "cost_wall_ms": cost_samples,
            "sqlite_commits": writer_result["commits"], "rss_samples": rss_samples}


def write_fixture_gh(root):
    fake = root / "gh"
    # At 20 s the old daemon checks visibility and stars via REST, the new
    # one via GraphQL. Permit only those exact reads of a synthetic repo.
    # Record every other unexpected invocation without retaining its arguments.
    owner, name = FIXTURE_STAR_REPO.split("/")
    star = json.dumps({"data": {"repository": {"nameWithOwner": FIXTURE_STAR_REPO,
                                               "visibility": "PRIVATE", "viewerHasStarred": True}}})
    fake.write_text(
        "#!/bin/sh\n"
        "if [ \"$#\" -eq 2 ] && [ \"$1\" = api ] && [ \"$2\" = user ]; then\n"
        "  echo '{\"login\":\"tester\",\"id\":1}'\n"
        "elif [ \"$#\" -eq 4 ] && [ \"$1\" = api ] && [ \"$2\" = rate_limit ] "
        "&& [ \"$3\" = --jq ] && [ \"$4\" = .rate.remaining ]; then\n"
        "  echo 5000\n"
        f"elif [ \"$#\" -eq 4 ] && [ \"$1\" = api ] && [ \"$2\" = 'repos/{FIXTURE_STAR_REPO}' ] "
        "&& [ \"$3\" = --jq ] && [ \"$4\" = .visibility ]; then\n"
        "  echo private\n"
        f"elif [ \"$#\" -eq 2 ] && [ \"$1\" = api ] && [ \"$2\" = 'user/starred/{FIXTURE_STAR_REPO}' ]; then\n"
        "  exit 0\n"
        "elif [ \"$#\" -eq 8 ] && [ \"$1\" = api ] && [ \"$2\" = graphql ] "
        f"&& [ \"$3\" = -f ] && [ \"$4\" = 'query={STAR_QUERY}' ] "
        f"&& [ \"$5\" = -f ] && [ \"$6\" = 'owner={owner}' ] "
        f"&& [ \"$7\" = -f ] && [ \"$8\" = 'name={name}' ]; then\n"
        f"  printf '%s\\n' '{star}'\n"
        "elif [ \"$#\" -eq 5 ] && [ \"$1\" = api ] && [ \"$2\" = --paginate ] "
        "&& [ \"$3\" = -H ] && [ \"$4\" = 'Accept: application/vnd.github+json' ]; then\n"
        "  case \"$5\" in\n"
        "    repos/fixture/state-*/issues\\?state=open\\&sort=created\\&direction=asc\\&per_page=100|"
        "repos/fixture/dashboard-*/issues\\?state=open\\&sort=created\\&direction=asc\\&per_page=100)\n"
        "      echo '[]' ;;\n"
        "    *) printf '%s\\n' unexpected >> \"$0.unexpected\"; exit 99 ;;\n"
        "  esac\n"
        "else\n"
        "  printf '%s\\n' unexpected >> \"$0.unexpected\"\n"
        "  exit 99\n"
        "fi\n"
    )
    fake.chmod(0o700)
    return fake


def run_fixture(source, *, jobs, history, cost_rows, repos, samples, day, at,
                include_cost=False, dashboard_rows=0, websocket_measure=None,
                admission_history=False, active_intake=False, runtime_ready_hosts=0,
                soak_seconds=0):
    paths = (*PATHS, COST_PATH) if include_cost else PATHS
    expected_costs = expected_cost_history(history, cost_rows) if include_cost else None
    breakdown = expected_cost_breakdown(history, cost_rows, repos) if include_cost else None
    groups = dashboard_fixture(dashboard_rows, repos, at)
    semantic_groups = {**groups, **dict.fromkeys(expected_state_repositories(), [])}
    expected_dash = expected_dashboard(semantic_groups)

    def semantic(path, payload):
        if path == COST_PATH:
            return semantic_cost(payload, jobs, expected_costs, breakdown)
        signature = semantic_queue(path, payload, jobs, active_intake=active_intake,
                                   runtime_ready_hosts=runtime_ready_hosts,
                                   repository_approvals=repository_approvals)
        if path == "/api/state":
            check_live_holds(payload, active_intake=active_intake)
            if expected_dash is not None:
                signature = hashlib.sha256((signature + semantic_dashboard(payload, expected_dash)).encode()).hexdigest()
        return signature

    # Reuse the repository's isolated process and child-cleanup harness.
    from watcher_process_acceptance import (
        acceptance_directory, db_connection, isolated_network, running, stage_binary,
    )
    isolated_network()
    with acceptance_directory(prefix="apollo-http-benchmark-") as directory:
        root = Path(directory)
        binary = root / "apollo-office"
        stage_binary(source, binary)
        binary_hash = digest(binary)
        (root / "home").mkdir()
        fake = write_fixture_gh(root)
        tools, fake_docker, fake_ssh = write_fixture_worker_tools(root)
        env = {"PATH": f"{tools}:/usr/bin:/bin", "HOME": str(root / "home"), "TZ": "UTC",
               "APOLLO_OFFICE_STAR_REPO": FIXTURE_STAR_REPO,
               "APOLLO_OFFICE_GH": str(fake), "APOLLO_OFFICE_DOCKER": str(fake_docker),
               "APOLLO_OFFICE_SSH": str(fake_ssh), "APOLLO_OFFICE_CLAUDE": "/bin/false",
               "APOLLO_OFFICE_CODEX": "/bin/false", "APOLLO_OFFICE_OPENCODE": "/bin/false"}
        subprocess.run([str(binary), "--data", str(root / "data"), "status"],
                       env=env, cwd=root, check=True, capture_output=True, timeout=30)
        with closing(db_connection(root)) as db, db:
            seed(db, jobs, history, cost_rows, repos, day, at,
                 admission_history=admission_history, active_intake=active_intake)
            if admission_history:
                seed_admission_history(db, jobs, history, at)
            if include_cost:
                seed_cost_history(db, jobs, history, repos, at)
            seed_dashboard(db, groups, at)
            bind_fixture_repositories(db)
            repository_approvals = fixture_approval_contract(db)
            fixture_controls(db, groups, active_intake=active_intake,
                             runtime_ready_hosts=runtime_ready_hosts)
            before_ledger = ledger_fingerprint(db, include_cost=include_cost,
                                               admission_history=admission_history)
            seed_hash = ledger_fingerprint(db, seeded_fields_only=True, include_cost=include_cost,
                                           admission_history=admission_history)
            before_dashboard = dashboard_ledger(db)
            seed_hash = hashlib.sha256((seed_hash + before_dashboard).encode()).hexdigest()
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        observations = {path: {"wall_ms": [], "process_cpu_ms": [], "body_bytes": []}
                        for path in paths}
        fingerprints = {}
        server_env = {**env}
        if active_intake:
            # The idle diagnostic uses SQLite only. Keep the Scout worker from
            # mutating its issue-scan ledger while the benchmark samples state.
            server_env["APOLLO_OFFICE_GH"] = "/bin/false"
        with running(binary, root, server_env, port=port) as process:
            deadline = time.monotonic() + 45
            while True:
                if process.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("benchmark daemon did not start")
                try:
                    request(port, "/api/cfg", timeout=2)
                    break
                except OSError:
                    time.sleep(0.1)
            if runtime_ready_hosts:
                configure_runtime_ready_hosts(port, runtime_ready_hosts)
                clear_fixture_durable_readiness(root, runtime_ready_hosts)
            # Let Scout settle after the disabled-provider startup probe.
            # Idle intake diagnostics remain read-only and use the seeded SQLite data.
            if active_intake:
                deadline = time.monotonic() + 30
                while True:
                    if process.poll() is not None:
                        raise RuntimeError("benchmark daemon exited during Scout warmup")
                    payload, _, _ = request(port, "/api/state")
                    workers = payload.get("w")
                    scout = workers.get("scout") if isinstance(workers, dict) else None
                    reason = scout.get("idle_reason") if isinstance(scout, dict) else None
                    if reason == SCOUT_INTAKE_AVAILABLE:
                        fingerprints["/api/state"] = semantic("/api/state", payload)
                        break
                    if time.monotonic() >= deadline:
                        raise RuntimeError(
                            f"active Scout intake did not settle: {reason!r}"
                        )
                    time.sleep(0.1)
            # Warm each remaining path before timing, and establish semantic evidence.
            for path in paths:
                if active_intake and path == "/api/state":
                    continue
                payload, _, _ = request(port, path)
                fingerprints[path] = semantic(path, payload)
            for i in range(samples):
                for path in (paths if i % 2 == 0 else paths[::-1]):
                    cpu = process_cpu_ms(process.pid)
                    payload, elapsed, size = request(port, path)
                    cpu = process_cpu_ms(process.pid) - cpu
                    if semantic(path, payload) != fingerprints[path]:
                        raise RuntimeError(f"{path}: endpoint semantics changed during measurement")
                    for key, value in (("wall_ms", elapsed), ("process_cpu_ms", cpu),
                                       ("body_bytes", size)):
                        observations[path][key].append(value)
            soak = (prolonged_soak(port, process, root, soak_seconds, semantic, fingerprints)
                    if soak_seconds else None)
            websocket = (websocket_measure(port, process, root, semantic,
                                           fingerprints["/api/state"])
                         if websocket_measure is not None else None)
            memory = memory_kib(process.pid)
        if fake.with_suffix(".unexpected").exists():
            raise RuntimeError("fixture attempted an unexpected GitHub operation")
        if datetime.now(timezone.utc).date().isoformat() != day:
            raise RuntimeError("benchmark crossed UTC midnight")
        with closing(db_connection(root)) as db:
            fixture_controls(db, groups, active_intake=active_intake,
                             runtime_ready_hosts=runtime_ready_hosts,
                             ready_hosts=bool(runtime_ready_hosts))
            if fixture_approval_contract(db) != repository_approvals:
                raise RuntimeError("fixture approval contract changed")
            counts = dict(db.execute("select st,count(*) from jobs group by st"))
            expected = {"ready": jobs, **({"done": history} if history else {})}
            if counts != expected or db.execute("select count(*) from cost").fetchone() != (cost_rows,):
                raise RuntimeError("fixture jobs or cost ledger changed")
            if ledger_fingerprint(db, include_cost=include_cost,
                                  admission_history=admission_history) != before_ledger:
                raise RuntimeError("fixture job or cost row contents changed")
            if dashboard_ledger(db) != before_dashboard:
                raise RuntimeError("fixture dashboard inventory changed")
        before_ledger = hashlib.sha256((before_ledger + before_dashboard).encode()).hexdigest()
        return {"sha256": binary_hash, "observations": observations,
                "fingerprints": fingerprints, "memory": memory,
                "seed_sha256": seed_hash, "ledger_sha256": before_ledger,
                "soak": soak,
                **({"websocket": websocket} if websocket is not None else {})}


def validate_measurements(runs, paths, *, samples=None, rounds=None):
    """Reject incomplete or unbalanced evidence before calculating statistics."""
    if set(runs) not in ({"candidate"}, {"baseline", "candidate"}):
        raise ValueError("invalid benchmark variants")
    if not paths or len(set(paths)) != len(paths):
        raise ValueError("invalid benchmark endpoints")
    expected_rounds = rounds if rounds is not None else len(runs["candidate"])
    expected_samples = samples
    soak_presence = set()
    for entries in runs.values():
        if not entries or len(entries) != expected_rounds:
            raise ValueError("unbalanced benchmark rounds")
        for entry in entries:
            if (set(entry["fingerprints"]) != set(paths)
                    or set(entry["observations"]) != set(paths)):
                raise ValueError("incomplete endpoint evidence")
            for path in paths:
                if not isinstance(entry["fingerprints"][path], str) or not entry["fingerprints"][path]:
                    raise ValueError("missing semantic fingerprint")
                observed = entry["observations"][path]
                if set(observed) != {"wall_ms", "process_cpu_ms", "body_bytes"}:
                    raise ValueError("incomplete measurement metrics")
                for metric, values in observed.items():
                    if not isinstance(values, list) or not values:
                        raise ValueError("missing measurement samples")
                    if expected_samples is None:
                        expected_samples = len(values)
                    if len(values) != expected_samples:
                        raise ValueError("unbalanced measurement samples")
                    for value in values:
                        if metric == "body_bytes":
                            valid = type(value) is int and 0 < value <= MAX_BODY
                        else:
                            valid = (type(value) in (int, float)
                                     and 0 <= value <= 1e15
                                     and (metric != "wall_ms" or value > 0))
                        if not valid:
                            raise ValueError("invalid measurement")
            soak = entry.get("soak")
            soak_presence.add(soak is not None)
            if soak is not None:
                if not isinstance(soak, dict) or set(soak) != {
                        "duration_seconds", "state_only_wall_ms", "state_with_cost_wall_ms",
                        "cost_wall_ms", "sqlite_commits", "rss_samples"}:
                    raise ValueError("incomplete SQLite soak evidence")
                duration = soak["duration_seconds"]
                if type(duration) is not int or not MIN_SOAK_SECONDS <= duration <= MAX_SOAK_SECONDS:
                    raise ValueError("invalid SQLite soak duration")
                if type(soak["sqlite_commits"]) is not int or soak["sqlite_commits"] < duration:
                    raise ValueError("incomplete SQLite write evidence")
                for metric in ("state_only_wall_ms", "state_with_cost_wall_ms", "cost_wall_ms"):
                    values = soak[metric]
                    if (not isinstance(values, list) or not values
                            or any(type(value) not in (int, float) or not math.isfinite(value)
                                   or value <= 0 for value in values)):
                        raise ValueError("invalid SQLite soak latency samples")
                rss = soak["rss_samples"]
                if not isinstance(rss, list) or len(rss) < duration // 2:
                    raise ValueError("incomplete SQLite soak memory samples")
                previous = -1.0
                for sample in rss:
                    if not isinstance(sample, dict) or set(sample) != {
                            "elapsed_s", "rss_kib", "peak_rss_kib"}:
                        raise ValueError("invalid SQLite soak memory sample")
                    elapsed, current, peak = (sample["elapsed_s"], sample["rss_kib"],
                                              sample["peak_rss_kib"])
                    if (type(elapsed) not in (int, float) or not math.isfinite(elapsed)
                            or elapsed <= previous or elapsed > duration + 30
                            or type(current) is not int or type(peak) is not int
                            or current < 0 or current > peak):
                        raise ValueError("invalid SQLite soak memory sample")
                    previous = elapsed
    if len(soak_presence) > 1:
        raise ValueError("unbalanced SQLite soak evidence")


def compare(runs, paths=PATHS, *, samples=None, rounds=None):
    validate_measurements(runs, paths, samples=samples, rounds=rounds)
    results = {}
    reference = None
    seed_reference = None
    for name, entries in runs.items():
        if not entries:
            raise ValueError("missing benchmark runs")
        expected_hash = entries[0]["sha256"]
        expected_ledger = entries[0]["ledger_sha256"]
        result = {"sha256": expected_hash, "runs": len(entries),
                  "seed_sha256": entries[0]["seed_sha256"], "ledger_sha256": expected_ledger,
                  "memory_kib": [entry["memory"] for entry in entries], "endpoints": {}}
        for entry in entries:
            if entry["sha256"] != expected_hash:
                raise ValueError("binary changed between runs")
            if entry["ledger_sha256"] != expected_ledger:
                raise ValueError("fixture ledger changed between runs of the same binary")
            if seed_reference is None:
                seed_reference = entry["seed_sha256"]
            if entry["seed_sha256"] != seed_reference:
                raise ValueError("fixture seed mismatch between benchmark runs")
            if reference is None:
                reference = entry["fingerprints"]
            if entry["fingerprints"] != reference:
                raise ValueError("benchmark semantic mismatch")
        soak_entries = [entry.get("soak") for entry in entries]
        if any(value is not None for value in soak_entries):
            if any(not isinstance(value, dict) for value in soak_entries):
                raise ValueError("incomplete SQLite soak evidence")
            state_only_values = [value for soak_entry in soak_entries
                                 for value in soak_entry["state_only_wall_ms"]]
            state_cost_values = [value for soak_entry in soak_entries
                                 for value in soak_entry["state_with_cost_wall_ms"]]
            cost_values = [value for soak_entry in soak_entries
                           for value in soak_entry["cost_wall_ms"]]
            rss = [sample for soak_entry in soak_entries for sample in soak_entry["rss_samples"]]
            slopes = [rss_slope_kib_per_minute(soak_entry["rss_samples"])
                      for soak_entry in soak_entries]
            state_only_stats = summarize(state_only_values)
            state_cost_stats = summarize(state_cost_values)
            result["soak"] = {
                "duration_seconds": soak_entries[0]["duration_seconds"],
                "state_only_wall_ms": state_only_stats,
                "state_with_cost_wall_ms": state_cost_stats,
                "cost_wall_ms": summarize(cost_values),
                "state_p95_with_cost_ratio": state_cost_stats["p95"] / state_only_stats["p95"],
                "sqlite_commits": {"min": min(item["sqlite_commits"] for item in soak_entries),
                                   "max": max(item["sqlite_commits"] for item in soak_entries)},
                "rss": {"samples": len(rss),
                        "start_median_kib": statistics.median(item["rss_samples"][0]["rss_kib"]
                                                               for item in soak_entries),
                        "end_median_kib": statistics.median(item["rss_samples"][-1]["rss_kib"]
                                                             for item in soak_entries),
                        "max_kib": max(item["rss_kib"] for item in rss),
                        "peak_max_kib": max(item["peak_rss_kib"] for item in rss),
                        "slope_median_kib_per_minute": statistics.median(slopes)},
            }
        for path in paths:
            result["endpoints"][path] = {
                metric: summarize([value for entry in entries
                                   for value in entry["observations"][path][metric]])
                for metric in ("wall_ms", "process_cpu_ms", "body_bytes")}
        results[name] = result
    if "baseline" in results and "candidate" in results:
        for path in paths:
            before = results["baseline"]["endpoints"][path]["wall_ms"]["p50"]
            after = results["candidate"]["endpoints"][path]["wall_ms"]["p50"]
            results["candidate"]["endpoints"][path]["p50_speedup"] = before / after if after > 0 else None
    return results


def benchmark(candidate, baseline=None, *, jobs=500, history=10000, cost_rows=20000,
              repos=20, samples=7, rounds=2, include_cost=False, dashboard_rows=0,
              admission_history=False, active_intake=False, runtime_ready_hosts=0,
              soak_seconds=0):
    max_jobs = 20000 if admission_history else 2000
    if not (1 <= repos <= jobs <= max_jobs and 0 <= history <= 50000
            and 0 <= cost_rows <= 100000 and 3 <= samples <= 20 and 1 <= rounds <= 5
            and 0 <= dashboard_rows <= 10000 and type(runtime_ready_hosts) is int
            and 0 <= runtime_ready_hosts <= 64 and type(soak_seconds) is int
            and (soak_seconds == 0 or MIN_SOAK_SECONDS <= soak_seconds <= MAX_SOAK_SECONDS)):
        raise ValueError("fixture or sample count outside bounds")
    if soak_seconds and (not include_cost or runtime_ready_hosts == 0):
        raise ValueError("SQLite soak requires cost load and runtime readiness hosts")
    if admission_history and (history == 0 or include_cost):
        raise ValueError("admission history requires historical jobs and a queue-only comparison")
    if include_cost and not (6 <= history <= cost_rows):
        raise ValueError("cost history requires at least six historical jobs and one receipt per job")
    if baseline is not None and rounds < 2:
        raise ValueError("A/B comparison requires alternating rounds")
    sources = {"candidate": candidate}
    if baseline is not None:
        sources = {"baseline": baseline, **sources}
    runs = {name: [] for name in sources}
    day = datetime.now(timezone.utc).date().isoformat()
    at = int(time.time() * 1000)
    for i in range(rounds):
        names = list(sources)
        for name in (names if i % 2 == 0 else names[::-1]):
            runs[name].append(run_fixture(sources[name], jobs=jobs, history=history,
                                          cost_rows=cost_rows, repos=repos, samples=samples,
                                          day=day, at=at, include_cost=include_cost,
                                          dashboard_rows=dashboard_rows,
                                          admission_history=admission_history,
                                          active_intake=active_intake,
                                          runtime_ready_hosts=runtime_ready_hosts,
                                          soak_seconds=soak_seconds))
    return {"fixture": {"jobs": jobs, "history": history, "cost_rows": cost_rows,
                        "repos": repos, "samples_per_endpoint": samples, "rounds": rounds,
                        "include_cost": include_cost, "dashboard_rows_per_inventory": dashboard_rows,
                        "admission_history": admission_history,
                        "runtime_ready_hosts": runtime_ready_hosts, "soak_seconds": soak_seconds},
            "measurements": compare(runs, (*PATHS, COST_PATH) if include_cost else PATHS,
                                    samples=samples, rounds=rounds),
            "scope": "authenticated loopback HTTP; schema-specific approval blockers checked before comparing shared queue fields; "
                     "synthetic queue, optional linked PR history and dashboard inventories; "
                     "optional retained admission history; process CPU excludes children; RSS high-water includes startup; "
                     "optional runtime Docker readiness and bounded concurrent SQLite write soak are synthetic; "
                     "not production or full agent lifecycle"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--baseline", type=Path)
    for key, default in (("jobs", 500), ("history", 10000), ("cost-rows", 20000),
                         ("repos", 20), ("samples", 7), ("rounds", 2)):
        parser.add_argument("--" + key, type=int, default=default)
    parser.add_argument("--include-cost", action="store_true",
                        help="also measure /api/cost with linked historical PRs and receipts")
    parser.add_argument("--dashboard-rows", type=int, default=0,
                        help="also seed this many issues and Steward PRs in enabled repositories")
    parser.add_argument("--admission-history", action="store_true",
                        help="seed scheduling rows and retained admissions; queue-only dense workload")
    parser.add_argument("--active-intake", action="store_true",
                        help="enable the local host and exercise Scout's idle intake path")
    parser.add_argument("--runtime-ready-hosts", type=int, default=0,
                        help="configure this many synthetic Docker hosts through the runtime API")
    parser.add_argument("--soak-seconds", type=int, default=0,
                        help="run a bounded SQLite write and concurrent state/cost soak (60-300 seconds)")
    args = vars(parser.parse_args())
    args["candidate"] = args["candidate"].resolve(strict=True)
    if args["baseline"] is not None:
        args["baseline"] = args["baseline"].resolve(strict=True)
    print(json.dumps(benchmark(**args), indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
