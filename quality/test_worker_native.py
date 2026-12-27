"""Independent failure and positive controls for the native layer inventory."""
import copy
import hashlib
from io import BytesIO
from pathlib import Path
import tarfile
import tempfile
import unittest

import worker_native as native
from test_worker_rust_binaries import evidence as rust_evidence


COUNTS = {"elf": 12, "ar": 2, "header": 1, "active": 15}
ELF = b"\x7fELF\x02\x01\x01\0"
SQLITE = b"SQLite format 3\0sqlite_autoindex_"


def layer_bytes(entries, *, sdk_mode=0o755, sdk_uid=0):
    output = BytesIO()
    with tarfile.open(fileobj=output, mode="w") as archive:
        for directory in ("usr/local/cargo", "usr/local/rustup"):
            item = tarfile.TarInfo(directory)
            item.type = tarfile.DIRTYPE
            item.uid, item.mode = sdk_uid, sdk_mode
            archive.addfile(item)
        for name, body in entries:
            item = tarfile.TarInfo(name)
            if isinstance(body, str):
                item.type, item.linkname = tarfile.LNKTYPE, body
                archive.addfile(item)
            else:
                item.size = len(body)
                archive.addfile(item, BytesIO(body))
    return output.getvalue()


def sample_native(rust):
    files = {}
    for path, markers in native.required_files("amd64").items():
        if path == native.HEAP_HEADER:
            files[path] = {"size": 87, "kind": "header", "sha256": native.HEAP_SHA256, "markers": []}
            continue
        body = b"!<arch>\n" if path.endswith(".a") else ELF
        body += path.encode() + b"\0" + b"\0".join(native.SIGNATURES[key] for key in markers)
        files[path] = native.observe_binary(BytesIO(body), len(body))
    for record in rust["tools"].values():
        files[record["path"][1:]]["sha256"] = record["sha256"]
    return {"native": files, "active": {name: rec["sha256"] for name, rec in files.items()}}


