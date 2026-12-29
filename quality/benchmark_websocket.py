"""Measure real authenticated WebSockets using the existing disposable daemon fixture.

Process CPU excludes clients and children. All timing results are descriptive;
semantic parity, complete delivery and fixture integrity are mandatory.
"""
import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
import time

from benchmark_queue import MAX_BODY, TOKEN, process_cpu_ms, run_fixture, summarize
from operational_json import loads

CLIENT_COUNTS = (1, 10, 20)
TIMEOUT = 30
MAX_HANDSHAKE = 16 * 1024
GUID = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


class Wire:
    def __init__(self, sock):
        self.sock = sock
        self.buffer = bytearray()

    def close(self):
        self.sock.close()

    def receive(self, deadline, limit=65536):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("WebSocket deadline exceeded")
        self.sock.settimeout(remaining)
        chunk = self.sock.recv(limit)
        if not chunk:
            raise ValueError("truncated WebSocket stream")
        self.buffer.extend(chunk)

    def _take(self, count, deadline):
        while len(self.buffer) < count:
            self.receive(deadline, min(65536, count - len(self.buffer)))
        # Hand off a complete buffer instead of copying the frame twice.
        # Keep a separate buffer for the next socket read.
        if len(self.buffer) == count:
            result = self.buffer
            self.buffer = bytearray()
            return result
        result = self.buffer[:count]
        del self.buffer[:count]
        return result

    def exact(self, count, deadline):
        return bytes(self._take(count, deadline))

    def handshake(self, key, deadline):
        delimiter = b"\r\n\r\n"
        while delimiter not in self.buffer:
            if len(self.buffer) >= MAX_HANDSHAKE:
                raise ValueError("oversized upgrade response")
            self.receive(deadline, min(4096, MAX_HANDSHAKE - len(self.buffer)))
        end = self.buffer.index(delimiter)
        if end + len(delimiter) > MAX_HANDSHAKE:
            raise ValueError("oversized upgrade response")
        raw = self.exact(end + len(delimiter), deadline)
        lines = raw[:-4].split(b"\r\n")
        if not lines[0].startswith(b"HTTP/1.1 101 "):
            raise ValueError("WebSocket upgrade rejected")
        headers = {}
        for line in lines[1:]:
            name, sep, value = line.partition(b":")
            name = name.lower()
            if not sep or name in headers:
                raise ValueError("ambiguous upgrade response")
            headers[name] = value.strip()
        expected = base64.b64encode(hashlib.sha1(key + GUID).digest())
        if (headers.get(b"upgrade", b"").lower() != b"websocket"
                or b"upgrade" not in {x.strip().lower() for x in
                                      headers.get(b"connection", b"").split(b",")}
                or headers.get(b"sec-websocket-accept") != expected
                or b"sec-websocket-extensions" in headers):
            raise ValueError("invalid WebSocket upgrade proof")

    def frame(self, deadline):
        first, second = self.exact(2, deadline)
        if first != 0x81 or second & 0x80:
            raise ValueError("expected final unmasked text frame")
        length = second
        if length == 126:
            length = struct.unpack("!H", self.exact(2, deadline))[0]
            if length < 126:
                raise ValueError("noncanonical frame length")
        elif length == 127:
            length = struct.unpack("!Q", self.exact(8, deadline))[0]
            if length < 65536:
                raise ValueError("noncanonical frame length")
        if not 0 < length <= MAX_BODY:
            raise ValueError("invalid WebSocket payload size")
        value = loads(self._take(length, deadline))
        if (not isinstance(value, dict) or type(value.get("t")) is not int
                or value["t"] <= 0):
            raise ValueError("invalid dashboard frame")
        return value, length


