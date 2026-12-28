"""Verify the complete saved worker plus its isolated Debian XDo payload.

Requires a local Linux Docker daemon and a new directory for the evidence.
The candidate itself is never started. Pinned scanners update their advisory data.
"""
import argparse
from collections import Counter
from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tarfile
import tempfile
import uuid

from worker_docker import run_docker
from worker_evidence import TOOLS_LABEL, WORKER_TOOLS, decode, read_evidence, require, sha256
from worker_native import (EMPTY_TAR, installed_hashes, observe_layer, verify_files,
                           verify_layout, verify_native)
from worker_rust_binaries import inspect_rust_tools, prepare_auditor, verified_counts, verify_trivy


TRIVY = "aquasec/trivy@sha256:6c905f47039ccead7e05e9c452b9a880e02d5a410d7eb6b70fa71fd9f7f54a36"
TRIVY_VERSION = "0.77.0"
GO_TOOLS = {"asm", "cgo", "compile", "cover", "fix", "link", "preprofile", "vet"}
DIGEST = re.compile(r"sha256:[0-9a-f]{64}")
NO_PRIVILEGES = ["--cap-drop=ALL", "--security-opt=no-new-privileges"]
CACHE = "/cache"
REQUIRED_OS = frozenset({
    "libexpat1", "expat-dev", "libxml2-16", "sqlite-libs", "python-3.13-base",
    "util-linux", "linux-headers", "git", "xorg-server", "libx11-6", "libxi6",
    "libxtst6", "libxrender1", "libxext6",
})
REQUIRED_NODE = frozenset({
    "npm", "pnpm", "yarn", "glob", "minimatch", "postcss-selector-parser", "tar",
    "path-scurry", "brace-expansion", "@isaacs/nonrecursive-glob-match",
})
XDO = {"libxdo-dev", "libxdo3"}
SEVERITIES = {"CRITICAL", "HIGH", "MEDIUM", "LOW"}
REPORTS = ("source.json", "inventory.json", "image.json", "xdo.json", "rust.json")
REPORT_LIMIT = 128 * 1024 * 1024
SCAN = [
    "--offline-scan", "--skip-db-update", "--skip-java-db-update", "--scanners", "vuln",
    "--list-all-pkgs", "--ignorefile", "/dev/null", "--no-progress", "--format", "json",
    "--parallel", "3", "--timeout", "25m",
]


def docker(*args, timeout=180):
    return run_docker(args, stdout=subprocess.PIPE, check=True, timeout=timeout).stdout


def write_json(path, value):
    with path.open("x", encoding="utf-8", newline="\n") as out:
        json.dump(value, out, ensure_ascii=False, indent=2, sort_keys=True, allow_nan=False)
        out.write("\n")


def verify_db(meta, now):
    require(type(meta["Version"]) is int and meta["Version"] == 2, "unsupported Trivy database")
    updated, downloaded, expires = (datetime.fromisoformat(meta[k].replace("Z", "+00:00"))
                                    for k in ("UpdatedAt", "DownloadedAt", "NextUpdate"))
    require(all(t.utcoffset() == timedelta() for t in (updated, downloaded, expires))
            and now - timedelta(hours=24) <= updated <= downloaded <= now < expires,
            "expired, future or inconsistent Trivy database")


class LayerReader:
    def __init__(self, stream):
        self.stream = stream
        self.remaining = 20 * 1024**3
        self.digest = hashlib.sha256()

    def read(self, size):
        require(0 < size <= 1024**2, "unbounded worker layer read")
        block = self.stream.read(min(size, self.remaining + 1))
        self.remaining -= len(block)
        require(self.remaining >= 0, "worker layers exceed verification budget")
        self.digest.update(block)
        return block


def layer_stream(stack, image, layer):
    require(layer.isreg() and layer.size > 0, "missing layer data")
    raw = stack.enter_context(image.extractfile(layer))
    if raw.peek(2).startswith(b"\x1f\x8b"):
        return stack.enter_context(gzip.GzipFile(fileobj=raw))
    return raw


