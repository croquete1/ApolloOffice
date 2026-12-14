"""Bound a loopback HTTP request beyond the socket's idle timeout."""
from contextlib import contextmanager
import socket
import threading
import time


@contextmanager
def request_deadline(connection, timeout):
    deadline = time.monotonic() + timeout
    # Explicit connection gives the watchdog the same socket, including when
    # HTTPConnection detaches it for a connection-close response.
    connection.connect()
    sock = connection.sock
    if sock is None:
        raise OSError("connection unavailable")
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("request deadline exceeded")
    interrupted = threading.Event()

    def interrupt():
        interrupted.set()
        try:
            sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass

    def check():
        if interrupted.is_set() or time.monotonic() >= deadline:
            raise TimeoutError("request deadline exceeded")

    timer = threading.Timer(remaining, interrupt)
    timer.daemon = True
    timer.start()
    try:
        yield check
        check()
    finally:
        timer.cancel()
        timer.join()
