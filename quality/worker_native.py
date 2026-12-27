"""Observe native binaries in the same byte stream that supplies the layer digest.

These markers catch extra copies of the backported code, including SQLite
embedded in the distribution Cargo. They complement the package, ELF and
behaviour checks. Absence of a string is not a general vulnerability verdict.
"""
import hashlib
import re
import tarfile

from worker_evidence import read_evidence, require
from worker_rust_binaries import RUST_ARCHES, installed_paths


CHUNK = 128 * 1024
MAX_BINARY = 384 * 1024**2
MAX_ENTRIES = 200_000
SDK_ROOTS = ("usr/local/cargo", "usr/local/rustup")
SDK_PREFIXES = tuple(root + "/" for root in SDK_ROOTS)
HEAP_SUFFIX = "/ext/pb_ds/detail/binary_heap_/erase_fn_imps.hpp"
HEAP_HEADER = "usr/include/c++/16" + HEAP_SUFFIX
HEAP_SHA256 = "52a802ad368e284630bd7612898e9750862fcc2f4ee0e042657820f8b1826e50"
# glibc keeps empty compatibility archives for libraries merged into libc.
EMPTY_ARCHIVES = {f"usr/lib/lib{name}.a" for name in ("anl", "dl", "pthread", "rt", "util")}
SIGNATURES = {
    "SQLite header": b"SQLite format 3\0",
    "SQLite index": b"sqlite_autoindex_",
    "ICU clone": b"ucnv_safeClone",
    "Expat parser": b"asynchronous entity",
    "Xvfb backport": b"Apollo Xvfb",
    "SQLite ABI": b"libsqlite3.so.0\0",
    "curl ABI": b"libcurl.so.4\0",
    "Expat ABI": b"libexpat.so.1\0",
}
OVERLAP = max(map(len, SIGNATURES.values())) - 1
SQLITE = {"SQLite header", "SQLite index"}
CONTENT = SQLITE | {"ICU clone", "Expat parser", "Xvfb backport"}
DIGEST = re.compile(r"[a-f0-9]{64}")
# BuildKit can emit the two end-of-tar blocks for an existing WORKDIR.
EMPTY_TAR = bytes(1024)
EMPTY_DIFF_ID = "sha256:" + hashlib.sha256(EMPTY_TAR).hexdigest()


def verify_layout(layers):
    require(isinstance(layers, list) and (len(layers) == 1
            or (len(layers) == 2 and layers[1] == EMPTY_DIFF_ID))
            and layers[0] != EMPTY_DIFF_ID, "worker requires one verified layer with files")


def required_files(architecture):
    python = f"pyexpat.cpython-313-{RUST_ARCHES[architecture]}-linux-gnu.so"
    paths = installed_paths(architecture)
    return {
        HEAP_HEADER: set(),
        "usr/bin/Xvfb": {"Xvfb backport"},
        "usr/bin/sqlite3": SQLITE,
        "usr/lib/libsqlite3.a": SQLITE,
        "usr/lib/libsqlite3.so.3.55.0": SQLITE,
        "usr/library/sqlite3.55.0/libtcl9sqlite3.55.0.so": SQLITE,
        "usr/local/bin/node": SQLITE | {"ICU clone"},
        "usr/lib/libicuuc.a": {"ICU clone"},
        "usr/lib/libicuuc.so.79.1": {"ICU clone"},
        "usr/lib/libexpat.so.1.14.0": {"Expat parser"},
        "usr/lib/libexpatw.so.1.14.0": {"Expat parser"},
        "usr/lib/python3.13/lib-dynload/" + python: {"Expat parser", "Expat ABI"},
        paths["fnm"][1:]: set(),
        paths["pnpm"][1:]: {"SQLite ABI"},
        paths["cargo"][1:]: {"SQLite ABI", "curl ABI"},
    }


def safe_path(name):
    require(isinstance(name, str) and 0 < len(name) <= 4096
            and all(part not in ("", ".", "..") and not part.startswith(".wh.")
                    for part in name.split("/")), "ambiguous worker path")


def observe_binary(stream, size):
    prefix = stream.read(min(size, 8))
    if prefix.startswith(b"\x7fELF"):
        kind = "elf"
    elif prefix in (b"!<arch>\n", b"!<thin>\n"):
        require(prefix == b"!<arch>\n", "unresolved thin archive")
        kind = "ar"
    else:
        return None
    require(len(prefix) == 8 and 8 <= size <= MAX_BINARY, "bad native binary size")
    digest = hashlib.sha256(prefix)
    remaining = size - len(prefix)
    tail = prefix
    markers = set()
    while remaining:
        block = stream.read(min(CHUNK, remaining))
        require(block and len(block) <= remaining, "truncated native binary")
        digest.update(block)
        remaining -= len(block)
        window = tail + block
        markers.update(key for key, signature in SIGNATURES.items() if signature in window)
        tail = window[-OVERLAP:]
    return {"size": size, "kind": kind, "sha256": digest.hexdigest(), "markers": sorted(markers)}