def verify_layers(image, members, names, expected):
    verify_layout(expected)
    require(isinstance(names, list) and len(names) == len(expected), "unexpected layer count")
    digest = expected[0]
    require(bool(DIGEST.fullmatch(digest)), "invalid DiffID")
    with ExitStack() as stack:
        if len(names) == 2:
            empty = layer_stream(stack, image, members[names[1]])
            require(empty.read(len(EMPTY_TAR) + 1) == EMPTY_TAR, "non-empty WORKDIR layer")
        stream = LayerReader(layer_stream(stack, image, members[names[0]]))
        native = observe_layer(stream)
        require(not stream.read(1) and stream.digest.hexdigest() == digest[7:],
                "unexpected layer contents")
        return native


def read_config(archive, inspect):
    # Docker Engine may return a config ID or an OCI index digest. Check
    # actual bytes and the ordered, uncompressed layer identities in both cases.
    with tarfile.open(archive, "r:") as image:
        members = {}
        for member in image:
            require(member.name not in members, "duplicate archive member")
            members[member.name] = member

        def read(name):
            info = members[name]
            require(info.isreg() and 0 < info.size <= 16 * 1024**2, "invalid manifest entry")
            data = image.extractfile(info).read()
            require(len(data) == info.size, "truncated archive manifest")
            return data

        def blob(digest):
            require(bool(DIGEST.fullmatch(digest)), "invalid content digest")
            content = read("blobs/sha256/" + digest[7:])
            require(hashlib.sha256(content).hexdigest() == digest[7:], "manifest digest mismatch")
            return decode(content)

        [manifest] = decode(read("manifest.json"))
        raw = read(manifest["Config"])
        identity = "sha256:" + hashlib.sha256(raw).hexdigest()
        config = decode(raw)
        require(config["config"]["Labels"].get(TOOLS_LABEL) == WORKER_TOOLS
                and inspect["Config"]["Labels"].get(TOOLS_LABEL) == WORKER_TOOLS
                and config["config"]["User"] == inspect["Config"]["User"] == "65532:65532",
                "unverified worker toolchain")
        layers = inspect["RootFS"]["Layers"]
        require(layers and config["rootfs"]["diff_ids"] == layers
                and len(manifest["Layers"]) == len(layers), "image layers do not match")
        require(config["os"] == inspect["Os"] == "linux"
                and config["architecture"] == inspect["Architecture"], "wrong target")
        if identity != inspect["Id"]:
            index = blob(inspect["Id"])
            if "manifests" in index:
                [descriptor] = [entry for entry in index["manifests"]
                                if entry["platform"]["os"] == "linux"
                                and entry["platform"]["architecture"] == inspect["Architecture"]]
                index = blob(descriptor["digest"])
            require(index["config"]["digest"] == identity, "wrong OCI configuration")
        return identity, verify_layers(image, members, manifest["Layers"], layers)


def package_index(result):
    rows = result["Packages"]
    require(isinstance(rows, list) and rows, "missing package inventory")
    for row in rows:
        require(all(isinstance(row[k], str) and row[k].strip() for k in ("Name", "Version")),
                "invalid package identity")
    return Counter((row["Name"], row["Version"]) for row in rows)


def parse_apk(raw):
    pairs = []
    for record in raw.decode("utf-8").strip().split("\n\n"):
        [name] = [line[2:] for line in record.splitlines() if line.startswith("P:")]
        [version] = [line[2:] for line in record.splitlines() if line.startswith("V:")]
        [origin] = [line[2:] for line in record.splitlines() if line.startswith("o:")]
        require(name and version and origin, "invalid installed APK record")
        pairs.append((name, version, origin))
    require(len(pairs) == len({row[0] for row in pairs}), "duplicate installed package")
    return Counter(pairs)


