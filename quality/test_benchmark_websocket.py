import base64
import hashlib
import json
import socket
import struct
import time
import unittest

from benchmark_websocket import GUID, Wire, MAX_HANDSHAKE


def frame(raw):
    if len(raw) < 126:
        return bytes((0x81, len(raw))) + raw
    if len(raw) < 65536:
        return b"\x81\x7e" + struct.pack("!H", len(raw)) + raw
    return b"\x81\x7f" + struct.pack("!Q", len(raw)) + raw


class WebSocketBenchmarkTests(unittest.TestCase):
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
