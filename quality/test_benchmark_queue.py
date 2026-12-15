import http.client
import socketserver
import sqlite3
import threading
import unittest
from contextlib import closing

from benchmark_queue import PATHS, compare, cpu_ticks, ledger_fingerprint, request, semantic_queue, summarize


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