def verify_reports(native, xdo, config, layers, apk, architecture):
    require(native["ArtifactType"] == "container_image" and xdo["ArtifactType"] == "filesystem",
            "unexpected scan target type")
    require(architecture in ("amd64", "arm64")
            and native["Metadata"]["ImageConfig"]["architecture"] == architecture
            and native["Metadata"]["ImageID"] == config
            and native["Metadata"]["DiffIDs"] == layers, "Trivy analyzed another image")
    require(native["Metadata"]["OS"]["Family"] == "wolfi"
            and xdo["Metadata"]["OS"]["Family"] == "debian"
            and xdo["Metadata"]["OS"]["Name"].split(".")[0] == "13", "unknown OS coverage")
    [wolfi] = [r for r in native["Results"] if r["Class"] == "os-pkgs"]
    [debian] = xdo["Results"]
    require(wolfi["Type"] == "wolfi" and debian["Type"] == "debian"
            and debian["Class"] == "os-pkgs", "incomplete OS detection")
    installed = package_index(wolfi)
    observed = Counter((p["Name"], p["Version"], p["SrcName"]) for p in wolfi["Packages"])
    require(observed == apk and REQUIRED_OS <= {key[0] for key in installed},
            "Trivy inventory differs from the installed APK database")
    require(any(p["Name"] == "libexpat1" and p["SrcName"] == "expat"
                for p in wolfi["Packages"]), "missing Expat source identity")
    xpackages = package_index(debian)
    require(sum(xpackages.values()) == 2 and {key[0] for key in xpackages} == XDO
            and all(p["SrcName"] == "xdotool" and p["Arch"] == architecture
                    for p in debian["Packages"]),
            "incomplete Debian package coverage")
    [node] = [row for row in native["Results"] if row["Type"] == "node-pkg"]
    packages = package_index(node)
    require(node["Class"] == "lang-pkgs" and REQUIRED_NODE <= {key[0] for key in packages},
            "incomplete npm coverage")
    go = [row for row in native["Results"] if row["Type"] == "gobinary"]
    required = {"usr/local/go/bin/go", "usr/local/go/bin/gofmt"}
    required.update(f"usr/local/go/pkg/tool/linux_{architecture}/{tool}" for tool in GO_TOOLS)
    require(required <= {r["Target"] for r in go}
            and all(r["Class"] == "lang-pkgs" and ("stdlib", "v1.27.5") in package_index(r)
                    for r in go), "incomplete Go coverage")
    counts = Counter()
    for report in (native, xdo):
        require(type(report["SchemaVersion"]) is int and report["SchemaVersion"] == 2
                and report["Trivy"]["Version"] == TRIVY_VERSION, "unsupported Trivy report")
        require(not report["Metadata"]["OS"].get("EOSL"), "unsupported OS")
        for row in report["Results"]:
            findings = row.get("Vulnerabilities", [])
            require(isinstance(findings, list), "invalid vulnerabilities")
            for finding in findings:
                require(isinstance(finding["VulnerabilityID"], str)
                        and finding["VulnerabilityID"].strip() and finding["Severity"] in SEVERITIES,
                        "unclassified finding")
                counts[finding["Severity"]] += 1
    return {"wolfi": sum(installed.values()), "debian": 2, "node": sum(packages.values()),
            "go": len(go), "findings": {key: counts[key] for key in sorted(SEVERITIES)},
            "passed": counts["CRITICAL"] == counts["HIGH"] == 0}


def replay_snapshot(files, image_id, *, live):
    """Recompute the original result using the independent APK and layer observations."""
    require(set(files) == {*REPORTS, "result.json"} and sum(map(len, files.values())) <= REPORT_LIMIT,
            "incomplete or oversized scan")
    source, inventory, image, xdo, rust = (decode(files[name]) for name in REPORTS)
    observed = datetime.fromisoformat(rust["checked_at"].replace("Z", "+00:00"))
    require(DIGEST.fullmatch(image_id) and source["image_id"] == image_id
            and DIGEST.fullmatch(source["config"]) and source["scanner"] == TRIVY
            and source["version"].splitlines()[0] == f"Version: {TRIVY_VERSION}"
            and re.fullmatch(r"[a-f0-9]{64}", source["archive_sha256"]),
            "unverified scan identity")
    verify_db(source["database"], observed)
    if live:
        verify_db(source["database"], datetime.now(timezone.utc))
    layers = inventory["layers"]
    installed = inventory["installed"].encode("utf-8")
    require(isinstance(layers, list) and layers and all(DIGEST.fullmatch(item) for item in layers)
            and hashlib.sha256(installed).hexdigest() == source["apk_sha256"],
            "invalid installed inventory")
    calculated = verify_reports(image, xdo, source["config"], layers, parse_apk(installed),
                                source["architecture"])
    calculated["rust"] = verified_counts(rust, source, historical=not live)
    if live or "worker_tools" in source:
        calculated["native"] = verify_native(inventory, rust, source["architecture"])
    else:
        require("native" not in inventory and "active" not in inventory, "ambiguous legacy capture")
    verify_trivy(rust, image)
    calculated["image_id"] = image_id
    calculated["sha256"] = {name: hashlib.sha256(files[name]).hexdigest() for name in REPORTS}
    # Compare JSON types too. Python otherwise treats true and 1 as equal.
    result = decode(files["result.json"])
    require(json.dumps(calculated, sort_keys=True) == json.dumps(result, sort_keys=True),
            "recorded result does not match the scan")
    require(calculated["passed"], "production blocked by HIGH or CRITICAL findings")
    return calculated


