import base64
import hashlib
import json
import socket
import struct
import time
import unittest
from unittest.mock import patch

from benchmark_websocket import GUID, Wire, MAX_HANDSHAKE, aggregate, benchmark
from operational_json import loads


def frame(raw):
    if len(raw) < 126:
        return bytes((0x81, len(raw))) + raw
    if len(raw) < 65536:
        return b"\x81\x7e" + struct.pack("!H", len(raw)) + raw
    return b"\x81\x7f" + struct.pack("!Q", len(raw)) + raw


def observation(clients=1, updates=2):
    def sample():
        return {"wall_ms": 10, "process_cpu_ms": 0,
                "client_ms": [9] * clients, "body_bytes": [100] * clients}
    return {"sha256": "a" * 64, "seed_sha256": "b" * 64,
            "ledger_sha256": "c" * 64, "fingerprints": {"/api/state": "state"},
            "memory": {"rss_kib": 1, "peak_rss_kib": 2},
            "websocket": {"initial": sample(), "updates": [sample() for _ in range(updates)],
                          "idle_wall_ms": 6000, "idle_cpu_ms": 0,
                          "idle_frames": [0] * clients}}


class WebSocketBenchmarkTests(unittest.TestCase):
    def test_raw_samples_are_validated_before_aggregation(self):
        for kind in ("rounds", "wall_zero", "cpu_bool", "client_zero",
                     "client_after_wall", "client_nan", "idle_short",
                     "idle_cpu_bool", "frame_bool", "frame_negative"):
            with self.subTest(kind=kind):
                entries = [observation(), observation()]
                obs = entries[0]["websocket"]
                sample = obs["initial"]
                if kind == "rounds":
                    entries.pop()
                elif kind == "wall_zero":
                    sample["wall_ms"] = 0
                elif kind == "cpu_bool":
                    sample["process_cpu_ms"] = False
                elif kind == "client_zero":
                    sample["client_ms"][0] = 0
                elif kind == "client_after_wall":
                    sample["client_ms"][0] = 11
                elif kind == "client_nan":
                    sample["client_ms"][0] = float("nan")
                elif kind == "idle_short":
                    obs["idle_wall_ms"] = 5999
                elif kind == "idle_cpu_bool":
                    obs["idle_cpu_ms"] = False
                elif kind == "frame_bool":
                    obs["idle_frames"][0] = False
                else:
                    obs["idle_frames"][0] = -1
                with self.assertRaises(ValueError):
                    aggregate(entries, 1, 2, rounds=2)
        result = aggregate([observation(), observation()], 1, 2, rounds=2)
        self.assertEqual(result["updates"]["client_ms"]["samples"], 4)
        self.assertEqual(result["idle_wall_ms"]["p50"], 6000)

    def test_client_counts_share_seed_and_semantic_reference(self):
        for change in (None, "seed_sha256", "fingerprints"):
            with self.subTest(change=change):
                # Alternating A/B order within each count; both variants
                # agree locally even when the second count is corrupted.
                entries = []
                for clients in (1, 10, 20):
                    for name in ("baseline", "candidate", "candidate", "baseline"):
                        entry = observation(clients)
                        entry["sha256"] = ("a" if name == "baseline" else "d") * 64
                        if clients == 10 and change is not None:
                            entry[change] = ("e" * 64 if change == "seed_sha256"
                                             else {"/api/state": "other"})
                        entries.append(entry)
                with patch("benchmark_websocket.run_fixture", side_effect=entries) as run:
                    if change is None:
                        report = benchmark("candidate", "baseline", 2, 2)
                        self.assertEqual(set(report["measurements"]["candidate"]["scenarios"]),
                                         {"1", "10", "20"})
                        self.assertEqual(run.call_count, 12)
                    else:
                        with self.assertRaisesRegex(ValueError, "semantic or seed mismatch"):
                            benchmark("candidate", "baseline", 2, 2)
                        self.assertEqual(run.call_count, 8)

    def test_upgrade_preserves_pipelined_frame_and_checks_challenge(self):
        key = b"dGhlIHNhbXBsZSBub25jZQ=="
        accept = base64.b64encode(hashlib.sha1(key + GUID).digest())
        response = (b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n"
                    b"Connection: Upgrade\r\nSec-WebSocket-Accept: " + accept + b"\r\n\r\n")
        for valid in (True, False):
            left, right = socket.socketpair()
            with left, right:
                raw = b'{"t":1,"me":"fixture"}'
                right.sendall((response if valid else response.replace(accept, b"wrong"))
                              + frame(raw))
                wire = Wire(left)
                deadline = time.monotonic() + 2
                if valid:
                    wire.handshake(key, deadline)
                    self.assertEqual(wire.frame(deadline), (json.loads(raw), len(raw)))
                else:
                    with self.assertRaises(ValueError):
                        wire.handshake(key, deadline)

    def test_lengths_and_invalid_frames(self):
        for raw in (b'{"t":1}', b'{"t":1,"text":"' + b"x" * 150 + b'"}'):
            left, right = socket.socketpair()
            with left, right:
                right.sendall(frame(raw))
                self.assertEqual(Wire(left).frame(time.monotonic() + 2),
                                 (json.loads(raw), len(raw)))
        for raw in (b"\x81\x80", b"\x01\x00", b"\x81\x7e\x00\x01",
                    b"\x81\x7f" + struct.pack("!Q", 2**40),
                    b"\x81\x10short", frame(b'{"t":true}'), frame(b'{"t":1,"t":2}')):
            left, right = socket.socketpair()
            with left, right:
                right.sendall(raw)
                right.shutdown(socket.SHUT_WR)
                with self.assertRaises((ValueError, OSError)):
                    Wire(left).frame(time.monotonic() + 2)

    def test_payload_transfers_complete_buffer_without_mutating_other_frames(self):
        left, right = socket.socketpair()
        with left, right:
            wire = Wire(left)
            first = b'{"t":1,"text":"fixture"}'
            second = b'{"t":2}'
            # An upgrade may already have read several pipelined frames.
            wire.buffer.extend(frame(first) + frame(second))
            buffered = wire.buffer
            with patch("benchmark_websocket.loads", wraps=loads) as parse:
                self.assertEqual(wire.frame(time.monotonic() + 2), (json.loads(first), len(first)))
                first_payload = parse.call_args.args[0]
                self.assertEqual(first_payload, first)
                self.assertIsNot(first_payload, buffered)
                self.assertEqual(wire.buffer, frame(second))
                self.assertEqual(wire.frame(time.monotonic() + 2), (json.loads(second), len(second)))
                self.assertIs(parse.call_args.args[0], buffered)
                self.assertEqual(buffered, second)
                self.assertIsNot(wire.buffer, buffered)
                self.assertEqual(wire.buffer, bytearray())
                # A subsequent real socket read cannot overwrite either result.
                right.sendall(frame(first))
                self.assertEqual(wire.frame(time.monotonic() + 2), (json.loads(first), len(first)))
                self.assertEqual(first_payload, first)
                self.assertEqual(buffered, second)
                right.sendall(b"ok")
                self.assertIs(type(wire.exact(2, time.monotonic() + 2)), bytes)

    def test_deadline_and_bounded_handshake(self):
        left, right = socket.socketpair()
        with left, right:
            wire = Wire(left)
            with self.assertRaises(TimeoutError):
                wire.frame(time.monotonic())
            right.sendall(b"x" * MAX_HANDSHAKE)
            with self.assertRaises(ValueError):
                wire.handshake(b"fixture", time.monotonic() + 2)


if __name__ == "__main__":
    unittest.main()
