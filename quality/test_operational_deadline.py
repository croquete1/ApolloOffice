import http.client
import socketserver
import threading
import time
import unittest

from operational_deadline import request_deadline


class DeadlineTests(unittest.TestCase):
    def serve(self, head, body, drip=False):
        sent = threading.Event()
        stop = threading.Event()

        class Handler(socketserver.BaseRequestHandler):
            def handle(self):
                try:
                    self.request.recv(4096)
                    for part in (head, body):
                        if not drip:
                            self.request.sendall(part)
                        else:
                            for byte in part:
                                if stop.wait(0.03):
                                    return
                                self.request.sendall(bytes([byte]))
                    sent.set()
                except OSError:
                    pass

        server = socketserver.TCPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.handle_request, daemon=True)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(thread.join, 5)
        self.addCleanup(stop.set)
        return server.server_address[1], sent

    def read(self, port, timeout):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
        try:
            with request_deadline(conn, timeout):
                conn.request("GET", "/api/state")
                with conn.getresponse() as response:
                    return response.read(1024)
        finally:
            conn.close()

    def test_completed_response_and_cancelled_watchdog(self):
        payload = b'{"t":1,"ops":{}}'
        head = b"HTTP/1.0 200 OK\r\nContent-Length: " + str(len(payload)).encode() + b"\r\n\r\n"
        port, sent = self.serve(head, payload)
        self.assertEqual(self.read(port, 2), payload)
        self.assertTrue(sent.wait(1))

    def test_slow_headers_cannot_extend_total_deadline(self):
        port, sent = self.serve(b"HTTP/1.0 200 OK\r\n\r\n", b"x", drip=True)
        with self.assertRaises((OSError, http.client.HTTPException)):
            self.read(port, 0.3)
        self.assertFalse(sent.is_set())

    def test_connection_close_body_cannot_extend_total_deadline(self):
        # Send headers immediately but drip the body, even if the response
        # detached the socket from HTTPConnection.
        sent = threading.Event()
        stop = threading.Event()

        class Handler(socketserver.BaseRequestHandler):
            def handle(self):
                try:
                    self.request.recv(4096)
                    self.request.sendall(b"HTTP/1.0 200 OK\r\n\r\n")
                    for _ in range(100):
                        if stop.wait(0.03):
                            return
                        self.request.sendall(b"x")
                    sent.set()
                except OSError:
                    pass

        server = socketserver.TCPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.handle_request, daemon=True)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(thread.join, 5)
        self.addCleanup(stop.set)
        started = time.monotonic()
        with self.assertRaises((OSError, http.client.HTTPException)):
            self.read(server.server_address[1], 0.3)
        self.assertFalse(sent.is_set())
        self.assertLess(time.monotonic() - started, 2.5)


if __name__ == "__main__":
    unittest.main()
