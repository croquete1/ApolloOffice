"""Negative controls for RustSec coverage of the actual worker tools."""
import copy
from datetime import datetime, timezone
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zlib

import worker_rust_binaries as rust


EXPECTED_COUNTS = {"fnm": 4, "pnpm": 10, "cargo": 15}
SOURCE = {"image_id": "worker", "config": "config", "architecture": "amd64",
          "worker_tools": "2026.12.27.2"}


def section(name, kind, start, length):
    return rust.SECTION.pack(name, kind, 0, 0, start, length, 0, 0, 1, 0)


def fixture(payload, duplicate=False):
    index = b"\0.shstrtab\0.dep-v0\0"
    header = bytearray(64)
    header[:7] = b"\x7fELF\x02\x01\x01"
    struct.pack_into("<HHI", header, 16, 3, 62, 1)
    struct.pack_into("<Q", header, 40, 64)
    n = 4 if duplicate else 3
    struct.pack_into("<6H", header, 52, 64, 0, 0, rust.SECTION.size, n, 1)
    start = len(header) + n * rust.SECTION.size
    sections = bytes(rust.SECTION.size) + section(1, 3, start, len(index))
    sections += section(11, 1, start + len(index), len(payload)) * (n - 2)
    return bytes(header) + sections + index + payload


def inventory(tool):
    name, version = rust.ROOTS[tool]
    deps = [{"name": key, "version": value, "source": "crates.io"}
            for key, value in rust.EXPECTED[tool].items()]
    return {"format": 2, "packages": [
        {"name": name, "version": version, "root": True, "source": "local",
         "dependencies": list(range(1, len(deps) + 1))}, *deps]}


def audit():
    return {
        "database": {"advisory-count": 11, "last-commit": "a" * 40,
                     "last-updated": datetime.now(timezone.utc).isoformat()},
        "settings": {"ignore": [], "target_arch": [], "target_os": [], "severity": None,
                     "informational_warnings": ["unmaintained", "unsound", "notice"]},
        "lockfile": {"dependency-count": 42},
        "vulnerabilities": {"found": False, "count": 0, "list": []}, "warnings": {},
    }


def evidence():
    tools = {}
    database = audit()["database"]
    for tool, path in (("fnm", "/usr/local/bin/fnm"),
                       ("cargo", "/usr/local/rustup/toolchains/1.100.1-x86_64-unknown-linux-gnu/bin/cargo"),
                       ("pnpm", "/usr/local/lib/node_modules/pnpm/node_modules/"
                                "@pnpm/exe.linux-x64/pnpm")):
        packages = inventory(tool)
        report = audit()
        report["lockfile"]["dependency-count"] = len(packages["packages"])
        report["database"] = copy.deepcopy(database)
        digest = {"fnm": "b", "pnpm": "c", "cargo": "d"}[tool] * 64
        tools[tool] = {"path": path, "sha256": digest,
                       "inventory": packages, "rustsec": report}
    return {"image_id": "worker", "config": "config", "tools": tools, "auditor": rust.AUDITOR,
            "checked_at": datetime.now(timezone.utc).isoformat()}


def trivy_tools():
    rows = []
    for entry in evidence()["tools"].values():
        root, *packages = entry["inventory"]["packages"]
        rows.append({"Type": "rustbinary", "Class": "lang-pkgs", "Target": entry["path"][1:],
                     "Packages": [
                         {"ID": root["name"] + "@" + root["version"], "Name": root["name"],
                          "Version": root["version"], "Relationship": "root",
                          "DependsOn": [p["name"] + "@" + p["version"] for p in packages]},
                         *[{"ID": p["name"] + "@" + p["version"], "Name": p["name"],
                            "Version": p["version"]} for p in packages]]})
    return rows


