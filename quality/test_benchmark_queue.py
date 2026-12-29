import copy
import http.client
import json
import socketserver
import sqlite3
import os
import subprocess
import tempfile
from pathlib import Path
import threading
import unittest
from contextlib import closing

from benchmark_queue import (
    DAY, PATHS, ROLES, benchmark, check_live_holds, compare, cpu_ticks, dashboard_fixture,
    COST_BREAKDOWN_KEYS, dashboard_ledger, expected_cost_breakdown, expected_cost_history,
    expected_dashboard, expected_host_setup, expected_runtime_ready_hosts,
    expected_state_repositories, expected_worker_holds,
    fixture_approval_contract, fixture_controls, ledger_fingerprint, request, seed_admission_history, seed_cost_history,
    seed_dashboard, semantic_cost,
    semantic_dashboard, semantic_queue, summarize, validate_cost_breakdown, write_fixture_gh,
)


def fixture_queue(*, approvals=True):
    lanes = ["repro", "fixer", "submit"]
    blocked = [{"reason": "paused", "lanes": lanes}, {"reason": "repository_disabled"}]
    if approvals:
        blocked.append({"reason": "repository_approval_required"})
    return {"total": 1, "unassigned_total": 1, "eligible_total": 0, "job_age_known": 1,
            "blocked_counts": {item["reason"]: 1 for item in blocked},
            "next": None, "paused": lanes, "draining": False,
            "reconciling_hunter_results": 0,
            "jobs": [{"id": 1, "age_ms": 8, "eligible": False, "blocked": blocked}]}