def connect(port, deadline):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("WebSocket connection deadline exceeded")
    sock = socket.create_connection(("127.0.0.1", port), timeout=remaining)
    wire = Wire(sock)
    try:
        key = base64.b64encode(os.urandom(16))
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("WebSocket upgrade deadline exceeded")
        sock.settimeout(remaining)
        sock.sendall(
            f"GET /api/ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n"
            f"Origin: http://127.0.0.1:{port}\r\nCookie: ao={TOKEN}\r\n"
            "Connection: Upgrade\r\nUpgrade: websocket\r\n"
            "Sec-WebSocket-Version: 13\r\n".encode()
            + b"Sec-WebSocket-Key: " + key + b"\r\n\r\n"
        )
        wire.handshake(key, deadline)
        return wire
    except BaseException:
        wire.close()
        raise


def matching(wire, name, started, deadline):
    while True:
        value, size = wire.frame(deadline)
        if value.get("me") == name:
            return value, size, (time.monotonic() - started) * 1000


def drain(wire, deadline):
    count = 0
    while time.monotonic() < deadline:
        try:
            wire.frame(deadline)
        except TimeoutError:
            if time.monotonic() < deadline:
                raise
            break
        count += 1
    return count


def set_name(root, name):
    from watcher_process_acceptance import db_connection
    with closing(db_connection(root)) as db, db:
        db.execute("insert into kv(k,v) values('name',?) on conflict(k) do update set v=excluded.v",
                   (json.dumps(name),))


def measure(clients, updates, port, process, root, semantic, expected):
    def validate(results):
        for value, _, _ in results:
            if semantic("/api/state", value) != expected:
                raise ValueError("WebSocket state differs from authenticated HTTP")

    def sample(pool, sockets, name, started, cpu, deadline):
        futures = [pool.submit(matching, wire, name, started, deadline) for wire in sockets]
        results = [future.result() for future in futures]
        measurement = {
            "wall_ms": (time.monotonic() - started) * 1000,
            "process_cpu_ms": process_cpu_ms(process.pid) - cpu,
            "client_ms": [elapsed for _, _, elapsed in results],
            "body_bytes": [size for _, size, _ in results],
        }
        validate(results)
        return measurement

    initial = "websocket-fixture-initial"
    set_name(root, initial)
    with ThreadPoolExecutor(max_workers=clients) as pool, ExitStack() as stack:
        started = time.monotonic()
        cpu = process_cpu_ms(process.pid)
        deadline = started + TIMEOUT
        futures = [pool.submit(connect, port, deadline) for _ in range(clients)]
        sockets = []
        failures = []
        for future in futures:
            try:
                wire = future.result()
                stack.callback(wire.close)
                sockets.append(wire)
            except Exception as error:
                failures.append(error)
        if failures:
            raise failures[0]
        first = sample(pool, sockets, initial, started, cpu, deadline)
        observed = []
        for index in range(updates):
            name = f"websocket-fixture-{index}"
            started = time.monotonic()
            cpu = process_cpu_ms(process.pid)
            set_name(root, name)
            observed.append(sample(pool, sockets, name, started, cpu, started + TIMEOUT))
        # Fixed wall-clock interval, continually drained clients; do not
        # conflate waiting for the next update with a different sample length.
        started = time.monotonic()
        cpu = process_cpu_ms(process.pid)
        deadline = started + 6
        futures = [pool.submit(drain, wire, deadline) for wire in sockets]
        frames = [future.result() for future in futures]
        idle_ms = (time.monotonic() - started) * 1000
        return {"initial": first, "updates": observed,
                "idle_wall_ms": idle_ms,
                "idle_cpu_ms": process_cpu_ms(process.pid) - cpu,
                "idle_frames": frames}


def valid_time(value, *, positive=False):
    return (type(value) in (int, float) and 0 <= value <= 1e15
            and (not positive or value > 0))