def snapshot(evidence):
    files = {}
    remaining = REPORT_LIMIT
    for name in (*REPORTS, "result.json"):
        data = read_evidence(evidence / name, remaining)
        files[name] = data
        remaining -= len(data)
    return files


def replay(evidence, image_id, *, live):
    return replay_snapshot(snapshot(evidence), image_id, live=live)


def scanner_container(archive, volume):
    # docker save -o belongs to the invoking user. A root process without
    # DAC_OVERRIDE cannot read a different user's private archive.
    args = ["run", "--rm", *NO_PRIVILEGES, "--env", "HOME=/tmp",
            "--env", f"TRIVY_CACHE_DIR={CACHE}"]
    if os.name == "nt":
        mount = f"type=volume,source={volume()},target={CACHE}"
    else:
        uid, gid = os.geteuid(), os.getegid()
        directory, saved = archive.parent.lstat(), archive.lstat()
        require(stat.S_ISDIR(directory.st_mode) and directory.st_uid == uid
                and stat.S_IMODE(directory.st_mode) == 0o700, "private scan directory required")
        require(stat.S_ISREG(saved.st_mode) and saved.st_uid == uid and saved.st_nlink == 1
                and saved.st_mode & stat.S_IRUSR, "invalid archive owner or mode")
        archive.chmod(0o400)
        cache = archive.parent / "scan-cache"
        cache.mkdir(mode=0o700)
        require(stat.S_IMODE(archive.stat().st_mode) == 0o400
                and stat.S_IMODE(cache.stat().st_mode) == 0o700, "private scanner inputs required")
        args.extend(["--user", f"{uid}:{gid}"])
        mount = f"type=bind,source={cache},target={CACHE}"
    return [*args, "--mount", mount]