class BinaryAuditorTests(unittest.TestCase):
    def setUp(self):
        area = tempfile.TemporaryDirectory()
        self.addCleanup(area.cleanup)
        self.work = Path(area.name).resolve()
        self.executable = self.work / "cargo-audit.exe"
        self.executable.write_bytes(b"first executable")

    @staticmethod
    def probe_results():
        return [
            subprocess.CompletedProcess([], 0, stdout=b"cargo-audit 0.23.0\n"),
            subprocess.CompletedProcess([], 0, stdout=b"Usage: cargo audit bin [OPTIONS] <BINARY_PATHS>...\n"),
        ]

    def test_preflight_requires_both_exact_version_and_bin(self):
        version, usage = self.probe_results()
        for responses in ([subprocess.CompletedProcess([], 1, stdout=version.stdout)],
                          [subprocess.CompletedProcess([], 0, stdout=b"cargo-audit 0.22.0")],
                          [version, subprocess.CompletedProcess([], 0, stdout=b"Usage: cargo audit [OPTIONS]")],
                          [version, subprocess.CompletedProcess([], 1, stdout=usage.stdout)]):
            with (self.subTest(responses=responses),
                  patch.object(rust.shutil, "which", return_value=str(self.executable)),
                  patch.object(rust.subprocess, "run", side_effect=responses) as run):
                with self.assertRaises(ValueError):
                    rust.prepare_auditor(self.work)
                self.assertEqual(run.call_count, len(responses))

    def test_preflight_binds_all_copies_and_rejects_replaced_auditor(self):
        def copy(action, source, dest):
            self.assertEqual(action, "cp")
            tool = Path(dest).stem
            self.assertEqual(source, "container:" + rust.installed_paths("amd64")[tool])
            data = fixture(zlib.compress(json.dumps(inventory(tool)).encode()))
            Path(dest).write_bytes(data)

        report = audit()
        commands = []

        def scan(command, **kwargs):
            commands.append(command)
            self.assertEqual(kwargs["cwd"], self.work)
            tool = Path(command[-1]).stem
            report["lockfile"]["dependency-count"] = len(inventory(tool)["packages"])
            return subprocess.CompletedProcess(command, 0, stdout=json.dumps(report).encode())

        with (patch.object(rust.shutil, "which", return_value=str(self.executable)) as locate,
              patch.object(rust.subprocess, "run", side_effect=self.probe_results()) as run):
            auditor = rust.prepare_auditor(self.work)
            locate.return_value = None
            run.side_effect = scan
            result = rust.inspect_rust_tools(copy, "container", self.work, "amd64", auditor)
            self.assertEqual(set(result["tools"]), {"cargo", "fnm", "pnpm"})
            self.assertEqual(commands, [
                [self.executable, "audit", "--deny", "warnings", "--format", "json", "bin",
                 str(self.work / (tool + ".elf"))] for tool in rust.installed_paths("amd64")])
            locate.assert_called_once_with("cargo-audit")
            self.executable.write_bytes(b"other executable")
            with self.assertRaisesRegex(ValueError, "executable changed"):
                rust.scan_binary(auditor, self.work / "cargo.elf", "cargo", "amd64")
            self.assertEqual(len(commands), 3)

    def test_valid_report_cannot_override_a_failed_or_changed_auditor(self):
        tool = "fnm"
        binary = self.work / "fnm.elf"
        data = inventory(tool)
        binary.write_bytes(fixture(zlib.compress(json.dumps(data).encode())))
        report = audit()
        report["lockfile"]["dependency-count"] = len(data["packages"])
        valid = json.dumps(report).encode()
        auditor = rust.BinaryAuditor(self.executable, rust.sha256(self.executable))
        for code, output, error in ((1, valid, "returned an error"), (2, b"", "no valid JSON"),
                                    (0, b"broken", "no valid JSON"), (0, valid, "executable changed")):
            def invoke(command, **_):
                if error == "executable changed":
                    self.executable.write_bytes(b"changed while scanning")
                return subprocess.CompletedProcess(command, code, stdout=output)

            with (self.subTest(code=code, error=error), patch.object(rust.subprocess, "run", side_effect=invoke),
                  self.assertRaisesRegex(ValueError, error)):
                rust.scan_binary(auditor, binary, tool, "amd64")


