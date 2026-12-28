"""Verify cargo-auditable inventories of installed Linux CLI tools without executing them."""
from collections import Counter
from datetime import datetime, timedelta, timezone
from graphlib import TopologicalSorter
import hashlib
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
from typing import NamedTuple
import zlib

from worker_evidence import WORKER_TOOLS, decode, read_evidence, require, sha256


MACHINES = {"amd64": 62, "arm64": 183}
ARCHES = {"amd64": "x64", "arm64": "arm64"}
RUST_ARCHES = {"amd64": "x86_64", "arm64": "aarch64"}
BINARY_LIMIT = 100_000_000
INDEX_LIMIT = 8_000_000
SECTION = struct.Struct("<IIQQQQIIQQ")
AUDITOR = "cargo-audit 0.23.0"
AUDIT_BIN = ("audit", "--deny", "warnings", "--format", "json", "bin")
ROOTS = {"fnm": ("fnm", "1.39.0"), "pnpm": ("pnpm-cli", "0.0.1"), "cargo": ("cargo", "0.101.0")}
EXPECTED = {
    "fnm": {"zip": "9.10.1", "tar": "0.4.47", "indicatif": "0.18.6"},
    "pnpm": {
        "signed_note": "0.4.0", "pgp": "0.23.1", "curve25519-dalek": "5.1.0",
        "ed25519-dalek": "3.0.0", "crypto-bigint": "0.7.12", "rsa": "0.10.0",
        "libsqlite3-sys": "0.41.0", "rusqlite": "0.44.0", "h2": "0.4.21",
    },
    "cargo": {
        "libsqlite3-sys": "0.41.0", "rusqlite": "0.44.0", "git2": "0.22.0",
        "libgit2-sys": "0.19.0+2.0.0", "faster-hex": "2.2.0", "gix-transport": "0.63.0",
        "libz-sys": "1.1.33", "imbl": "7.1.0", "gix": "0.91.0", "serde_json": "1.0.157",
        "url": "2.5.9", "filetime": "0.2.30", "curl-sys": "0.4.91+curl-8.22.0",
        "libssh2-sys": "0.3.4",
    },
}


def inventory_payload(data, architecture):
    # The supported targets are little-endian ELF64. Never fall back to
    # searching for package names in strings, which recovers only a subset.
    require(64 <= len(data) <= BINARY_LIMIT and data[:7] == b"\x7fELF\x02\x01\x01",
            "expected ELF64 worker tool")
    kind, machine, version = struct.unpack_from("<HHI", data, 16)
    require(kind in (2, 3) and machine == MACHINES[architecture] and version == 1,
            "wrong ELF target")
    table, = struct.unpack_from("<Q", data, 40)
    header_size, _, _, size, count, string_index = struct.unpack_from("<6H", data, 52)
    require(header_size == 64 and size == SECTION.size and 0 < string_index < count <= 4096
            and table >= 64 and table + size * count <= len(data), "invalid ELF sections")

    def section(index):
        return SECTION.unpack_from(data, table + size * index)

    def contents(row, expected_type):
        start, length = row[4:6]
        require(row[1] == expected_type and 0 < length <= INDEX_LIMIT
                and 64 <= start <= len(data) - length, "invalid ELF section range")
        return data[start:start + length]

    names = contents(section(string_index), 3)
    found = []
    for index in range(count):
        row = section(index)
        start = row[0]
        end = names.find(b"\0", start, start + 1024)
        require(end >= start, "invalid ELF section name")
        if names[start:end] == b".dep-v0":
            require(not found, "duplicate dependency section")
            found.append(contents(row, 1))
    require(len(found) == 1, "full Rust dependency inventory required")
    stream = zlib.decompressobj()
    raw = stream.decompress(found[0], INDEX_LIMIT + 1)
    require(stream.eof and not stream.unused_data and not stream.unconsumed_tail
            and 0 < len(raw) <= INDEX_LIMIT, "invalid embedded Rust inventory")
    return decode(raw)