class QueueBenchmarkTests(unittest.TestCase):
    def test_request_deadline_bounds_drip_framing(self):
        payload = b'{"ok":true}'
        for framing in (b"Content-Length: " + str(len(payload)).encode() + b"\r\n", b""):
            for slow in (False, True):
                with self.subTest(framing=framing, slow=slow):
                    stop = threading.Event()

                    class Handler(socketserver.BaseRequestHandler):
                        def handle(self):
                            self.request.recv(4096)
                            try:
                                self.request.sendall(
                                    b"HTTP/1.1 200 OK\r\nConnection: close\r\n"
                                    + framing + b"\r\n"
                                )
                                for byte in payload:
                                    if slow and stop.wait(0.04):
                                        return
                                    self.request.sendall(bytes([byte]))
                            except OSError:
                                pass

                    with socketserver.TCPServer(("127.0.0.1", 0), Handler) as server:
                        server.timeout = 3
                        worker = threading.Thread(target=server.handle_request)
                        worker.start()
                        try:
                            port = server.server_address[1]
                            if slow:
                                with self.assertRaises((OSError, http.client.HTTPException)):
                                    request(port, "/api/queue", timeout=0.2)
                            else:
                                result, _, size = request(port, "/api/queue", timeout=2)
                                self.assertEqual(result, {"ok": True})
                                self.assertEqual(size, len(payload))
                        finally:
                            stop.set()
                            worker.join(4)
                        self.assertFalse(worker.is_alive())

    def test_request_rejects_incomplete_ambiguous_and_duplicate_json(self):
        payload = b'{"ok":true}'
        length = str(len(payload)).encode()
        chunked = b"%x\r\n" % len(payload) + payload + b"\r\n0\r\n\r\n"
        cl = b"Content-Length: " + length + b"\r\n"
        te = b"Transfer-Encoding: chunked\r\n"
        cases = (
            (cl, payload, True),
            (te, chunked, True),
            (b"", payload, True),
            (b"Content-Length: 100\r\n", payload, False),
            (cl + cl, payload, False),
            (b"Content-Length: +" + length + b"\r\n", payload, False),
            (b"Transfer-Encoding: gzip\r\n", payload, False),
            (cl + te, chunked, False),
            (te + te, chunked, False),
            (b"", b'{"ok":false,"ok":true}', False),
            (b"Content-Length: invalid\r\n", payload, False),
        )
        for headers, body, valid in cases:
            with self.subTest(headers=headers, body=body):
                class Handler(socketserver.BaseRequestHandler):
                    def handle(self):
                        self.request.recv(4096)
                        self.request.sendall(
                            b"HTTP/1.1 200 OK\r\nConnection: close\r\n"
                            + headers + b"\r\n" + body
                        )

                with socketserver.TCPServer(("127.0.0.1", 0), Handler) as server:
                    server.timeout = 3
                    worker = threading.Thread(target=server.handle_request)
                    worker.start()
                    try:
                        port = server.server_address[1]
                        if valid:
                            result, elapsed, size = request(port, "/api/queue", timeout=2)
                            self.assertEqual(result, {"ok": True})
                            self.assertGreaterEqual(elapsed, 0)
                            self.assertEqual(size, len(payload))
                        else:
                            with self.assertRaises((ValueError, RuntimeError, http.client.HTTPException)):
                                request(port, "/api/queue", timeout=2)
                    finally:
                        worker.join(4)
                    self.assertFalse(worker.is_alive())

    def test_summary_nearest_rank_and_median(self):
        self.assertEqual(summarize([4, 1, 2, 3]), {"samples": 4, "p50": 2.5, "p95": 4})
        for invalid in ([], [-1], [float("nan")]):
            with self.assertRaises(ValueError):
                summarize(invalid)

    def test_proc_stat_comm_with_parenthesis(self):
        self.assertEqual(cpu_ticks("123 (name) with spaces) S " +
                                  " ".join(str(i) for i in range(1, 20))), 23)

    def test_queue_requires_actual_evaluation_and_stable_semantics(self):
        queue = fixture_queue()
        first = semantic_queue("/api/queue", queue, 1)
        queue["jobs"][0]["age_ms"] = 20
        self.assertEqual(semantic_queue("/api/queue", queue, 1), first)
        queue["jobs"][0]["id"] = 2
        self.assertNotEqual(semantic_queue("/api/queue", queue, 1), first)
        state = {
            "w": {"scout": {
                "idle_reason": "Sem tarefa atribuída; entrada de trabalho disponível para avaliação",
            }},
            "ops": {
                "waiting": 1, "paused": False,
                "blocked_hunts": [
                    {"repo": "fixture/state-000", "health": {
                        "blocked": True, "failures": 3, "stage": "fixture", "exit_code": 17}},
                    {"repo": "fixture/state-001", "health": {
                        "blocked": True, "failures": None, "stage": "storage_write_failed",
                        "exit_code": None}},
                    {"repo": "fixture/state-002", "health": {
                        "blocked": True, "failures": None, "stage": "state_unavailable",
                        "exit_code": None}},
                ],
                "queue_diagnostics": queue,
            },
            "diag": {
                "hosts": [{"id": "local", "on": True},
                          *({"id": host, "setup_pending": pending}
                            for host, pending in expected_host_setup())]
            },
        }
        first_state = semantic_queue("/api/state", state, 1, active_intake=True)
        historical = copy.deepcopy(state)
        historical["ops"]["queue_diagnostics"] = fixture_queue(approvals=False)
        self.assertEqual(first_state, semantic_queue("/api/state", historical, 1,
                                                     active_intake=True, repository_approvals=False))
        with self.assertRaises(ValueError):
            semantic_queue("/api/state", historical, 1, active_intake=True)
        with self.assertRaises(ValueError):
            semantic_queue("/api/state", state, 1, active_intake=True, repository_approvals=False)
        ready_state = copy.deepcopy(state)
        ready_id = expected_runtime_ready_hosts(1)[0]
        ready_state["diag"]["hosts"].append({
            "id": ready_id, "on": True, "up": True,
            "preparing": False, "setup_pending": False,
        })
        ready_signature = semantic_queue("/api/state", ready_state, 1,
                                         active_intake=True, runtime_ready_hosts=1)
        self.assertNotEqual(first_state, ready_signature)
        ready_state["diag"]["hosts"][-1]["up"] = False
        with self.assertRaisesRegex(ValueError, "runtime Docker readiness"):
            semantic_queue("/api/state", ready_state, 1,
                           active_intake=True, runtime_ready_hosts=1)
        inactive_state = copy.deepcopy(state)
        inactive_state["diag"]["hosts"].pop(0)
        self.assertTrue(semantic_queue("/api/state", inactive_state, 1))
        state["diag"]["hosts"][1]["setup_pending"] = False
        with self.assertRaises(ValueError):
            semantic_queue("/api/state", state, 1, active_intake=True)
        state["diag"]["hosts"][1]["setup_pending"] = True
        state["ops"]["paused"] = True
        with self.assertRaises(ValueError):
            semantic_queue("/api/state", state, 1, active_intake=True)
        self.assertTrue(first_state)

    def test_historical_queue_compares_only_after_validating_both_approval_contracts(self):
        approval = "repository_approval_required"
        original = fixture_queue()
        historical = fixture_queue(approvals=False)
        baseline = semantic_queue("/api/queue", historical, 1, repository_approvals=False)
        current = copy.deepcopy(original)
        self.assertEqual(semantic_queue("/api/queue", current, 1), baseline)
        self.assertEqual(current, original)
        with self.assertRaises(ValueError):
            semantic_queue("/api/queue", historical, 1)
        with self.assertRaises(ValueError):
            semantic_queue("/api/queue", current, 1, repository_approvals=False)
        for change in (
            lambda q: q["blocked_counts"].pop(approval),
            lambda q: q["blocked_counts"].update({approval: True}),
            lambda q: q["blocked_counts"].update({approval: 2}),
            lambda q: q["blocked_counts"].update({"other": 1}),
            lambda q: q["jobs"][0]["blocked"].pop(),
            lambda q: q["jobs"][0]["blocked"].append({"reason": approval}),
            lambda q: q["jobs"][0]["blocked"][-1].update({"detail": "unknown"}),
            lambda q: q["jobs"][0]["blocked"].reverse(),
            lambda q: q["jobs"][0].update(eligible=True),
            lambda q: q.update(next=1),
            lambda q: q.update(draining=0),
            lambda q: q.update(reconciling_hunter_results=False),
            lambda q: q.update(reconciling_hunter_results=1),
        ):
            altered = copy.deepcopy(original)
            change(altered)
            with self.subTest(altered=altered), self.assertRaises(ValueError):
                semantic_queue("/api/queue", altered, 1)
        current["jobs"][0]["title"] = "unexpected"
        self.assertNotEqual(semantic_queue("/api/queue", current, 1), baseline)

    def test_queue_approval_contract_uses_the_local_schema_and_refuses_partial_receipts(self):
        with closing(sqlite3.connect(":memory:")) as db:
            with self.assertRaises(ValueError):
                fixture_approval_contract(db)
            db.execute("pragma user_version=16")
            self.assertFalse(fixture_approval_contract(db))
            db.execute("create table repository_jobs(job integer)")
            with self.assertRaises(ValueError):
                fixture_approval_contract(db)
            db.execute("pragma user_version=26")
            with self.assertRaises(ValueError):
                fixture_approval_contract(db)
            db.executescript("create table repository_bindings(full text,owner_id,repository_id,approved);"
                             "create table rp(id integer primary key,full text,on_ integer);"
                             "insert into rp values(1,'fixture/r000',0);")
            self.assertTrue(fixture_approval_contract(db))
            db.execute("insert into repository_jobs values(1)")
            with self.assertRaises(ValueError):
                fixture_approval_contract(db)
            db.execute("delete from repository_jobs")
            db.execute("insert into repository_bindings values('fixture/r000',1,2,1)")
            with self.assertRaises(ValueError):
                fixture_approval_contract(db)
            db.execute("update rp set on_=1")
            self.assertTrue(fixture_approval_contract(db))
            db.execute("update repository_bindings set repository_id=5")
            with self.assertRaises(ValueError):
                fixture_approval_contract(db)
            db.execute("delete from repository_bindings")
            with self.assertRaises(ValueError):
                fixture_approval_contract(db)

    def test_ledger_fingerprint_detects_changes_without_count_changes(self):
        with closing(sqlite3.connect(":memory:")) as db:
            db.executescript(
                "create table jobs(id integer primary key, d text, st text);"
                "create table cost(id integer primary key, usd real, state text);"
                "insert into jobs values(1,'{}','ready');"
                "insert into jobs values(2,'{}','done');"
                "insert into cost values(1,0.01,'settled');"
            )
            before = ledger_fingerprint(db)
            for sql in ("update jobs set d='{\"changed\":true}' where id=1",
                        "update cost set usd=0.02 where id=1",
                        "update jobs set id=3 where id=2"):
                db.execute("savepoint mutation")
                db.execute(sql)
                self.assertEqual(db.execute("select count(*) from jobs").fetchone(), (2,))
                self.assertEqual(db.execute("select count(*) from cost").fetchone(), (1,))
                self.assertNotEqual(ledger_fingerprint(db), before)
                db.execute("rollback to mutation")
                db.execute("release mutation")
                self.assertEqual(ledger_fingerprint(db), before)

    def test_dense_admission_history_is_seeded_and_fingerprinted(self):
        for jobs, history in ((2, 3), (100, 1000), (20000, 50000)):
            with self.subTest(jobs=jobs, history=history), closing(sqlite3.connect(":memory:")) as db:
                db.executescript(
                    "create table jobs(id integer primary key,st text);"
                    "create table cost(id integer primary key);"
                    "create table job_schedule(job integer primary key,"
                    "manual_priority integer check(manual_priority between 0 and 3),"
                    "retry_after integer not null default 0,retry_reason text not null default '',"
                    "admitted_at integer not null default 0);"
                )
                db.executemany("insert into jobs values(?,?)",
                               ((i + 1, "ready" if i < jobs else "done")
                                for i in range(jobs + history)))
                seed_admission_history(db, jobs, history, 1000 * DAY)
                self.assertEqual(db.execute("select count(*) from job_schedule").fetchone(),
                                 (jobs + history,))
                self.assertEqual(db.execute(
                    "select count(*) from job_schedule s join jobs j on j.id=s.job "
                    "where j.st='ready' and s.admitted_at=0 and s.manual_priority between 0 and 3"
                ).fetchone(), (jobs,))
                self.assertEqual(db.execute(
                    "select count(*) from job_schedule s join jobs j on j.id=s.job "
                    "where j.st='done' and s.admitted_at>0 and s.manual_priority is null"
                ).fetchone(), (history,))
                before = ledger_fingerprint(db, admission_history=True)
                db.execute("update job_schedule set admitted_at=admitted_at+1 where job=?",
                           (jobs + 1,))
                self.assertNotEqual(ledger_fingerprint(db, admission_history=True), before)
        for kwargs in ({"jobs": 20001, "admission_history": True},
                       {"jobs": 2001}, {"history": 0, "admission_history": True},
                       {"include_cost": True, "admission_history": True},
                       {"runtime_ready_hosts": 65}, {"soak_seconds": 59},
                       {"soak_seconds": 301, "include_cost": True, "runtime_ready_hosts": 16},
                       {"soak_seconds": 60, "include_cost": True}):
            with self.subTest(kwargs=kwargs), self.assertRaises(ValueError):
                benchmark(None, **kwargs)

    def test_comparison_requires_same_semantics_and_binary(self):
        def run(binary, wall, signature="same", seed="seed", ledger="ledger"):
            return {"sha256": binary, "memory": {}, "seed_sha256": seed,
                    "ledger_sha256": ledger,
                    "fingerprints": dict.fromkeys(PATHS, signature),
                    "observations": {path: {"wall_ms": [wall], "process_cpu_ms": [0],
                                            "body_bytes": [100]} for path in PATHS}}
        result = compare({"baseline": [run("a", 100)], "candidate": [run("b", 10)]})
        self.assertEqual(result["candidate"]["endpoints"]["/api/state"]["p50_speedup"], 10)
        with self.assertRaises(ValueError):
            compare({"baseline": [run("a", 100)], "candidate": [run("b", 10, "different")]})
        with self.assertRaises(ValueError):
            compare({"candidate": [run("b", 10), run("c", 10)]})
        with self.assertRaisesRegex(ValueError, "seed mismatch"):
            compare({"baseline": [run("a", 100)], "candidate": [run("b", 10, seed="other")]})
        with self.assertRaisesRegex(ValueError, "ledger changed"):
            compare({"candidate": [run("b", 10), run("b", 10, ledger="other")]})
        result = compare({"baseline": [run("a", 100, ledger="old-schema")],
                          "candidate": [run("b", 10, ledger="new-schema")]})
        self.assertEqual(result["candidate"]["seed_sha256"], "seed")
        self.assertEqual(result["candidate"]["ledger_sha256"], "new-schema")

    def test_comparison_rejects_unbalanced_or_incomplete_evidence(self):
        def run():
            return {"sha256": "binary", "memory": {}, "seed_sha256": "seed",
                    "ledger_sha256": "ledger", "fingerprints": dict.fromkeys(PATHS, "same"),
                    "observations": {path: {"wall_ms": [1.0, 2.0], "process_cpu_ms": [0, 1],
                                            "body_bytes": [100, 100]} for path in PATHS}}
        good = {"baseline": [run(), run()], "candidate": [run(), run()]}
        self.assertEqual(compare(good, samples=2, rounds=2)["candidate"]["runs"], 2)

        for mutate in (
                lambda r: r["baseline"].pop(),
                lambda r: r["candidate"][0]["fingerprints"].pop(PATHS[0]),
                lambda r: r["candidate"][0]["fingerprints"].update({PATHS[0]: ""}),
                lambda r: r["candidate"][0]["observations"].pop(PATHS[0]),
                lambda r: r["candidate"][0]["observations"][PATHS[0]].pop("process_cpu_ms"),
                lambda r: r["candidate"][0]["observations"][PATHS[0]]["wall_ms"].pop(),
                lambda r: r["candidate"][0]["observations"][PATHS[0]]["wall_ms"].append(3.0),
                lambda r: r["candidate"][0]["observations"][PATHS[0]]["wall_ms"].__setitem__(0, 0),
                lambda r: r["candidate"][0]["observations"][PATHS[0]]["wall_ms"].__setitem__(0, True),
                lambda r: r["candidate"][0]["observations"][PATHS[0]]["process_cpu_ms"].__setitem__(0, -1),
                lambda r: r["candidate"][0]["observations"][PATHS[0]]["process_cpu_ms"].__setitem__(0, float("inf")),
                lambda r: r["candidate"][0]["observations"][PATHS[0]]["body_bytes"].__setitem__(0, 0),
                lambda r: r["candidate"][0]["observations"][PATHS[0]]["body_bytes"].__setitem__(0, 1.5),
                lambda r: r["candidate"][0]["observations"][PATHS[0]]["body_bytes"].__setitem__(0, 9 * 1024 * 1024)):
            with self.subTest(mutation=mutate):
                bad = copy.deepcopy(good)
                mutate(bad)
                with self.assertRaises(ValueError):
                    compare(bad, samples=2, rounds=2)

        with self.assertRaisesRegex(ValueError, "unbalanced"):
            compare(good, samples=3, rounds=2)
        with self.assertRaisesRegex(ValueError, "unbalanced"):
            compare(good, samples=2, rounds=3)
        self.assertEqual(compare({"candidate": [run()]})["candidate"]["runs"], 1)

    def test_cost_history_fixture_links_every_job_and_preserves_cohorts(self):
        with closing(sqlite3.connect(":memory:")) as db:
            db.executescript(
                "create table jobs(id integer primary key,repo text,pr int,t0 int,t1 int);"
                "create table prs(repo text,num int,st text,d text,t0 int,primary key(repo,num));"
                "create table fix_attempts(job int,attempt int,model text,started int,"
                "finished int,elapsed_ms int,outcome text);"
                "create table cost(id integer primary key,job int,repo text,t int,day text,sub int,usd real);"
                "create table job_phase_log(job int,t int);"
            )
            at = 1000 * DAY
            db.executemany("insert into jobs values(?,'fixture/r000',null,?,?)",
                           ((i, at - 60000, at - 60000) for i in range(1, 10)))
            db.executemany("insert into cost(id) values(?)", ((i,) for i in range(1, 16)))
            db.execute("insert into job_phase_log select id,t0 from jobs")
            seed_cost_history(db, jobs=2, history=7, repos=2, at=at)
            self.assertEqual(db.execute("select count(*) from prs").fetchone(), (4,))
            self.assertEqual(db.execute("select count(distinct job) from cost").fetchone(), (7,))
            self.assertEqual(db.execute("select count(*) from fix_attempts").fetchone(), (7,))
            self.assertEqual(db.execute(
                "select count(*) from cost c join jobs j on c.job=j.id where c.repo<>j.repo"
            ).fetchone(), (0,))
            self.assertEqual(db.execute(
                "select count(*) from job_phase_log l join jobs j on l.job=j.id where l.t<>j.t0"
            ).fetchone(), (0,))

    def test_cost_breakdown_checks_every_group_and_receipt(self):
        expected = expected_cost_breakdown(7, 15, 2)
        self.assertEqual(expected["stats"][("fixture/r000", "fixer", "fixture")],
                         {"jobs": 2, "prs": 2, "mg": 2, "cl": 0, "usd": 0.625, "sub": 1})
        self.assertEqual(expected["stats"][("fixture/r001", "fixer", "fixture")]["usd"], 0.75)
        self.assertEqual(expected["repos"][("fixture/r000",)],
                         {"jobs": 2, "usd": 0.375, "val": 0.25})
        self.assertEqual(expected["repos"][("fixture/r001",)],
                         {"jobs": 1, "usd": 0.125, "val": 0.125})
        self.assertEqual(expected["fixer_metrics"][("fixture-0",)]["attempts"], 3)
        self.assertEqual(expected["fixer_metrics"][("fixture-1",)]["attempts"], 2)
        self.assertEqual(expected["lesson_exposure_metrics"][("fixture/r001", "fixture-0", "unknown")],
                         {"samples": 2, "accepted": 2, "verification_failures": 0, "review_rejections": 0})
        self.assertEqual(expected["first_pass_by_repo"][("fixture/r001", "fixture-0")]["samples"], 2)
        payload = {section: [dict(zip(keys, key)) | values
                             for key, values in expected[section].items()]
                   for section, keys in COST_BREAKDOWN_KEYS.items()}
        for rows in payload.values():
            rows.reverse()
        validate_cost_breakdown(payload, expected)
        for section, keys in COST_BREAKDOWN_KEYS.items():
            for mutation in ("missing", "empty", "duplicate", "wrong_key", "bool",
                             "missing_field", "wrong_value"):
                with self.subTest(section=section, mutation=mutation):
                    bad = copy.deepcopy(payload)
                    rows = bad[section]
                    values = next(iter(expected[section].values()))
                    field = next(k for k, v in values.items() if type(v) is int)
                    if mutation == "missing":
                        del bad[section]
                    elif mutation == "empty":
                        bad[section] = []
                    elif mutation == "duplicate":
                        rows[-1] = copy.deepcopy(rows[0])
                    elif mutation == "wrong_key":
                        rows[0][keys[0]] = "unknown"
                    elif mutation == "bool":
                        rows[0][field] = True
                    elif mutation == "missing_field":
                        del rows[0][field]
                    else:
                        rows[0][field] += 1
                    with self.assertRaisesRegex(ValueError, "cost breakdown"):
                        validate_cost_breakdown(bad, expected)

    def test_cost_semantics_require_both_cohorts_and_full_cost(self):
        at = 1000 * DAY

        expected = expected_cost_history(7, 15)
        self.assertEqual(expected, {1: [3, 2, 4, 3], 40: [2, 1, 2, 2], 120: [2, 1, 2, 2]})

        def window(start, end, days, jobs, prs, samples, paid, sub):
            return {"from": start, "to": end, "days": days,
                    "total": {"jobs": jobs, "prs": {"opened": prs}, "validated_fixes": prs,
                              "first_pass": {"samples": samples, "accepted": samples},
                              "cost": {"validated_with_complete_cost": prs,
                                       "validated_with_unknown_cost": 0,
                                       "paid_usd_per_validated_fix": paid * 0.125 / prs,
                                       "subscription_value_usd_per_validated_fix": sub * 0.125 / prs}},
                    "consumption_by_repo_model": [
                        {"receipts": paid + sub, "unknown_receipts": 0,
                         "known_paid_usd": paid * 0.125,
                         "known_subscription_value_usd": sub * 0.125}]}

        payload = {"ops_metrics": {"generated_at": at,
                                  "current": window(at - 30 * DAY, at + 1, 30, 5, 2, 3, 4, 3),
                                  "baseline": window(at - 90 * DAY, at - 30 * DAY, 60, 2, 1, 2, 2, 2)}}
        breakdown = expected_cost_breakdown(7, 15, 2)
        for section, keys in COST_BREAKDOWN_KEYS.items():
            payload[section] = [dict(zip(keys, key)) | values
                                for key, values in breakdown[section].items()]
        before = semantic_cost(payload, 2, expected, breakdown)
        shifted = copy.deepcopy(payload)
        shifted["ops_metrics"]["generated_at"] += 17
        for name in ("current", "baseline"):
            shifted["ops_metrics"][name]["from"] += 17
            shifted["ops_metrics"][name]["to"] += 17
        self.assertEqual(semantic_cost(shifted, 2, expected, breakdown), before)
        shifted["ops_metrics"]["current"]["total"]["cost"]["validated_with_unknown_cost"] = 1
        with self.assertRaises(ValueError):
            semantic_cost(shifted, 2, expected, breakdown)
        shifted = copy.deepcopy(payload)
        shifted["ops_metrics"]["baseline"]["from"] += 1
        with self.assertRaises(ValueError):
            semantic_cost(shifted, 2, expected, breakdown)
        shifted = copy.deepcopy(payload)
        shifted["ops_metrics"]["current"]["total"]["extra_metric"] = 1
        self.assertNotEqual(semantic_cost(shifted, 2, expected, breakdown), before)
        for name in ("current", "baseline"):
            for field in ("paid_usd_per_validated_fix", "subscription_value_usd_per_validated_fix"):
                shifted = copy.deepcopy(payload)
                shifted["ops_metrics"][name]["total"]["cost"][field] = 0
                with self.subTest(window=name, field=field), self.assertRaisesRegex(ValueError, "amount"):
                    semantic_cost(shifted, 2, expected, breakdown)
            for field, value in (("receipts", 0), ("unknown_receipts", 1),
                                 ("known_paid_usd", 0), ("known_subscription_value_usd", 0)):
                shifted = copy.deepcopy(payload)
                shifted["ops_metrics"][name]["consumption_by_repo_model"][0][field] = value
                with self.subTest(window=name, field=field), self.assertRaises(ValueError):
                    semantic_cost(shifted, 2, expected, breakdown)
            shifted = copy.deepcopy(payload)
            shifted["ops_metrics"][name]["total"]["first_pass"]["accepted"] = 0
            with self.assertRaises(ValueError):
                semantic_cost(shifted, 2, expected, breakdown)
        with self.assertRaisesRegex(ValueError, "cost history requires"):
            benchmark(None, history=5, include_cost=True)
        with self.assertRaisesRegex(ValueError, "cost history requires"):
            benchmark(None, history=10, cost_rows=9, include_cost=True)

    def test_fixture_controls_reject_live_and_durable_admission_changes(self):
        expected_holds = expected_worker_holds(active_intake=True)
        live = {"w": {role: {"hold": expected_holds[role], "job": None} for role in ROLES}}
        check_live_holds(live, active_intake=True)
        for role in ROLES:
            for field, value in (
                    ("hold", not expected_holds[role]),
                    ("hold", int(expected_holds[role])),
                    ("job", 1)):
                bad = copy.deepcopy(live)
                bad["w"][role][field] = value
                with self.assertRaises(RuntimeError):
                    check_live_holds(bad, active_intake=True)
            bad = copy.deepcopy(live)
            del bad["w"][role]["job"]
            with self.assertRaises(RuntimeError):
                check_live_holds(bad, active_intake=True)
        with closing(sqlite3.connect(":memory:")) as db:
            db.executescript("create table kv(k text primary key,v text);"
                             "create table hs(id text primary key,on_ int,no text not null default '');"
                             "create table rp(full text,on_ int);"
                             "insert into hs values('local',1,''),('fixture/host-000',0,'');"
                             "insert into rp values('disabled',0),('enabled',1);")
            db.executemany("insert into rp values(?,1)",
                           ((repo,) for repo in expected_state_repositories()))
            db.execute("update hs set no=? where id='local'",
                       (",".join(expected_state_repositories()[:-1]),))
            db.execute("insert into kv values('hold',?)", (json.dumps(expected_holds),))
            fixture_controls(db, {"enabled": []}, active_intake=True)
            for sql in ("delete from kv",
                        "update kv set v=json_set(v,'$.scout',1) where k='hold'",
                        "update hs set on_=1", "update hs set on_=null",
                        "update hs set no='' where id='local'",
                        "update rp set on_=1 where full='disabled'",
                        "update rp set on_=0 where full='enabled'"):
                db.execute("savepoint mutation")
                db.execute(sql)
                with self.assertRaises(RuntimeError):
                    fixture_controls(db, {"enabled": []}, active_intake=True)
                db.execute("rollback to mutation")
                db.execute("release mutation")
            fixture_controls(db, {"enabled": []}, active_intake=True)
            db.execute("savepoint missing_local")
            db.execute("delete from hs where id='local'")
            with self.assertRaises(RuntimeError):
                fixture_controls(db, {"enabled": []}, active_intake=True)
            db.execute("rollback to missing_local")
            db.execute("release missing_local")
            db.execute("update hs set on_=0 where id='local'")
            db.execute("update kv set v=? where k='hold'",
                       (json.dumps(expected_worker_holds()),))
            fixture_controls(db, {"enabled": []})
            db.execute("delete from hs where id='local'")
            fixture_controls(db, {"enabled": []})

    def test_runtime_readiness_fixture_requires_map_only_confirmation(self):
        with closing(sqlite3.connect(":memory:")) as db:
            db.executescript(
                "create table kv(k text primary key,v text);"
                "create table hs(id text primary key,on_ int,dk int,raw int,no text not null default '');"
                "create table rp(full text,on_ int);"
                "insert into hs values('local',0,0,0,'');"
            )
            db.executemany("insert into hs(id,on_,dk,raw) values(?,1,1,0)",
                           ((host,) for host in expected_runtime_ready_hosts(2)))
            db.executemany("insert into rp values(?,1)",
                           ((repo,) for repo in expected_state_repositories()))
            db.execute("insert into kv values('hold',?)",
                       (json.dumps(expected_worker_holds()),))
            fixture_controls(db, {}, runtime_ready_hosts=2, ready_hosts=True)
            host = expected_runtime_ready_hosts(2)[0]
            db.execute("insert into kv values(?, 'true')", (f"up:{host}",))
            with self.assertRaisesRegex(RuntimeError, "process map"):
                fixture_controls(db, {}, runtime_ready_hosts=2, ready_hosts=True)
            db.execute("delete from kv where k=?", (f"up:{host}",))
            db.execute("update hs set raw=1 where id=?", (host,))
            with self.assertRaisesRegex(RuntimeError, "configuration changed"):
                fixture_controls(db, {}, runtime_ready_hosts=2, ready_hosts=True)

    @unittest.skipUnless(os.name == "posix" and Path("/bin/sh").is_file(), "POSIX benchmark harness")
    def test_fixture_gh_allows_read_only_fixture_scans_and_records_other_calls(self):
        with tempfile.TemporaryDirectory() as directory:
            fake = write_fixture_gh(Path(directory))
            read_only_calls = (
                (["api", "user"], '{"login":"tester","id":1}'),
                (["api", "rate_limit", "--jq", ".rate.remaining"], "5000"),
                (["api", "--paginate", "-H", "Accept: application/vnd.github+json",
                  "repos/fixture/state-000/issues?state=open&sort=created&direction=asc&per_page=100"],
                 "[]"),
                (["api", "--paginate", "-H", "Accept: application/vnd.github+json",
                  "repos/fixture/dashboard-0000/issues?state=open&sort=created&direction=asc&per_page=100"],
                 "[]"),
            )
            for args, expected in read_only_calls:
                result = subprocess.run([str(fake), *args], capture_output=True, text=True, check=True)
                self.assertEqual(result.stdout.strip(), expected)
            marker = fake.with_suffix(".unexpected")
            self.assertFalse(marker.exists())
            invalid_calls = (
                ["api", "user", "--method", "POST"],
                ["api", "rate_limit", "--jq", "unexpected"],
                ["pr", "merge", "private"],
                ["api", "user", "--paginate"],
                ["api", "--paginate", "-H", "Accept: application/vnd.github+json",
                 "repos/external/private/issues?state=open&sort=created&direction=asc&per_page=100"],
                ["api", "--method", "POST", "repos/fixture/state-000/issues"],
            )
            for args in invalid_calls:
                result = subprocess.run([str(fake), *args], capture_output=True, text=True)
                self.assertEqual(result.returncode, 99)
            self.assertEqual(marker.read_text().splitlines(), ["unexpected"] * len(invalid_calls))

    @unittest.skipUnless(os.name == "posix" and Path("/bin/sh").is_file(), "POSIX benchmark harness")
    def test_delayed_star_checks_are_read_only_and_limited_to_the_synthetic_repository(self):
        query = ("query($owner:String!,$name:String!){repository(owner:$owner,name:$name)"
                 "{nameWithOwner visibility viewerHasStarred}}")
        self.assertIn(f'"{query}"', (Path(__file__).resolve().parents[1] / "src/star.rs").read_text())
        visibility = ["api", "repos/fixture/stars", "--jq", ".visibility"]
        starred = ["api", "user/starred/fixture/stars"]
        graphql = ["api", "graphql", "-f", "query=" + query, "-f", "owner=fixture", "-f", "name=stars"]
        with tempfile.TemporaryDirectory() as directory:
            fake = write_fixture_gh(Path(directory))
            marker = fake.with_suffix(".unexpected")

            def invoke(args, *, check=True):
                return subprocess.run([str(fake), *args], capture_output=True, text=True, check=check, timeout=5)

            self.assertEqual(invoke(visibility).stdout.strip(), "private")
            self.assertEqual(invoke(starred).stdout, "")
            self.assertEqual(json.loads(invoke(graphql).stdout), {"data": {"repository": {
                "nameWithOwner": "fixture/stars", "visibility": "PRIVATE", "viewerHasStarred": True}}})
            self.assertFalse(marker.exists())
            invalid = (["api", "-X", "PUT", starred[1]], [*starred, "--method", "DELETE"],
                       ["api", "user/starred/other/stars"], [*visibility[:-1], ".name"],
                       [*graphql[:-1], "name=other"], [*graphql[:5], "owner=other", *graphql[6:]],
                       [*graphql[:3], "query=mutation{unexpected}", *graphql[4:]], [*graphql, "--verbose"])
            for args in invalid:
                self.assertEqual(invoke(args, check=False).returncode, 99)
            self.assertEqual(marker.read_text().splitlines(), ["unexpected"] * len(invalid))

    def test_state_repository_fixture_is_bounded_and_semantically_checked(self):
        names = expected_state_repositories()
        self.assertEqual(len(names), 128)
        self.assertEqual(names[0], "fixture/state-000")
        self.assertEqual(names[-1], "fixture/state-127")
        payload = {
            "w": {"scout": {
                "idle_reason": "Sem tarefa atribuída; entrada de trabalho disponível para avaliação",
            }},
            "ops": {
                "waiting": 1,
                "paused": False,
                "blocked_hunts": [
                    {"repo": "fixture/state-000", "health": {
                        "blocked": True, "failures": 3, "stage": "fixture", "exit_code": 17}},
                    {"repo": "fixture/state-001", "health": {
                        "blocked": True, "failures": None, "stage": "storage_write_failed",
                        "exit_code": None}},
                    {"repo": "fixture/state-002", "health": {
                        "blocked": True, "failures": None, "stage": "state_unavailable",
                        "exit_code": None}},
                ],
                "queue_diagnostics": {
                    "unassigned_total": 1, "eligible_total": 0, "job_age_known": 1,
                    "blocked_counts": fixture_queue()["blocked_counts"],
                },
            },
            "diag": {"hosts": [
                {"id": "local", "on": True},
                *({"id": host, "setup_pending": pending}
                  for host, pending in expected_host_setup()),
            ]},
        }
        semantic_queue("/api/state", payload, 1, active_intake=True)
        payload["ops"]["blocked_hunts"].pop()
        with self.assertRaises(ValueError):
            semantic_queue("/api/state", payload, 1, active_intake=True)

    def test_dashboard_fixture_exercises_full_counts_and_bounded_previews(self):
        for rows, repos in ((1, 1), (39, 2), (40, 3), (41, 3), (79, 2),
                            (80, 20), (81, 20), (1000, 20), (3, 20)):
            with self.subTest(rows=rows, repos=repos), closing(sqlite3.connect(":memory:")) as db:
                db.executescript(
                    "create table rp(full text unique,on_ int,hunt int,iss int,auto_merge int,"
                    "ci text,maxo int,maxd int,bud real);"
                    "create table github_issues(repo text not null,num int not null,title text not null,"
                    "url text not null,author text default '',updated text default '',labels text default '[]',"
                    "assignees text default '[]',seen_at int not null default 0,is_open int not null default 1,"
                    "skip_reason text default '',primary key(repo,num));"
                    "create table kv(k text primary key,v text);"
                )
                groups = dashboard_fixture(rows, repos, 1000 * DAY)
                seed_dashboard(db, groups, 1000 * DAY)
                expected = expected_dashboard(groups)
                summary = [dict(zip(("repo", "open", "waiting", "filtered"), row))
                           for row in db.execute("select repo,count(*),sum(skip_reason=''),"
                                                 "sum(skip_reason!='') from github_issues group by repo order by repo")]
                issues = [dict(zip(("repo", "num", "status"), row))
                          for row in db.execute("select repo,num,case when skip_reason='' then 'waiting' "
                                                "else 'filtered' end from github_issues "
                                                "order by (skip_reason!=''),updated limit 80")]
                prs = []
                for key, value in db.execute("select k,v from kv order by k"):
                    for pr in json.loads(value)["prs"]:
                        prs.append({"repo": key.removeprefix("steward:"), "num": pr.pop("number"), **pr})
                states = {key: sum(pr["state"] == key for pr in prs) for key in expected["states"]}
                payload = {"issue_summary": summary, "issue_backlog": issues,
                           "pr_steward": {
                               "total": len(prs), "blocked": len(prs), "states": states,
                               "prs": sorted(prs, key=lambda pr: pr["priority"])[:40],
                               "repos": [{"repo": repo, "total": len(entries),
                                          "blocked": len(entries)}
                                         for repo, entries in groups.items()],
                           }}
                semantic_dashboard(payload, expected)
                for key in ("issue_summary", "issue_backlog"):
                    bad = copy.deepcopy(payload)
                    bad[key].pop()
                    with self.assertRaises(ValueError):
                        semantic_dashboard(bad, expected)
                for key in ("total", "blocked", "prs", "states"):
                    bad = copy.deepcopy(payload)
                    bad["pr_steward"][key] = None
                    with self.assertRaises(ValueError):
                        semantic_dashboard(bad, expected)
                before = dashboard_ledger(db)
                db.execute("update github_issues set title='changed' where num=1")
                self.assertNotEqual(dashboard_ledger(db), before)

        self.assertEqual(dashboard_fixture(0, 1, 1000 * DAY), {})
        with self.assertRaisesRegex(ValueError, "outside bounds"):
            benchmark(None, dashboard_rows=10001)

    def test_seed_fingerprint_matches_across_schema_extensions(self):
        with closing(sqlite3.connect(":memory:")) as db:
            db.executescript(
                "create table jobs(id integer primary key,repo,num,kind,st,title,d,t0,t1);"
                "create table cost(id integer primary key,day,repo,w,md,sub,usd,state,usage_complete);"
                "insert into jobs values(1,'o/r',1,'fix','ready','fixture','{}',1,1);"
                "insert into cost values(1,'2026-12-15','o/r','fixer','fixture',0,0.01,'settled',1);"
            )
            seed_hash = ledger_fingerprint(db, seeded_fields_only=True)
            full_hash = ledger_fingerprint(db)
            db.execute("alter table jobs add column extra text default 'new'")
            self.assertEqual(ledger_fingerprint(db, seeded_fields_only=True), seed_hash)
            self.assertNotEqual(ledger_fingerprint(db), full_hash)
            db.execute("update cost set usd=0.02")
            self.assertNotEqual(ledger_fingerprint(db, seeded_fields_only=True), seed_hash)


if __name__ == "__main__":
    unittest.main()