class RustWorkerCoverage(unittest.TestCase):
    def test_strict_embedded_inventory(self):
        blob = zlib.compress(b'{"packages":[],"format":2}')
        data = fixture(blob)
        self.assertEqual(rust.inventory_payload(data, "amd64"), {"packages": [], "format": 2})
        for malformed in (data[:63], data[:-1], data.replace(b".dep-v0", b".random"),
                          fixture(blob, duplicate=True), fixture(blob[:-1]),
                          fixture(blob + blob), fixture(zlib.compress(b'{"x":0,"x":1}'))):
            with self.assertRaises((ValueError, zlib.error)):
                rust.inventory_payload(malformed, "amd64")
        with self.assertRaisesRegex(ValueError, "target"):
            rust.inventory_payload(data, "arm64")
        with patch.object(rust, "INDEX_LIMIT", 40), self.assertRaisesRegex(ValueError, "inventory"):
            rust.inventory_payload(fixture(zlib.compress(b"x" * 41)), "amd64")

    def test_graph_requires_real_root_exact_versions_and_complete_reachability(self):
        for tool in rust.ROOTS:
            base = inventory(tool)
            self.assertEqual(rust.checked_graph(base, tool), len(base["packages"]))
            for index, key, value in (
                    (0, "root", 1), (0, "version", "1.0.0"), (0, "name", "other"),
                    (0, "source", "git"), (1, "version", "0.0.0"), (1, "name", "chrono"),
                    (0, "kind", "build"), (1, "source", "incomplete"),
                    (1, "dependencies", [0]), (1, "dependencies", [2, 2]),
                    (0, "dependencies", [True, 2, 3]), (0, "dependencies", [1]),
                    (1, "dependencies", [-1]), (1, "dependencies", [9999])):
                with self.subTest(tool=tool, key=key, value=value):
                    changed = copy.deepcopy(base)
                    changed["packages"][index][key] = value
                    with self.assertRaises(ValueError):
                        rust.checked_graph(changed, tool)

            changed = copy.deepcopy(base)
            changed["packages"][0]["dependencies"].append(len(changed["packages"]))
            changed["packages"].append(copy.deepcopy(changed["packages"][1]))
            with self.assertRaises(ValueError):
                rust.checked_graph(changed, tool)

    def test_cargo_requires_published_dependencies_fixed_gix_and_runtime_sqlite(self):
        for name, key, value in (("faster-hex", "source", "local"),
                                 ("gix", "version", "0.85.0"),
                                 ("gix-transport", "source", "local"),
                                 ("libsqlite3-sys", "kind", "build"),
                                 ("rusqlite", "version", "0.40.1"),
                                 ("git2", "source", "git")):
            data = inventory("cargo")
            next(p for p in data["packages"] if p["name"] == name)[key] = value
            with self.subTest(name=name), self.assertRaises(ValueError):
                rust.checked_graph(data, "cargo")

    def test_legacy_replay_is_never_an_alternative_for_a_current_capture(self):
        old = dict(SOURCE)
        del old["worker_tools"]
        report = evidence()
        with self.assertRaises(ValueError):
            rust.verified_counts(report, old)
        del report["tools"]["cargo"]
        for historical, source in ((True, SOURCE), (False, SOURCE), (False, old),
                                   (True, {**old, "worker_tools": None})):
            with self.assertRaises(ValueError):
                rust.verified_counts(report, source, historical=historical)
        self.assertEqual(rust.verified_counts(report, old, historical=True), {"fnm": 4, "pnpm": 10})

    def test_artifact_binds_all_installed_tools_and_audit_to_the_image(self):
        source = dict(SOURCE)
        valid = evidence()
        counts = rust.verified_counts(valid, source)
        self.assertEqual(counts, EXPECTED_COUNTS)
        self.assertEqual(rust.installed_paths("arm64")["cargo"],
                         "/usr/local/rustup/toolchains/1.100.1-aarch64-unknown-linux-gnu/bin/cargo")
        for field in ("image_id", "config", "auditor"):
            with self.assertRaises(ValueError):
                rust.verified_counts({**valid, field: "foreign"}, source)
        with self.assertRaises(ValueError):
            rust.verified_counts(valid, {**source, "architecture": "arm64"})
        for field, value in (("path", "/tmp/tool"), ("sha256", "d" * 63),
                             ("sha256", valid["tools"]["fnm"]["sha256"])):
            changed = copy.deepcopy(valid)
            changed["tools"]["pnpm"][field] = value
            with self.assertRaises(ValueError):
                rust.verified_counts(changed, source)
        changed = copy.deepcopy(valid)
        changed["tools"]["pnpm"]["rustsec"]["database"]["last-commit"] = "b" * 40
        with self.assertRaises(ValueError):
            rust.verified_counts(changed, source)
        del changed["tools"]["pnpm"]
        with self.assertRaises(ValueError):
            rust.verified_counts(changed, source)

    def test_trivy_must_include_exactly_the_runtime_graph_and_rustsec_keeps_build_tools(self):
        data = evidence()
        fnm = data["tools"]["fnm"]["inventory"]
        fnm["packages"][0]["dependencies"].append(len(fnm["packages"]))
        fnm["packages"].append({"name": "sample-build", "version": "1.0.0",
                                "source": "crates.io", "kind": "build"})
        data["tools"]["fnm"]["rustsec"]["lockfile"]["dependency-count"] += 1
        self.assertEqual(rust.verified_counts(data, SOURCE)["fnm"], 5)
        actual = trivy_tools()
        rust.verify_trivy(data, {"Results": actual})
        for entries in (actual[:1], actual + [actual[0]], []):
            with self.assertRaises(ValueError):
                rust.verify_trivy(data, {"Results": entries})
        for field, value in (("Name", "other"), ("ID", "other@0.0.0"), ("Version", "1.3.0"),
                             ("Relationship", "direct"), ("DependsOn", [])):
            changed = copy.deepcopy(actual)
            changed[0]["Packages"][0][field] = value
            with self.assertRaises(ValueError):
                rust.verify_trivy(data, {"Results": changed})
        for mode in ("dropped", "duplicate", "wrong-path", "inactive"):
            changed = copy.deepcopy(actual)
            if mode == "dropped":
                changed[1]["Packages"].pop()
            elif mode == "duplicate":
                changed[1]["Packages"].append(changed[1]["Packages"][1])
            elif mode == "wrong-path":
                changed[1]["Target"] = "tmp/other"
            else:
                changed[1]["Class"] = "os-pkgs"
            with self.assertRaises(ValueError):
                rust.verify_trivy(data, {"Results": changed})

    def test_audit_cannot_silently_filter_or_downgrade(self):
        rust.validate_report(audit(), 42)
        for group, key, value in (
                ("database", "advisory-count", False), ("database", "last-commit", ""),
                ("database", "last-updated", "2026-01-01"),
                ("database", "last-updated", "2999-01-01T00:00:00+00:00"),
                ("database", "last-updated", "1999-01-01T00:00:00+00:00"),
                ("settings", "target_arch", ["x86"]), ("settings", "target_os", ["linux"]),
                ("settings", "ignore", ["hidden"]), ("settings", "severity", "critical"),
                ("settings", "informational_warnings", ["unsound"]),
                ("lockfile", "dependency-count", 41), ("vulnerabilities", "found", True),
                ("vulnerabilities", "count", 1), ("vulnerabilities", "list", [{"id": "test"}]),
                ("warnings", "unmaintained", ["example"])):
            with self.subTest(key=key):
                report = audit()
                report[group][key] = value
                with self.assertRaises(ValueError):
                    rust.validate_report(report, 42)

    def test_no_audit_fallback_or_execution_when_inventory_is_missing(self):
        with tempfile.TemporaryDirectory() as work, patch("worker_rust_binaries.subprocess.run") as run:
            binary = Path(work) / "pnpm.elf"
            binary.write_bytes(fixture(zlib.compress(b'{}')).replace(b".dep-v0", b".random"))
            with self.assertRaisesRegex(ValueError, "inventory"):
                rust.scan_binary(Path(work) / "auditor", binary, "pnpm", "amd64")
            run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