def checked_graph(inventory, tool):
    require(set(inventory) == {"format", "packages"}
            and type(inventory.get("format")) is int and inventory["format"] == 2,
            "unsupported dependency format")
    packages = inventory["packages"]
    require(isinstance(packages, list) and 0 < len(packages) <= 8192, "invalid package count")
    roots = []
    versions = Counter()
    identities = set()
    graph = TopologicalSorter()
    for i, package in enumerate(packages):
        name, version = package["name"], package["version"]
        require(set(package) <= {"name", "version", "source", "kind", "root", "dependencies"}
                and isinstance(name, str) and re.fullmatch(r"[a-zA-Z0-9_-]{1,128}", name)
                and isinstance(version, str) and len(version) <= 128
                and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][a-zA-Z0-9.+-]+)?", version)
                and package["source"] in ("crates.io", "local", "git")
                and package.get("kind", "runtime") in ("build", "runtime")
                and type(package.get("root", False)) is bool, "bad Rust package")
        identity = (name, version, package["source"])
        require(identity not in identities, "duplicate Rust package")
        identities.add(identity)
        versions[(name, version)] += 1
        require(name not in ("chrono", "bincode"), "unapproved legacy worker dependency")
        if name in EXPECTED[tool]:
            require(version == EXPECTED[tool][name], "unexpected worker dependency version")
            if tool == "cargo":
                require(package["source"] == "crates.io"
                        and package.get("kind", "runtime") == "runtime",
                        "unexpected Cargo dependency source or role")
        if package.get("root"):
            require((name, version) == ROOTS[tool] and package["source"] == "local"
                    and package.get("kind", "runtime") == "runtime",
                    "unexpected CLI identity")
            roots.append(i)
        edges = package.get("dependencies", [])
        require(isinstance(edges, list) and all(type(k) is int and 0 <= k < len(packages)
                                                and k != i for k in edges), "invalid dependency edge")
        require(len(edges) == len(set(edges)), "duplicate dependency edge")
        graph.add(i, *edges)
    graph.prepare()  # Reject cycles even when all packages are reachable.
    require(len(roots) == 1 and all(versions[item] for item in EXPECTED[tool].items()),
            "incomplete CLI dependency graph")
    reached = set()
    pending = list(roots)
    while pending:
        i = pending.pop()
        if i not in reached:
            reached.add(i)
            pending.extend(packages[i].get("dependencies", []))
    require(len(reached) == len(packages), "unreachable inventory entry")
    return len(packages)


def validate_report(report, expected, observed=None):
    database, settings = report["database"], report["settings"]
    require(type(database["advisory-count"]) is int and database["advisory-count"] > 0
            and re.fullmatch(r"[a-f0-9]{40}", database["last-commit"]),
            "RustSec database identity missing")
    checked = observed or datetime.now(timezone.utc)
    updated = datetime.fromisoformat(database["last-updated"].replace("Z", "+00:00"))
    require(updated.tzinfo is not None and checked.tzinfo is not None
            and checked - timedelta(days=7) <= updated <= checked,
            "stale or future RustSec database")
    count = report["lockfile"]["dependency-count"]
    require(type(count) is int and count == expected and settings["ignore"] == []
            and settings["target_arch"] == [] and settings["target_os"] == []
            and settings["severity"] is None
            and isinstance(settings["informational_warnings"], list)
            and sorted(settings["informational_warnings"]) == ["notice", "unmaintained", "unsound"],
            "RustSec coverage mismatch")
    issues = report["vulnerabilities"]
    require(issues["found"] is False and type(issues["count"]) is int
            and issues["count"] == 0 and issues["list"] == [] and report["warnings"] == {},
            "RustSec findings block the worker")


class BinaryAuditor(NamedTuple):
    path: Path
    digest: str

    def invoke(self, args, work, timeout):
        # Cargo can install hard-linked executables. Bind the actual bytes
        # before and after each invocation, independently of later PATH changes.
        def verify():
            require(self.path.is_file() and self.path.resolve(strict=True) == self.path
                    and sha256(self.path) == self.digest, "RustSec executable changed")

        verify()
        result = subprocess.run([self.path, *args], cwd=work, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, timeout=timeout, check=False)
        verify()
        return result


def prepare_auditor(work):
    path = shutil.which("cargo-audit")
    require(path is not None, "install cargo-audit with binary-scanning")
    executable = Path(path)
    require(executable.is_absolute() and executable.is_file(), "absolute RustSec path required")
    executable = executable.resolve(strict=True)
    require(os.name != "nt" or executable.suffix.lower() == ".exe", "native RustSec executable required")
    auditor = BinaryAuditor(executable, sha256(executable))
    version = auditor.invoke(["--version"], work, 30)
    require(version.returncode == 0 and version.stdout.strip() == AUDITOR.encode("ascii"),
            "unexpected RustSec scanner")
    probe = auditor.invoke([*AUDIT_BIN, "--help"], work, 30)
    require(probe.returncode == 0 and b"Usage: cargo audit bin " in probe.stdout,
            f"install {AUDITOR} with --features binary-scanning")
    return auditor