class NativeInventory(unittest.TestCase):
    def test_scans_every_regular_binary_and_hard_link_without_extraction(self):
        data = layer_bytes([("tool", ELF + SQLITE), ("alias", "tool"),
                            ("library", b"!<arch>\n" + SQLITE), ("data", SQLITE)])
        files = native.observe_layer(BytesIO(data))
        self.assertEqual(set(files), {"tool", "alias", "library"})
        self.assertEqual(files["tool"], files["alias"])
        self.assertEqual(files["tool"]["sha256"], hashlib.sha256(ELF + SQLITE).hexdigest())
        self.assertEqual(files["library"]["kind"], "ar")
        self.assertEqual(files["tool"]["markers"], ["SQLite header", "SQLite index"])

    def test_rejects_ambiguous_names_links_and_writable_sdk(self):
        for entries in ([("a", b""), ("a", ELF + SQLITE)], [("../out", b"")],
                        [("/a", b"")], [("x//y", b"")], [(".wh.tool", b"")],
                        [("alias", "missing")], [("thin", b"!<thin>\nobject")]):
            with self.subTest(path=entries[0][0]), self.assertRaises(ValueError):
                native.observe_layer(BytesIO(layer_bytes(entries)))
        for args in ({"sdk_uid": 65532}, {"sdk_mode": 0o775}, {"sdk_mode": 0o757}):
            with self.assertRaisesRegex(ValueError, "mutable"):
                native.observe_layer(BytesIO(layer_bytes([], **args)))
        with self.assertRaisesRegex(ValueError, "after"):
            native.observe_layer(BytesIO(layer_bytes([]) + b"hidden"))

    def test_read_budget_and_markers_across_blocks(self):
        reads = []

        class Reader(BytesIO):
            def read(self, n=-1):
                reads.append(n)
                return super().read(n)

        data = ELF + b"x" * (native.CHUNK - 2) + SQLITE
        self.assertEqual(native.observe_binary(Reader(data), len(data))["markers"],
                         ["SQLite header", "SQLite index"])
        self.assertEqual(reads, [8, native.CHUNK, len(SQLITE) - 2])
        reads.clear()
        with self.assertRaisesRegex(ValueError, "size"):
            native.observe_binary(Reader(ELF), native.MAX_BINARY + 1)
        self.assertEqual(reads, [8])
        with self.assertRaisesRegex(ValueError, "truncated"):
            native.observe_binary(Reader(ELF), 100)

    def test_active_files_include_only_checked_backports_and_scanned_tools(self):
        rust = rust_evidence()
        inventory = {"layers": ["layer"], **sample_native(rust)}
        self.assertEqual(native.verify_native(inventory, rust, "amd64"), COUNTS)
        cargo = rust["tools"]["cargo"]["path"][1:]
        bad = copy.deepcopy(inventory)
        bad["native"][cargo]["markers"] = sorted(native.SQLITE | {"curl ABI", "SQLite ABI"})
        with self.assertRaisesRegex(ValueError, "unexpected native code"):
            native.verify_native(bad, rust, "amd64")
        for marker in ("SQLite ABI", "curl ABI"):
            bad = copy.deepcopy(inventory)
            bad["native"][cargo]["markers"].remove(marker)
            with self.assertRaises(ValueError):
                native.verify_native(bad, rust, "amd64")
        for name in inventory["native"]:
            bad = copy.deepcopy(inventory)
            del bad["native"][name]
            with self.subTest(path=name), self.assertRaises(ValueError):
                native.verify_native(bad, rust, "amd64")
        for name in ("usr/lib/libsqlite3.a", "usr/local/bin/node", "usr/bin/Xvfb",
                     "usr/lib/libicuuc.a", "usr/lib/libexpat.so.1.14.0"):
            bad = copy.deepcopy(inventory)
            bad["native"]["opt/unused"] = bad["native"][name]
            with self.subTest(path=name), self.assertRaisesRegex(ValueError, "unexpected native code"):
                native.verify_native(bad, rust, "amd64")
        bad = copy.deepcopy(inventory)
        bad["active"][cargo] = "1" * 64
        with self.assertRaisesRegex(ValueError, "differ"):
            native.verify_native(bad, rust, "amd64")
        bad["native"][cargo]["sha256"] = "1" * 64
        with self.assertRaisesRegex(ValueError, "another binary"):
            native.verify_native(bad, rust, "amd64")
        with self.assertRaisesRegex(ValueError, "verified layer"):
            native.verify_native({**inventory, "layers": ["old", "new"]}, rust, "amd64")

    def test_compatibility_stubs_do_not_allow_unexpected_empty_libraries(self):
        files = sample_native(rust_evidence())["native"]
        empty = native.observe_binary(BytesIO(b"!<arch>\n"), 8)
        files["usr/lib/libpthread.a"] = empty
        self.assertEqual(native.verify_files(files, "amd64")["ar"], 3)
        files["usr/lib/other.a"] = empty
        with self.assertRaises(ValueError):
            native.verify_files(files, "amd64")

    def test_priority_queue_header_requires_the_exact_patched_file(self):
        body = b"changed header"
        changed = native.observe_layer(BytesIO(layer_bytes([(native.HEAP_HEADER, body)])))
        self.assertEqual(changed[native.HEAP_HEADER]["sha256"], hashlib.sha256(body).hexdigest())
        files = sample_native(rust_evidence())["native"]
        with self.assertRaisesRegex(ValueError, "priority queue"):
            native.verify_files({**files, **changed}, "amd64")
        with self.assertRaisesRegex(ValueError, "priority queue"):
            native.observe_layer(BytesIO(layer_bytes([("other" + native.HEAP_SUFFIX, body)])))

    def test_stopped_container_readback_covers_every_additional_path(self):
        rust = rust_evidence()
        calls = []

        def docker(*args):
            operation, remote, destination = args
            self.assertEqual(operation, "cp")
            self.assertTrue(remote.startswith("container:/"))
            calls.append(remote[11:])
            Path(destination).write_bytes(remote.encode())

        with tempfile.TemporaryDirectory() as work:
            hashes = native.installed_hashes(docker, "container", Path(work), "amd64", rust)
        tools = {row["path"][1:] for row in rust["tools"].values()}
        self.assertCountEqual(calls, set(native.required_files("amd64")) - tools)
        self.assertEqual(set(hashes), set(calls) | tools)
        for name in calls:
            self.assertEqual(hashes[name], hashlib.sha256(("container:/" + name).encode()).hexdigest())
