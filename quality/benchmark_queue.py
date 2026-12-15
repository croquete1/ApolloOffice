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
import time

from operational_deadline import request_deadline
from operational_json import loads
from operational_sample import validate_response_framing

PATHS = ("/api/queue", "/api/state")
TOKEN = "fixture-performance-owner"
ROLES = ("scout", "guard", "vet", "watcher", "hunter", "repro",
         "fixer", "ci", "reviewer", "submit")
MAX_BODY = 8 * 1024 * 1024


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def summarize(samples):
    if not samples or any(not math.isfinite(x) or x < 0 for x in samples):
        raise ValueError("invalid measurement")
    ordered = sorted(samples)
    return {"samples": len(samples), "p50": statistics.median(ordered),
            "p95": ordered[math.ceil(0.95 * len(ordered)) - 1]}


def semantic_queue(path, payload, expected):
    if path == "/api/state":
        ops = payload["ops"]
        if ops["waiting"] != expected or ops["paused"] is not False:
            raise ValueError("state did not evaluate the expected queue")
        queue = ops["queue_diagnostics"]
    elif path == "/api/queue":
        queue = payload
        if queue["total"] != expected or len(queue["jobs"]) != min(expected, 50):
            raise ValueError("queue inventory is incomplete")
    else:
        raise ValueError("unsupported endpoint")
    if (queue["unassigned_total"] != expected or queue["eligible_total"] != 0
            or queue["job_age_known"] != expected
            or queue["blocked_counts"].get("repository_disabled") != expected):
        raise ValueError("fixture eligibility or coverage changed")
    result = {key: queue[key] for key in
              ("unassigned_total", "eligible_total", "job_age_known", "blocked_counts")}
    if path == "/api/queue":
        result.update({key: queue[key] for key in
                       ("total", "next", "paused", "draining", "reconciling_hunter_results")})
        result["jobs"] = [{k: v for k, v in job.items() if k != "age_ms"}
                          for job in queue["jobs"]]
    return hashlib.sha256(json.dumps(result, sort_keys=True,
                                     separators=(",", ":")).encode()).hexdigest()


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


def seed(db, jobs, history, cost_rows, repos, day, at):
    db.execute("insert into ses(id,exp) values(?,?)", (TOKEN, at + 3_600_000))
    db.execute("insert into kv(k,v) values('hold',?) on conflict(k) do update set v=excluded.v",
               (json.dumps(dict.fromkeys(ROLES, True)),))
    db.execute("update hs set on_=0")
    names = [f"fixture/r{i:03}" for i in range(repos)]
    db.executemany("insert into rp(full,on_,hunt,iss,auto_merge,ci,maxo,maxd,bud) "
                   "values(?,0,0,0,0,'true',0,0,100000.0)", [(name,) for name in names])
    db.executemany("insert into jobs(id,repo,num,kind,st,title,d,t0,t1) "
                   "values(?,?,?,'fix',?,'Fixture','{}',?,?)",
                   ((i + 1, names[i % repos], i + 1,
                     "ready" if i < jobs else "done", at - 60000, at - 60000)
                    for i in range(jobs + history)))
    db.executemany("insert into cost(day,repo,w,md,sub,usd,state,usage_complete) "
                   "values(?,?,'fixer','fixture',0,0.001,'settled',1)",
                   ((day, names[i % repos]) for i in range(cost_rows)))


def ledger_fingerprint(db, *, seeded_fields_only=False):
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
    for table in ("jobs", "cost"):
        columns = fields[table] if seeded_fields_only else "*"
        cursor = db.execute(f"select {columns} from {table} order by id")
        fingerprint.update(json.dumps([table, [col[0] for col in cursor.description]],
                                      separators=(",", ":")).encode())
        fingerprint.update(b"\n")
        for row in cursor:
            fingerprint.update(json.dumps(row, separators=(",", ":"),
                                          allow_nan=False).encode())
            fingerprint.update(b"\n")
    return fingerprint.hexdigest()