def aggregate(entries, clients, updates, *, rounds):
    if len(entries) != rounds or not entries:
        raise ValueError("unbalanced WebSocket rounds")
    first = entries[0]
    for entry in entries:
        if any(entry[key] != first[key] for key in
               ("sha256", "seed_sha256", "ledger_sha256", "fingerprints")):
            raise ValueError("inconsistent binary or fixture evidence")
        obs = entry["websocket"]
        if (len(obs["updates"]) != updates or len(obs["idle_frames"]) != clients
                or any(type(n) is not int or n < 0 for n in obs["idle_frames"])
                or not valid_time(obs["idle_cpu_ms"])
                or not valid_time(obs["idle_wall_ms"], positive=True)
                or obs["idle_wall_ms"] < 6000):
            raise ValueError("incomplete WebSocket samples")
        for sample in [obs["initial"], *obs["updates"]]:
            if (len(sample["client_ms"]) != clients or len(sample["body_bytes"]) != clients
                    or not valid_time(sample["wall_ms"], positive=True)
                    or not valid_time(sample["process_cpu_ms"])
                    or any(not valid_time(ms, positive=True) or ms > sample["wall_ms"]
                           for ms in sample["client_ms"])
                    or any(type(size) is not int or not 0 < size <= MAX_BODY
                           for size in sample["body_bytes"])):
                raise ValueError("incomplete client evidence")
    readings = [entry["websocket"] for entry in entries]
    initial = [row["initial"] for row in readings]
    changed = [sample for row in readings for sample in row["updates"]]

    def metrics(samples):
        return {key: summarize([sample[key] for sample in samples])
                for key in ("wall_ms", "process_cpu_ms")} | {
                    key: summarize([v for sample in samples for v in sample[key]])
                    for key in ("client_ms", "body_bytes")}

    return {"initial": metrics(initial), "updates": metrics(changed),
            "idle_cpu_ms": summarize([row["idle_cpu_ms"] for row in readings]),
            "idle_wall_ms": summarize([row["idle_wall_ms"] for row in readings]),
            "idle_frames": [row["idle_frames"] for row in readings],
            "memory_kib": [entry["memory"] for entry in entries]}


def benchmark(candidate, baseline, rounds, updates):
    if not 2 <= rounds <= 5 or not 2 <= updates <= 10:
        raise ValueError("invalid sample bounds")
    sources = {"baseline": baseline, "candidate": candidate}
    result = {name: {"scenarios": {}} for name in sources}
    day = datetime.now(timezone.utc).date().isoformat()
    at = time.time_ns() // 1_000_000
    reference = None
    for clients in CLIENT_COUNTS:
        runs = {name: [] for name in sources}
        for index in range(rounds):
            names = list(sources)
            for name in (names if index % 2 == 0 else names[::-1]):
                def extra(port, process, root, semantic, expected):
                    return measure(clients, updates, port, process, root, semantic, expected)
                runs[name].append(run_fixture(
                    sources[name], jobs=500, history=10000, cost_rows=20000,
                    repos=20, samples=3, day=day, at=at, dashboard_rows=10000,
                    websocket_measure=extra))
        # All client counts must use the same seeded workload and HTTP
        # semantics, not merely agree with their own local A/B counterpart.
        if reference is None:
            reference = runs["baseline"][0]
        for name, entries in runs.items():
            if any(entry["seed_sha256"] != reference["seed_sha256"]
                   or entry["fingerprints"] != reference["fingerprints"]
                   for entry in entries):
                raise ValueError("A/B WebSocket semantic or seed mismatch")
            digest = entries[0]["sha256"]
            if result[name].setdefault("sha256", digest) != digest:
                raise ValueError("binary changed between scenarios")
            result[name]["scenarios"][str(clients)] = aggregate(entries, clients, updates, rounds=rounds)
    return {"scope": "authenticated loopback WebSocket; held workers and synthetic data; "
                     "CPU excludes clients and children; no production or throughput claim",
            "fixture": {"jobs": 500, "history": 10000, "cost_rows": 20000, "repos": 20,
                        "dashboard_rows_per_inventory": 10000, "clients": list(CLIENT_COUNTS),
                        "rounds": rounds, "updates_per_run": updates, "idle_seconds": 6},
            "measurements": result}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=2)
    parser.add_argument("--updates", type=int, default=3)
    args = parser.parse_args()
    print(json.dumps(benchmark(args.candidate.resolve(strict=True),
                               args.baseline.resolve(strict=True), args.rounds, args.updates),
                     indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
