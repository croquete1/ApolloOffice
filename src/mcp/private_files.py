"""File tools for the network-isolated Linux worker. Loaded with python3 -I -S."""
import base64
import json
import os
import secrets
import stat

MAX_FILE = 16 * 1024 * 1024
MAX_REPLY = 96 * 1024
DIR = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY


def require(condition):
    if not condition:
        raise ValueError("unsafe file operation")


def component(name):
    require(name not in ("", ".", "..") and name.lower() != ".git" and "/" not in name)
    return name


def parent(checkout, path, create):
    # The protected mount starts at /home/nonroot. Never follow a project
    # symlink or reopen a validated ancestor through its name.
    fd = os.open("/home/nonroot/work", DIR)
    parts = path.split("/")
    for index, name in enumerate([checkout, *parts[:-1]]):
        component(name)
        try:
            child = os.open(name, DIR, dir_fd=fd)
        except FileNotFoundError:
            require(create and index > 0)
            os.mkdir(name, 0o700, dir_fd=fd)
            child = os.open(name, DIR, dir_fd=fd)
        os.close(fd)
        fd = child
    return fd, component(parts[-1])


def identity(info):
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1)
    require(info.st_uid == os.geteuid() and not info.st_mode & 0o7000)
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns, info.st_mode


def read(fd, name, overwrite):
    try:
        source = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
    except FileNotFoundError:
        require(overwrite)
        return None, None
    with os.fdopen(source, "rb") as stream:
        old = identity(os.fstat(source))
        if overwrite:
            return old, None
        require(old[2] <= MAX_FILE)
        data = stream.read(MAX_FILE + 1)
        require(len(data) == old[2] and identity(os.fstat(source)) == old)
        data.decode("utf-8")
        return old, data


def write(fd, name, data, old):
    require(len(data) <= MAX_FILE)
    tmp = ".apollo-" + secrets.token_hex(16)
    dst = os.open(tmp, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW, 0o600, dir_fd=fd)
    published = False
    try:
        with os.fdopen(dst, "wb") as stream:
            require(stream.write(data) == len(data))
            stream.flush()
            if old:
                os.fchmod(dst, old[-1] & 0o777)
            os.fsync(dst)
            ready = identity(os.fstat(dst))
            require(ready[2] == len(data))
            require(ready == identity(os.stat(tmp, dir_fd=fd, follow_symlinks=False)))
            if old:
                require(old == identity(os.stat(name, dir_fd=fd, follow_symlinks=False)))
                os.replace(tmp, name, src_dir_fd=fd, dst_dir_fd=fd)
            else:
                os.link(tmp, name, src_dir_fd=fd, dst_dir_fd=fd, follow_symlinks=False)
                os.unlink(tmp, dir_fd=fd)
            published = True
            os.fsync(fd)
            require(identity(os.fstat(dst)) == identity(os.stat(name, dir_fd=fd, follow_symlinks=False)))
        _, saved = read(fd, name, False)
        require(saved == data)
    finally:
        if not published:
            os.unlink(tmp, dir_fd=fd)


def lines(data, args):
    start = args.get("from", 1)
    end = start + args.get("n", 400)
    result = bytearray()
    position = 0
    number = 1
    while position < len(data) and number < end:
        newline = data.find(b"\n", position)
        stop = newline if newline >= 0 else len(data)
        if number >= start:
            row = f"{number:6d}\t".encode() + data[position:stop] + b"\n"
            if len(result) + len(row) > MAX_REPLY:
                result.extend(b"[output truncated]\n")
                break
            result.extend(row)
        position = stop + 1
        number += 1
    return result.decode("utf-8") or "(empty or past end)"


def run(payload):
    request = json.loads(base64.b64decode(payload, validate=True))
    args, tool = request["args"], request["tool"]
    fd, name = parent(request["checkout"], request["path"], tool == "write")
    try:
        old, data = read(fd, name, tool == "write")
        if tool == "read":
            return lines(data, args)
        if tool == "write":
            write(fd, name, args["text"].encode(), old)
            return "ok"
        require(tool == "edit")
        pattern, replacement = args["old"].encode(), args["new"].encode()
        require(pattern)
        count = data.count(pattern)
        require(count == 1 or (count > 1 and args.get("all") is True))
        require(len(data) + count * (len(replacement) - len(pattern)) <= MAX_FILE)
        write(fd, name, data.replace(pattern, replacement), old)
        return f"replaced {count}"
    finally:
        os.close(fd)


def main(payload):
    try:
        print(run(payload), end="", flush=True)
    except (OSError, ValueError, KeyError, TypeError):
        raise SystemExit(1) from None