def scan_binary(auditor, binary, tool, architecture):
    data = read_evidence(binary, BINARY_LIMIT)
    inventory = inventory_payload(data, architecture)
    count = checked_graph(inventory, tool)
    digest = hashlib.sha256(data).hexdigest()
    del data
    result = auditor.invoke([*AUDIT_BIN, str(binary)], binary.parent, 300)
    try:
        report = decode(result.stdout)
    except ValueError:
        raise ValueError(f"RustSec returned no valid JSON report for {tool}") from None
    require(hashlib.sha256(read_evidence(binary, BINARY_LIMIT)).hexdigest() == digest,
            "worker binary changed during audit")
    validate_report(report, count)
    require(result.returncode == 0, "RustSec returned an error")
    return {"sha256": digest, "inventory": inventory, "rustsec": report}


def installed_paths(architecture):
    target = RUST_ARCHES[architecture] + "-unknown-linux-gnu"
    return {
        "cargo": f"/usr/local/rustup/toolchains/1.100.1-{target}/bin/cargo",
        "fnm": "/usr/local/bin/fnm",
        "pnpm": ("/usr/local/lib/node_modules/pnpm/node_modules/@pnpm/"
                 f"exe.linux-{ARCHES[architecture]}/pnpm"),
    }


def verified_counts(evidence, source, *, historical=False):
    installed = installed_paths(source["architecture"])
    if historical and "worker_tools" not in source:
        del installed["cargo"]
    else:
        require(source.get("worker_tools") == WORKER_TOOLS, "unexpected worker toolchain")
    require(evidence["auditor"] == AUDITOR and evidence["image_id"] == source["image_id"]
            and evidence["config"] == source["config"] and set(evidence["tools"]) == set(installed),
            "Rust audit identity mismatch")
    observed = datetime.fromisoformat(evidence["checked_at"].replace("Z", "+00:00"))
    require(observed.tzinfo is not None and observed <= datetime.now(timezone.utc),
            "unverified Rust audit time")
    counts = {}
    digests = set()
    database = None
    for tool, path in installed.items():
        row = evidence["tools"][tool]
        digest = row["sha256"]
        require(row["path"] == path and re.fullmatch(r"[a-f0-9]{64}", digest)
                and digest not in digests, "unexpected tool path or hash")
        digests.add(digest)
        counts[tool] = checked_graph(row["inventory"], tool)
        validate_report(row["rustsec"], counts[tool], observed)
        current = row["rustsec"]["database"]
        require(database is None or current == database, "RustSec database changed")
        database = current
    return counts


def verify_trivy(evidence, image):
    """Trivy reports runtime edges. RustSec also checks build-only packages."""
    rows = [r for r in image["Results"] if r["Type"] == "rustbinary"]
    require(len(rows) == len(evidence["tools"]), "incomplete Trivy Rust binaries")
    for entry in evidence["tools"].values():
        target = entry["path"].removeprefix("/")
        matches = [r for r in rows if r["Target"] == target]
        require(len(matches) == 1 and matches[0]["Class"] == "lang-pkgs",
                "unexpected Trivy Rust binary")
        packages = entry["inventory"]["packages"]
        keys = [p["name"] + "@" + p["version"] for p in packages]
        runtime = {i: key for i, key in enumerate(keys) if packages[i].get("kind") != "build"}
        observed = matches[0]["Packages"]
        require(isinstance(observed, list) and len(observed) == len(runtime),
                "incomplete Trivy Rust runtime coverage")
        indexed = {p["ID"]: p for p in observed}
        require(len(indexed) == len(observed) and set(indexed) == set(runtime.values()),
                "inconsistent Trivy Rust packages")
        for i, key in runtime.items():
            row, pkg = indexed[key], packages[i]
            edges = row.get("DependsOn", [])
            expected = sorted(runtime[n] for n in pkg.get("dependencies", []) if n in runtime)
            require(row["Name"] == pkg["name"] and row["Version"] == pkg["version"]
                    and (row.get("Relationship") == "root") == pkg.get("root", False)
                    and isinstance(edges, list) and sorted(edges) == expected,
                    "inconsistent Trivy dependency graph")


def inspect_rust_tools(docker, cid, temp, architecture, auditor):
    tools = {}
    for tool, source in installed_paths(architecture).items():
        binary = temp / (tool + ".elf")
        docker("cp", cid + ":" + source, str(binary))
        tools[tool] = {"path": source, **scan_binary(auditor, binary, tool, architecture)}
    return {"auditor": AUDITOR, "tools": tools, "checked_at": datetime.now(timezone.utc).isoformat()}
