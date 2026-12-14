"""Observe a Linux process holding the selected IPv4 loopback listener."""
import os
import socket
import struct
import sys

from operational_identity import file_identity, fingerprint, start_ticks

MAX_TCP_BYTES = 8 * 1024 * 1024
MAX_FDS = 65536


def listener_inode(proc_fd, port):
    # /proc/PID/net/tcp describes a namespace, not the process's own sockets.
    target_ns = os.stat("ns/net", dir_fd=proc_fd)
    local_ns = os.stat("/proc/self/ns/net")
    if (target_ns.st_dev, target_ns.st_ino) != (local_ns.st_dev, local_ns.st_ino):
        raise ValueError("different network namespace")
    address = struct.unpack("=I", socket.inet_aton("127.0.0.1"))[0]
    local = f"{address:08X}:{port:04X}"
    with os.fdopen(os.open("net/tcp", os.O_RDONLY, dir_fd=proc_fd), "rb") as stream:
        raw = stream.read(MAX_TCP_BYTES + 1)
    if len(raw) > MAX_TCP_BYTES:
        raise ValueError("listener table too large")
    rows = [line.split() for line in raw.splitlines()[1:]]
    inodes = [row[9] for row in rows if len(row) >= 10 and row[1] == local.encode()
              and row[3] == b"0A"]
    if len(inodes) != 1 or not inodes[0].isdigit() or int(inodes[0]) == 0:
        raise ValueError("listener absent or ambiguous")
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
                continue  # Unrelated descriptors may close concurrently.
    finally:
        os.close(fd_dir)
    raise ValueError("listener not held by selected process")


def observation(proc_fd, port):
    return (start_ticks(proc_fd), file_identity(os.stat("exe", dir_fd=proc_fd)),
            listener_inode(proc_fd, port))


def fingerprint_listener(pid, port, expected):
    if sys.platform != "linux" or type(pid) is not int or not 1 <= pid <= 2**31 - 1:
        raise ValueError("invalid Linux process ID")
    if type(port) is not int or not 1 <= port <= 65535:
        raise ValueError("invalid loopback port")
    proc_fd = os.open(f"/proc/{pid}", os.O_RDONLY | os.O_DIRECTORY)
    try:
        before = observation(proc_fd, port)
        result = fingerprint(pid, expected)
        if before != observation(proc_fd, port):
            raise ValueError("process or listener changed during fingerprint")
        # Evidence at two observations, not proof of exclusive ownership,
        # a particular HTTP response, or uninterrupted service.
        return {**result, "listener_observed": True, "loopback_port": port}
    finally:
        os.close(proc_fd)