def run_fixture(source, *, jobs, history, cost_rows, repos, samples, day, at):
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
        fake = root / "gh"
        fake.write_text("#!/bin/sh\ncase \"$1 $2\" in\n"
                        " 'api user') echo '{\"login\":\"tester\",\"id\":1}';;\n"
                        " 'api rate_limit') echo 5000;;\n"
                        " *) exit 99;;\nesac\n")
        fake.chmod(0o700)
        env = {"PATH": "/usr/bin:/bin", "HOME": str(root / "home"), "TZ": "UTC",
               "APOLLO_OFFICE_GH": str(fake), "APOLLO_OFFICE_CLAUDE": "/bin/false",
               "APOLLO_OFFICE_CODEX": "/bin/false", "APOLLO_OFFICE_OPENCODE": "/bin/false"}
        subprocess.run([str(binary), "--data", str(root / "data"), "status"],
                       env=env, cwd=root, check=True, capture_output=True, timeout=30)
        with closing(db_connection(root)) as db, db:
            seed(db, jobs, history, cost_rows, repos, day, at)
            before_ledger = ledger_fingerprint(db)
            seed_hash = ledger_fingerprint(db, seeded_fields_only=True)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        observations = {path: {"wall_ms": [], "process_cpu_ms": [], "body_bytes": []}
                        for path in PATHS}
        fingerprints = {}
        with running(binary, root, env, port=port) as process:
            deadline = time.monotonic() + 45
            while True:
                if process.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("benchmark daemon did not start")
                try:
                    request(port, "/api/cfg", timeout=2)
                    break
                except OSError:
                    time.sleep(0.1)
            # Warm both paths before timing, and establish semantic evidence.
            for path in PATHS:
                payload, _, _ = request(port, path)
                fingerprints[path] = semantic_queue(path, payload, jobs)
            for i in range(samples):
                for path in (PATHS if i % 2 == 0 else PATHS[::-1]):
                    cpu = process_cpu_ms(process.pid)
                    payload, elapsed, size = request(port, path)
                    cpu = process_cpu_ms(process.pid) - cpu
                    if semantic_queue(path, payload, jobs) != fingerprints[path]:
                        raise RuntimeError(f"{path}: queue semantics changed during measurement")
                    for key, value in (("wall_ms", elapsed), ("process_cpu_ms", cpu),
                                       ("body_bytes", size)):
                        observations[path][key].append(value)
            memory = memory_kib(process.pid)
        if datetime.now(timezone.utc).date().isoformat() != day:
            raise RuntimeError("benchmark crossed UTC midnight")
        with closing(db_connection(root)) as db:
            counts = dict(db.execute("select st,count(*) from jobs group by st"))
            expected = {"ready": jobs, **({"done": history} if history else {})}
            if counts != expected or db.execute("select count(*) from cost").fetchone() != (cost_rows,):
                raise RuntimeError("fixture jobs or cost ledger changed")
            if ledger_fingerprint(db) != before_ledger:
                raise RuntimeError("fixture job or cost row contents changed")
        return {"sha256": binary_hash, "observations": observations,
                "fingerprints": fingerprints, "memory": memory,
                "seed_sha256": seed_hash, "ledger_sha256": before_ledger}


def compare(runs):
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
        for path in PATHS:
            result["endpoints"][path] = {
                metric: summarize([value for entry in entries
                                   for value in entry["observations"][path][metric]])
                for metric in ("wall_ms", "process_cpu_ms", "body_bytes")}
        results[name] = result
    if "baseline" in results and "candidate" in results:
        for path in PATHS:
            before = results["baseline"]["endpoints"][path]["wall_ms"]["p50"]
            after = results["candidate"]["endpoints"][path]["wall_ms"]["p50"]
            results["candidate"]["endpoints"][path]["p50_speedup"] = before / after if after > 0 else None
    return results


def benchmark(candidate, baseline=None, *, jobs=500, history=10000, cost_rows=20000,
              repos=20, samples=7, rounds=2):
    if not (1 <= repos <= jobs <= 2000 and 0 <= history <= 50000
            and 0 <= cost_rows <= 100000 and 3 <= samples <= 20 and 1 <= rounds <= 5):
        raise ValueError("fixture or sample count outside bounds")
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
                                          day=day, at=at))
    return {"fixture": {"jobs": jobs, "history": history, "cost_rows": cost_rows,
                        "repos": repos, "samples_per_endpoint": samples, "rounds": rounds},
            "measurements": compare(runs),
            "scope": "authenticated loopback HTTP; synthetic queue; process CPU excludes children; "
                     "RSS high-water includes startup; not production or full agent lifecycle"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--baseline", type=Path)
    for key, default in (("jobs", 500), ("history", 10000), ("cost-rows", 20000),
                         ("repos", 20), ("samples", 7), ("rounds", 2)):
        parser.add_argument("--" + key, type=int, default=default)
    args = vars(parser.parse_args())
    args["candidate"] = args["candidate"].resolve(strict=True)
    if args["baseline"] is not None:
        args["baseline"] = args["baseline"].resolve(strict=True)
    print(json.dumps(benchmark(**args), indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