def observe_layer(data):
    files = {}
    seen = set()
    sdk = set()
    with tarfile.open(fileobj=data, mode="r|", bufsize=65536) as layer:
        for member in layer:
            name = member.name
            safe_path(name)
            require(name not in seen and len(seen) < MAX_ENTRIES,
                    "duplicate or excessive worker entries")
            require(member.sparse is None and (member.isreg() or member.isdir()
                    or member.issym() or member.islnk()), "unexpected worker file type")
            if member.islnk():
                safe_path(member.linkname)
                require(member.linkname in seen, "unresolved worker hard link")
                if member.linkname in files:
                    files[name] = files[member.linkname]
            seen.add(name)
            if name in SDK_ROOTS:
                require(member.isdir(), "missing SDK directory")
                sdk.add(name)
            if name in SDK_ROOTS or name.startswith(SDK_PREFIXES):
                require(member.uid == 0 and (member.issym() or member.mode & 0o022 == 0),
                        "mutable worker toolchain")
            if not member.isreg():
                continue
            require(member.mode & 0o6000 == 0, "privileged worker binary")
            with layer.extractfile(member) as stream:
                if name.endswith(HEAP_SUFFIX):
                    require(name == HEAP_HEADER and 0 < member.size <= CHUNK,
                            "unexpected priority queue header")
                    digest = hashlib.sha256(stream.read(member.size)).hexdigest()
                    row = {"kind": "header", "size": member.size, "sha256": digest, "markers": []}
                else:
                    row = observe_binary(stream, member.size)
            if row is not None:
                files[name] = row
        # The stream adapter can read ahead. Include any buffered suffix here.
        while block := layer.fileobj.read(CHUNK):
            require(not block.strip(b"\0"), "data after the worker layer")
    require(sdk == set(SDK_ROOTS), "incomplete SDK")
    return files


def verify_files(files, architecture):
    required = required_files(architecture)
    require(isinstance(files, dict) and required.keys() <= files.keys()
            and len(files) <= MAX_ENTRIES, "missing native worker files")
    counts = {"elf": 0, "ar": 0, "header": 0}
    for path, row in files.items():
        safe_path(path)
        require(set(row) == {"size", "kind", "sha256", "markers"}
                and type(row["size"]) is int and 8 <= row["size"] <= MAX_BINARY
                and (row["size"] > 8 or (row["kind"] == "ar" and path in EMPTY_ARCHIVES))
                and row["kind"] in counts and DIGEST.fullmatch(row["sha256"]),
                "invalid native worker file")
        markers = row["markers"]
        require(isinstance(markers, list) and all(m in SIGNATURES for m in markers)
                and markers == sorted(set(markers)), "invalid native signatures")
        expected = required.get(path, set())
        require(set(markers) & CONTENT == expected & CONTENT and expected <= set(markers),
                "unexpected native code or missing backport signature")
        if path == HEAP_HEADER or row["kind"] == "header":
            require(path == HEAP_HEADER and row["kind"] == "header" and row["sha256"] == HEAP_SHA256
                    and not markers, "unexpected priority queue header")
        elif path in required:
            require(row["kind"] == ("ar" if path.endswith(".a") else "elf"),
                    "unexpected native file format")
        counts[row["kind"]] += 1
    return counts


def installed_hashes(docker, cid, temp, architecture, rust):
    # Read the active files from the stopped container, independently of the
    # saved archive. Reuse the exact bytes already read for RustSec.
    hashes = {row["path"][1:]: row["sha256"] for row in rust["tools"].values()}
    for index, name in enumerate(required_files(architecture)):
        if name not in hashes:
            path = temp / f"native-{index}"
            docker("cp", cid + ":/" + name, str(path))
            hashes[name] = hashlib.sha256(read_evidence(path, MAX_BINARY)).hexdigest()
    return hashes


def verify_native(inventory, rust, architecture):
    verify_layout(inventory["layers"])
    files = inventory["native"]
    counts = verify_files(files, architecture)
    expected = {path: files[path]["sha256"] for path in required_files(architecture)}
    require(inventory["active"] == expected, "native worker files differ from installed files")
    for row in rust["tools"].values():
        require(expected[row["path"][1:]] == row["sha256"], "RustSec scanned another binary")
    return {**counts, "active": len(expected)}
