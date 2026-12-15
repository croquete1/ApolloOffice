import copy
import http.client
import socketserver
import sqlite3
import threading
import unittest
from contextlib import closing

from benchmark_queue import (
    DAY, PATHS, benchmark, compare, cpu_ticks, expected_cost_history,
    ledger_fingerprint, request, seed_cost_history, semantic_cost, semantic_queue, summarize,
)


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
        queue = {"total": 1, "unassigned_total": 1, "eligible_total": 0,
                 "job_age_known": 1, "blocked_counts": {"repository_disabled": 1},
                 "next": None, "paused": [], "draining": False,
                 "reconciling_hunter_results": 0, "jobs": [{"id": 1, "age_ms": 8}]}
        first = semantic_queue("/api/queue", queue, 1)
        queue["jobs"][0]["age_ms"] = 20
        self.assertEqual(semantic_queue("/api/queue", queue, 1), first)
        queue["jobs"][0]["id"] = 2
        self.assertNotEqual(semantic_queue("/api/queue", queue, 1), first)
        state = {"ops": {"waiting": 1, "paused": False, "queue_diagnostics": queue}}
        semantic_queue("/api/state", state, 1)
        state["ops"]["paused"] = True
        with self.assertRaises(ValueError):
            semantic_queue("/api/state", state, 1)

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
        before = semantic_cost(payload, 2, expected)
        shifted = copy.deepcopy(payload)
        shifted["ops_metrics"]["generated_at"] += 17
        for name in ("current", "baseline"):
            shifted["ops_metrics"][name]["from"] += 17
            shifted["ops_metrics"][name]["to"] += 17
        self.assertEqual(semantic_cost(shifted, 2, expected), before)
        shifted["ops_metrics"]["current"]["total"]["cost"]["validated_with_unknown_cost"] = 1
        with self.assertRaises(ValueError):
            semantic_cost(shifted, 2, expected)
        shifted = copy.deepcopy(payload)
        shifted["ops_metrics"]["baseline"]["from"] += 1
        with self.assertRaises(ValueError):
            semantic_cost(shifted, 2, expected)
        shifted = copy.deepcopy(payload)
        shifted["ops_metrics"]["current"]["total"]["extra_metric"] = 1
        self.assertNotEqual(semantic_cost(shifted, 2, expected), before)
        for name in ("current", "baseline"):
            for field in ("paid_usd_per_validated_fix", "subscription_value_usd_per_validated_fix"):
                shifted = copy.deepcopy(payload)
                shifted["ops_metrics"][name]["total"]["cost"][field] = 0
                with self.subTest(window=name, field=field), self.assertRaisesRegex(ValueError, "amount"):
                    semantic_cost(shifted, 2, expected)
            for field, value in (("receipts", 0), ("unknown_receipts", 1),
                                 ("known_paid_usd", 0), ("known_subscription_value_usd", 0)):
                shifted = copy.deepcopy(payload)
                shifted["ops_metrics"][name]["consumption_by_repo_model"][0][field] = value
                with self.subTest(window=name, field=field), self.assertRaises(ValueError):
                    semantic_cost(shifted, 2, expected)
            shifted = copy.deepcopy(payload)
            shifted["ops_metrics"][name]["total"]["first_pass"]["accepted"] = 0
            with self.assertRaises(ValueError):
                semantic_cost(shifted, 2, expected)
        with self.assertRaisesRegex(ValueError, "cost history requires"):
            benchmark(None, history=5, include_cost=True)
        with self.assertRaisesRegex(ValueError, "cost history requires"):
            benchmark(None, history=10, cost_rows=9, include_cost=True)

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