def run(image_id, evidence):
    require(bool(DIGEST.fullmatch(image_id)), "pass the immutable local image ID")
    with tempfile.TemporaryDirectory(prefix="apollo-auditor-") as work:
        auditor = prepare_auditor(Path(work))
    evidence.mkdir(parents=True, mode=0o700, exist_ok=False)
    [inspect] = decode(docker("image", "inspect", image_id))
    require(inspect["Id"] == image_id and inspect["Os"] == "linux"
            and inspect["Architecture"] in ("amd64", "arm64"), "unsupported worker")
    with ExitStack() as stack:
        def volume():
            name = "apollo-scan-" + uuid.uuid4().hex
            created = docker("volume", "create", name).decode().strip()
            require(created == name, "unexpected volume")
            stack.callback(docker, "volume", "rm", name)
            return name

        xdo_volume = volume()
        temp = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="apollo-image-")))
        # Docker populates an empty volume on create. Never execute worker code
        # while collecting its installed inventory or supplementary rootfs.
        cid = docker("create", "--network=none", "--read-only", *NO_PRIVILEGES,
                     "--mount", f"type=volume,source={xdo_volume},target=/opt/apollo-xdo",
                     image_id, "/bin/false").decode().strip()
        require(bool(re.fullmatch(r"[a-f0-9]{64}", cid)), "unexpected container")
        stack.callback(docker, "container", "rm", "-v", cid)
        installed = temp / "installed"
        docker("cp", cid + ":/lib/apk/db/installed", str(installed))
        installed_bytes = read_evidence(installed, REPORT_LIMIT)
        apk = parse_apk(installed_bytes)
        archive = temp / "worker.tar"
        docker("image", "save", "-o", str(archive), image_id, timeout=1800)
        container = scanner_container(archive, volume)
        config, files = read_config(archive, inspect)
        verify_files(files, inspect["Architecture"])
        docker(*container, TRIVY, "image", "--download-db-only", "--no-progress", timeout=600)
        isolated = [*container, "--network=none"]

        def database():
            metadata = decode(docker(*isolated, "--entrypoint", "/bin/cat", TRIVY,
                                     CACHE + "/db/metadata.json"))
            verify_db(metadata, datetime.now(timezone.utc))
            return metadata

        initial_db = database()
        version = docker(*isolated, TRIVY, "--version").decode().strip()
        inventory = {
            "layers": inspect["RootFS"]["Layers"], "installed": installed_bytes.decode("utf-8"),
            "native": files,
        }
        write_json(evidence / "source.json", {
            "scanner": TRIVY, "version": version, "database": initial_db,
            "worker_tools": inspect["Config"]["Labels"][TOOLS_LABEL],
            "image_id": image_id, "config": config, "architecture": inspect["Architecture"],
            "archive_sha256": sha256(archive), "apk_sha256": hashlib.sha256(installed_bytes).hexdigest(),
        })
        # Avoid a second archive on disk in CI. On Docker Desktop a sequential
        # copy avoids repeated random reads across the Windows/Linux mount.
        scanner = [TRIVY, "image", *SCAN, "--input", "/input"]
        if os.name == "nt":
            scanner = ["--entrypoint", "/bin/sh", TRIVY, "-ec",
                       'cp /input /tmp/worker.tar; exec trivy image "$@" --input /tmp/worker.tar',
                       "scan", *SCAN]
        native = docker(*isolated, "--mount", f"type=bind,source={archive},target=/input,readonly",
                        *scanner, timeout=1800)
        with (evidence / "image.json").open("xb") as report:
            require(report.write(native) == len(native), "short image report")
        xdo = docker(*isolated, "--mount", f"type=volume,source={xdo_volume},target=/xdo,readonly",
                     TRIVY, "rootfs", *SCAN, "/xdo", timeout=1800)
        with (evidence / "xdo.json").open("xb") as report:
            require(report.write(xdo) == len(xdo), "short XDo report")
        require(database() == initial_db, "database changed during scan")
        image = decode(native)
        result = verify_reports(image, decode(xdo), config, inspect["RootFS"]["Layers"],
                                apk, inspect["Architecture"])
        rust = inspect_rust_tools(docker, cid, temp, inspect["Architecture"], auditor)
        rust["image_id"] = image_id
        rust["config"] = config
        write_json(evidence / "rust.json", rust)
        result["rust"] = verified_counts(rust, decode(read_evidence(evidence / "source.json", REPORT_LIMIT)))
        verify_trivy(rust, image)
        inventory["active"] = installed_hashes(docker, cid, temp, inspect["Architecture"], rust)
        result["native"] = verify_native(inventory, rust, inspect["Architecture"])
        write_json(evidence / "inventory.json", inventory)
        result["image_id"] = image_id
        result["sha256"] = {name: sha256(evidence / name) for name in REPORTS}
    write_json(evidence / "result.json", result)
    print(json.dumps(result, sort_keys=True))
    checked = replay(evidence, image_id, live=True)
    require(json.dumps(checked, sort_keys=True) == json.dumps(result, sort_keys=True),
            "scan changed during readback")
    return checked


def ci_target():
    from worker_node_acceptance import worker_image_id

    name = os.environ["APOLLO_OFFICE_CONTAINER"]
    require(re.fullmatch(r"apollo-ci-[0-9]+-[0-9]+", name)
            and os.environ["APOLLO_OFFICE_CI_DOCKER_PREFLIGHT"] == name
            and os.environ["DOCKER_HOST"] == "unix:///var/run/docker.sock",
            "Docker CI preflight required")
    return worker_image_id(name), Path(os.environ["RUNNER_TEMP"]) / "worker-trivy"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--replay", action="store_true",
                        help="check the captured scan at its original time, without contacting Docker")
    parser.add_argument("image_id", nargs="?")
    parser.add_argument("evidence", nargs="?", type=Path)
    options = parser.parse_args()
    if options.replay:
        if options.image_id is None or options.evidence is None:
            parser.error("replay requires an expected image ID and the captured directory")
        result = replay(options.evidence, options.image_id, live=False)
        print(json.dumps({"historical_scan": result}, sort_keys=True))
    elif options.image_id is None:
        run(*ci_target())
    elif options.evidence is None:
        parser.error("provide both an immutable image ID and a new evidence directory")
    else:
        run(options.image_id, options.evidence)
