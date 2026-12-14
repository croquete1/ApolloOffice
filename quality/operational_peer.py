"""Observe an accepted IPv4 loopback connection before sending credentials.

This is point-in-time Linux evidence, not exclusive ownership or proof of
which process ultimately writes the HTTP response. No network data is sent.
"""
import math
import os
import re
import socket
import struct
import sys
import time

from operational_identity import file_identity, fingerprint, start_ticks

MAX_TCP_BYTES = 8 * 1024 * 1024
MAX_FDS = 65536


class PeerPending(ValueError):
    """TCP is established but the server has not obtained a descriptor."""


def endpoint(address):
    host, port = address
    if host != "127.0.0.1" or not 1 <= port <= 65535:
        raise ValueError("connection is not IPv4 loopback")
    return f"{struct.unpack('=I', socket.inet_aton(host))[0]:08X}:{port:04X}".encode()


def connected_inode(proc_fd, client):
    if client.family != socket.AF_INET or client.type != socket.SOCK_STREAM:
        raise ValueError("expected an IPv4 TCP socket")
    # The server's local/remote tuple is the reverse of the client's tuple.
    local, remote = endpoint(client.getpeername()), endpoint(client.getsockname())
    target_ns = os.stat("ns/net", dir_fd=proc_fd)
    local_ns = os.stat("/proc/self/ns/net")
    if (target_ns.st_dev, target_ns.st_ino) != (local_ns.st_dev, local_ns.st_ino):
        raise ValueError("different network namespace")
    with os.fdopen(os.open("net/tcp", os.O_RDONLY, dir_fd=proc_fd), "rb") as stream:
        raw = stream.read(MAX_TCP_BYTES + 1)
    if len(raw) > MAX_TCP_BYTES:
        raise ValueError("connection table too large")
    rows = (line.split() for line in raw.splitlines()[1:])
    inodes = [row[9] for row in rows if len(row) >= 10 and row[1] == local
              and row[2] == remote and row[3] == b"01"]
    if len(inodes) != 1 or not inodes[0].isdigit():
        raise ValueError("accepted connection absent or ambiguous")
    if int(inodes[0]) == 0:
        raise PeerPending("connection not yet accepted")
    target = b"socket:[" + inodes[0] + b"]"
    fd_dir = os.open("fd", os.O_RDONLY | os.O_DIRECTORY, dir_fd=proc_fd)
    try:
        entries = os.listdir(fd_dir)
        if len(entries) > MAX_FDS:
            raise ValueError("too many process descriptors")
        for entry in entries:
            try:
                if os.readlink(os.fsencode(entry), dir_fd=fd_dir) == target:
                    return int(inodes[0])
            except FileNotFoundError:
                continue
    finally:
        os.close(fd_dir)
    raise ValueError("accepted connection not held by selected process")


def process_instance(proc_fd):
    info = os.fstat(proc_fd)
    return (start_ticks(proc_fd), info.st_dev, info.st_ino)


def selected_instance(pid):
    proc_fd = os.open(f"/proc/{pid}", os.O_RDONLY | os.O_DIRECTORY)
    try:
        return process_instance(proc_fd)
    finally:
        os.close(proc_fd)


def require_instance(proc_fd, expected):
    if expected is not None and process_instance(proc_fd) != expected:
        raise ValueError("selected process instance changed")


def observation(proc_fd, client):
    return (process_instance(proc_fd), file_identity(os.stat("exe", dir_fd=proc_fd)),
            os.fstat(client.fileno()).st_ino, connected_inode(proc_fd, client))


def fingerprint_peer(pid, client, expected, instance=None):
    """Require matching executable and accepted connection at two observations."""
    if sys.platform != "linux" or type(pid) is not int or not 1 <= pid <= 2**31 - 1:
        raise ValueError("invalid Linux process ID")
    if not isinstance(expected, str) or not re.fullmatch(r"[0-9a-f]{64}", expected):
        raise ValueError("expected trusted executable digest required")
    proc_fd = os.open(f"/proc/{pid}", os.O_RDONLY | os.O_DIRECTORY)
    try:
        require_instance(proc_fd, instance)
        before = observation(proc_fd, client)
        if instance is not None and before[0] != instance:
            raise ValueError("selected process instance changed")
        result = fingerprint(pid, expected)
        try:
            after = observation(proc_fd, client)
        except PeerPending as exc:
            raise ValueError("connection changed during fingerprint") from exc
        if before != after:
            raise ValueError("process or connection changed during fingerprint")
        if result["status"] != "match":
            raise ValueError("connected process executable mismatch")
        return {**result, "accepted_peer_observed": True}
    finally:
        os.close(proc_fd)


def await_fingerprint_peer(pid, client, expected, deadline, instance=None):
    """Retry only an unaccepted tuple, never a mismatch or ownership failure.

    The caller supplies its absolute monotonic request deadline. Hashing and
    procfs reads cannot be preempted here; late evidence is rejected.
    """
    if type(deadline) not in (int, float) or not math.isfinite(deadline):
        raise ValueError("invalid request deadline")
    while True:
        if time.monotonic() >= deadline:
            raise TimeoutError("peer verification deadline exceeded")
        try:
            result = fingerprint_peer(pid, client, expected, instance)
        except PeerPending:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("peer verification deadline exceeded") from None
            time.sleep(min(0.02, remaining))
            continue
        if time.monotonic() >= deadline:
            raise TimeoutError("peer verification deadline exceeded")
        return result
