"""Independent failure cases for the production worker security gate."""
import copy
from datetime import datetime, timedelta, timezone
from io import BytesIO
import gzip
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import worker_security_gate as gate
from test_worker_native import COUNTS as NATIVE_COUNTS, layer_bytes, sample_native
from test_worker_rust_binaries import EXPECTED_COUNTS, evidence as rust_evidence, trivy_tools


class PrivateScanner(unittest.TestCase):
    def test_same_version_without_binary_support_stops_before_capture(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / ("cargo-audit.exe" if os.name == "nt" else "cargo-audit")
            path.write_bytes(b"version alone cannot confirm support")
            folder = Path(work) / "evidence"
            with (patch("worker_rust_binaries.shutil.which", return_value=str(path)),
                  patch("worker_rust_binaries.subprocess.run") as run,
                  patch.object(gate, "docker", side_effect=AssertionError("premature Docker call")) as docker):
                run.side_effect = [
                    subprocess.CompletedProcess([], 0, stdout=b"cargo-audit 0.23.0\n"),
                    subprocess.CompletedProcess([], 2, stdout=b""),
                ]
                with self.assertRaisesRegex(ValueError, "binary-scanning"):
                    gate.run("sha256:" + "a" * 64, folder)
                self.assertEqual([call.args[0] for call in run.call_args_list], [
                    [path.resolve(), "--version"],
                    [path.resolve(), "audit", "--deny", "warnings", "--format", "json", "bin", "--help"],
                ])
                docker.assert_not_called()
                self.assertFalse(folder.exists())

    def test_scanner_keeps_owner_and_private_archive(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "worker.tar"
            path.write_bytes(b"private")
            args = gate.scanner_container(path, lambda: "fresh-test-cache")
            self.assertIn("--cap-drop=ALL", args)
            self.assertIn("--security-opt=no-new-privileges", args)
            self.assertIn("TRIVY_CACHE_DIR=/cache", args)
            self.assertNotIn("--privileged", args)
            self.assertFalse(any(value.startswith("--cap-add") for value in args))
            if os.name == "nt":
                self.assertIn("type=volume,source=fresh-test-cache,target=/cache", args)
            else:
                self.assertEqual(args[args.index("--user") + 1], f"{os.geteuid()}:{os.getegid()}")
                cache = path.parent / "scan-cache"
                self.assertIn(f"type=bind,source={cache},target=/cache", args)
                self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o400)
                self.assertEqual(stat.S_IMODE(cache.stat().st_mode), 0o700)
                self.assertEqual(path.read_bytes(), b"private")

    def test_refuse_another_uid_or_shared_file_before_chmod(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "worker.tar"
            path.write_bytes(b"private")
            original = path.stat()
            with (patch.object(gate.os, "name", "posix"),
                  patch.object(gate.os, "geteuid", create=True, return_value=original.st_uid + 1),
                  patch.object(gate.os, "getegid", create=True, return_value=original.st_gid)):
                with self.assertRaises(ValueError):
                    gate.scanner_container(path, lambda: self.fail("unexpected volume"))
            self.assertEqual(original.st_mode, path.stat().st_mode)
            if os.name != "nt":
                (path.parent / "another").hardlink_to(path)
                with self.assertRaises(ValueError):
                    gate.scanner_container(path, lambda: self.fail("unexpected volume"))
                self.assertEqual(original.st_mode, path.stat().st_mode)


def package(name, version="1", origin=None):
    return {"Name": name, "Version": version, "SrcName": origin or name, "Arch": "amd64"}


def report(family, version, packages):
    return {
        "SchemaVersion": 2, "Trivy": {"Version": gate.TRIVY_VERSION},
        "ArtifactType": "filesystem",
        "Metadata": {"OS": {"Family": family, "Name": version}},
        "Results": [{"Type": family, "Class": "os-pkgs", "Packages": packages}],
    }


class SecurityGateTests(unittest.TestCase):
    def setUp(self):
        self.config = "sha256:" + "a" * 64
        self.layers = ["sha256:" + "b" * 64]
        packages = [package(name, origin="expat" if name == "libexpat1" else name)
                    for name in sorted(gate.REQUIRED_OS)]
        raw = "".join(f"P:{pkg['Name']}\no:{pkg['SrcName']}\nV:1\n\n" for pkg in packages)
        self.installed = raw
        self.apk = gate.parse_apk(raw.encode())
        self.native = report("wolfi", "20230201", packages)
        self.native["ArtifactType"] = "container_image"
        self.native["Metadata"].update(ImageID=self.config, DiffIDs=self.layers.copy(),
                                       ImageConfig={"architecture": "amd64"})
        self.native["Results"].append({"Type": "node-pkg", "Class": "lang-pkgs",
                                       "Packages": [package(n) for n in sorted(gate.REQUIRED_NODE)]})
        targets = ["bin/go", "bin/gofmt"] + ["pkg/tool/linux_amd64/" + tool
                                             for tool in sorted(gate.GO_TOOLS)]
        for target in targets:
            self.native["Results"].append({"Type": "gobinary", "Class": "lang-pkgs",
                                           "Target": "usr/local/go/" + target,
                                           "Packages": [package("stdlib", "v1.27.5")]})
        self.xdo = report("debian", "13.8", [package(name, origin="xdotool")
                                             for name in sorted(gate.XDO)])

    def verify(self):
        return gate.verify_reports(self.native, self.xdo, self.config, self.layers,
                                   self.apk, "amd64")

    def snapshot(self):
        image_id = "sha256:" + "d" * 64
        rust = {**rust_evidence(), "config": self.config, "image_id": image_id}
        now = datetime.fromisoformat(rust["checked_at"])
        source = {
            "image_id": image_id, "config": self.config, "architecture": "amd64",
            "worker_tools": "2026.12.27.2",
            "scanner": gate.TRIVY, "version": "Version: " + gate.TRIVY_VERSION,
            "database": {"Version": 2, "UpdatedAt": (now - timedelta(hours=2)).isoformat(),
                         "DownloadedAt": (now - timedelta(hours=1)).isoformat(),
                         "NextUpdate": (now + timedelta(hours=10)).isoformat()},
            "archive_sha256": "c" * 64,
            "apk_sha256": hashlib.sha256(self.installed.encode()).hexdigest(),
        }
        native = copy.deepcopy(self.native)
        native["Results"].extend(trivy_tools())
        data = {"source.json": source, "rust.json": rust, "image.json": native,
                "inventory.json": {"layers": self.layers, "installed": self.installed,
                                   **sample_native(rust)},
                "xdo.json": self.xdo}
        files = {name: json.dumps(value).encode() for name, value in data.items()}
        scan = {**self.verify(), "image_id": image_id, "rust": dict(EXPECTED_COUNTS),
                "native": dict(NATIVE_COUNTS),
                "sha256": {name: hashlib.sha256(value).hexdigest() for name, value in files.items()}}
        files["result.json"] = json.dumps(scan).encode()
        return image_id, files

    def test_replay_checks_typed_verdict_and_independently_recorded_inventory(self):
        image_id, files = self.snapshot()
        self.assertTrue(gate.replay_snapshot(files, image_id, live=True)["passed"])
        with self.assertRaises(ValueError):
            gate.replay_snapshot(files, self.config, live=False)
        for field in ("passed", "wolfi", "rust", "native", "sha256"):
            result = json.loads(files["result.json"])
            result[field] = 1
            with self.assertRaisesRegex(ValueError, "recorded result"):
                gate.replay_snapshot({**files, "result.json": json.dumps(result).encode()},
                                     image_id, live=False)
        with self.assertRaises(ValueError):
            gate.replay_snapshot({**files, "xdo.json": files["xdo.json"] + b" "}, image_id, live=True)
        for name, key, wrong in (
                ("inventory.json", "installed", self.installed.replace("V:1", "V:2")),
                ("inventory.json", "layers", [image_id]),
                ("inventory.json", "native", {}),
                ("inventory.json", "active", {}),
                ("source.json", "worker_tools", "2026.12.26.2"),
                ("source.json", "archive_sha256", "invalid"),
                ("source.json", "scanner", "trivy:latest"),
                ("source.json", "version", "Version: 0.1.0"),
                ("rust.json", "image_id", self.config)):
            changed = files.copy()
            payload = json.loads(files[name])
            payload[key] = wrong
            changed[name] = json.dumps(payload).encode()
            result = json.loads(files["result.json"])
            result["sha256"][name] = hashlib.sha256(changed[name]).hexdigest()
            changed["result.json"] = json.dumps(result).encode()
            with self.subTest(name=name, key=key), self.assertRaises(ValueError):
                gate.replay_snapshot(changed, image_id, live=True)

    def test_replay_requires_bounded_single_files(self):
        image_id, files = self.snapshot()
        with tempfile.TemporaryDirectory() as work:
            path = Path(work)
            for name, data in files.items():
                (path / name).write_bytes(data)
            self.assertTrue(gate.replay(path, image_id, live=False)["passed"])
            with patch.object(gate, "REPORT_LIMIT", sum(map(len, files.values())) - 1), \
                    self.assertRaisesRegex(ValueError, "bounded"):
                gate.replay(path, image_id, live=False)
            (path / "hardlink").hardlink_to(path / "source.json")
            with self.assertRaisesRegex(ValueError, "bounded"):
                gate.replay(path, image_id, live=False)

    def test_exact_snapshot_and_all_severities_counted_including_duplicates(self):
        self.assertTrue(self.verify()["passed"])
        self.assertEqual(self.verify()["go"], 10)
        for report_data, index, severity in ((self.native, 0, "LOW"), (self.native, 1, "MEDIUM"),
                                             (self.xdo, 0, "HIGH"), (self.native, -1, "CRITICAL")):
            findings = [{"VulnerabilityID": "fixture", "Severity": severity}] * 2
            report_data["Results"][index]["Vulnerabilities"] = findings
            self.assertEqual(self.verify()["passed"], severity in {"MEDIUM", "LOW"})
        self.assertEqual(self.verify()["findings"], {s: 2 for s in gate.SEVERITIES})

    def test_reject_incomplete_or_reassigned_inventories(self):
        for kind in ("os", "node", "go", "xdo", "image", "layers", "arch", "source", "version",
                     "eol", "os_type", "os_duplicate", "database", "opaque", "severity", "xdo_arch"):
            with self.subTest(kind=kind):
                self.setUp()
                rows = self.native["Results"]
                deb = self.xdo["Results"][0]
                if kind in {"os", "node"}:
                    rows[int(kind == "node")]["Packages"].pop()
                elif kind == "go":
                    rows.pop()
                elif kind == "xdo":
                    deb["Packages"].pop()
                elif kind == "image":
                    self.native["Metadata"]["ImageID"] = "different"
                elif kind == "layers":
                    self.native["Metadata"]["DiffIDs"].append(self.config)
                elif kind == "arch":
                    self.native["Metadata"]["ImageConfig"]["architecture"] = "arm64"
                elif kind == "source":
                    rows[0]["Packages"][0]["SrcName"] = "different"
                elif kind == "version":
                    self.xdo["Trivy"]["Version"] = "unverified"
                elif kind == "eol":
                    self.xdo["Metadata"]["OS"]["EOSL"] = True
                elif kind == "os_type":
                    self.native["Metadata"]["OS"]["Family"] = "unknown"
                elif kind == "os_duplicate":
                    rows.append(copy.deepcopy(rows[0]))
                elif kind == "database":
                    self.apk["extra", "1", "extra"] = 1
                elif kind == "opaque":
                    rows[0]["Vulnerabilities"] = None
                elif kind == "severity":
                    deb["Vulnerabilities"] = [{"VulnerabilityID": "fixture", "Severity": "UNKNOWN"}]
                elif kind == "xdo_arch":
                    deb["Packages"][0]["Arch"] = "arm64"
                with self.assertRaises(ValueError):
                    self.verify()

    def test_identical_replacement_between_stat_and_open_cannot_supply_a_report(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "one.json"
            second = Path(work) / "two.json"
            for entry in (path, second):
                entry.write_bytes(b"{}")
            original = os.open

            def replace_before_open(requested, flags):
                self.assertEqual(requested, path)
                second.replace(path)
                return original(requested, flags)

            with patch("worker_evidence.os.open", side_effect=replace_before_open):
                with self.assertRaisesRegex(ValueError, "changed before read"):
                    gate.read_evidence(path, 2)
            self.assertEqual(gate.read_evidence(path, 2), b"{}")
            with self.assertRaisesRegex(ValueError, "bounded"):
                gate.read_evidence(path, 1)

    def test_no_duplicate_keys_or_incomplete_apk_records(self):
        for data in ('{"Results":[],"Results":[]}', '{"x":NaN}', '{"x":1e999}', '{"x":-1e999}'):
            with self.assertRaises(ValueError):
                gate.decode(data)
        record = b"P:x\nV:1\no:x\n"
        for raw in (b"", b"P:x\nV:1", record + b"V:2", record + b"\n" + record):
            with self.assertRaises(ValueError):
                gate.parse_apk(raw)

    def test_database_must_be_fresh_and_ordered(self):
        now = datetime(2026, 12, 26, 10, tzinfo=timezone.utc)
        valid = {"Version": 2, "UpdatedAt": (now - timedelta(hours=5)).isoformat(),
                 "DownloadedAt": now.isoformat(), "NextUpdate": (now + timedelta(hours=1)).isoformat()}
        gate.verify_db(valid, now)
        for key, offset in (("UpdatedAt", 1), ("UpdatedAt", -25), ("DownloadedAt", -6),
                            ("DownloadedAt", 1), ("NextUpdate", 0), ("NextUpdate", -1)):
            with self.subTest(key=key, offset=offset), self.assertRaises(ValueError):
                gate.verify_db({**valid, key: (now + timedelta(hours=offset)).isoformat()}, now)

    def test_config_anchored_to_inspected_id_and_exact_layer_order(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive = Path(tmp) / "worker.tar"
            layer = layer_bytes([("sample", b"contents")])
            self.layers = ["sha256:" + hashlib.sha256(layer).hexdigest()]
            with tarfile.open(archive, "w") as tar:
                def add(data, name=None):
                    raw = json.dumps(data).encode()
                    digest = hashlib.sha256(raw).hexdigest()
                    info = tarfile.TarInfo(name or "blobs/sha256/" + digest)
                    info.size = len(raw)
                    tar.addfile(info, BytesIO(raw))
                    return "sha256:" + digest

                info = tarfile.TarInfo("layer.tar")
                info.size = len(layer)
                tar.addfile(info, BytesIO(layer))
                labels = {"Labels": {"io.apollo-office.worker-tools": "2026.12.27.2"},
                          "User": "65532:65532"}
                config = add({"architecture": "amd64", "os": "linux", "config": labels,
                              "rootfs": {"diff_ids": self.layers}})
                manifest = add({"config": {"digest": config}})
                index = add({"manifests": [{"platform": {"os": "linux", "architecture": "amd64"},
                                            "digest": manifest}]})
                add([{"Config": "blobs/sha256/" + config[7:], "Layers": ["layer.tar"]}],
                    "manifest.json")
            inspect = {"Os": "linux", "Architecture": "amd64", "RootFS": {"Layers": self.layers},
                       "Config": labels}
            for identity in (config, manifest, index):
                self.assertEqual(gate.read_config(archive, {**inspect, "Id": identity}), (config, {}))
            for change in ({"Architecture": "arm64"}, {"RootFS": {"Layers": [config]}},
                           {"Config": {"Labels": {}}},
                           {"Config": {**labels, "User": "0"}},
                           {"Config": {"Labels": {gate.TOOLS_LABEL: "2026.12.26.2"}}}):
                with self.assertRaises(ValueError):
                    gate.read_config(archive, {**inspect, "Id": config, **change})
            archive.write_bytes(archive.read_bytes().replace(b"contents", b"tampered", 1))
            with self.assertRaisesRegex(ValueError, "layer contents"):
                gate.read_config(archive, {**inspect, "Id": config})

    def test_hashes_the_decompressed_payload(self):
        raw = BytesIO()
        with tarfile.open(fileobj=raw, mode="w") as tar:
            info = tarfile.TarInfo("blob")
            data = layer_bytes([("sample", b"contents")])
            packed = gzip.compress(data)
            info.size = len(packed)
            tar.addfile(info, BytesIO(packed))
        raw.seek(0)
        with tarfile.open(fileobj=raw) as tar:
            for content in (data, packed):
                digest = "sha256:" + hashlib.sha256(content).hexdigest()
                args = (tar, {"blob": tar.getmember("blob")}, ["blob"], [digest])
                if content == packed:
                    with self.assertRaisesRegex(ValueError, "layer contents"):
                        gate.verify_layers(*args)
                else:
                    gate.verify_layers(*args)

    def test_workdir_requires_an_exact_empty_tar_in_both_metadata_and_bytes(self):
        data = layer_bytes([("sample", b"contents")])
        first = "sha256:" + hashlib.sha256(data).hexdigest()
        empty = "sha256:" + hashlib.sha256(bytes(1024)).hexdigest()
        for tail in (bytes(1024), bytes(1023), bytes(1025), b"X" + bytes(1023)):
            raw = BytesIO()
            with tarfile.open(fileobj=raw, mode="w") as tar:
                for name, body in (("fs", data), ("workdir", gzip.compress(tail))):
                    info = tarfile.TarInfo(name)
                    info.size = len(body)
                    tar.addfile(info, BytesIO(body))
            raw.seek(0)
            with tarfile.open(fileobj=raw) as tar:
                args = (tar, {m.name: m for m in tar}, ["fs", "workdir"])
                with self.assertRaises(ValueError):
                    gate.verify_layers(*args, [first, first])
                if tail == bytes(1024):
                    self.assertEqual(gate.verify_layers(*args, [first, empty]), {})
                else:
                    with self.assertRaisesRegex(ValueError, "WORKDIR"):
                        gate.verify_layers(*args, [first, empty])

    def test_digest_budget_is_shared_with_the_tar_reader(self):
        requests = []

        class Reader(BytesIO):
            def read(self, size=-1):
                requests.append(size)
                return super().read(size)

        stream = gate.LayerReader(Reader(b"abcde"))
        stream.remaining = 3
        self.assertEqual(stream.read(2), b"ab")
        for size in (-1, 0, 1024**2 + 1):
            with self.assertRaisesRegex(ValueError, "unbounded"):
                stream.read(size)
        with self.assertRaisesRegex(ValueError, "budget"):
            stream.read(1024)
        self.assertEqual(requests, [2, 2])
        with self.assertRaisesRegex(ValueError, "one verified layer"):
            gate.verify_layers(None, {}, ["one", "two"], ["first", "second"])

    @patch("worker_node_acceptance.worker_image_id")
    def test_ci_requires_preflight_on_matching_worker(self, image_id):
        name = "apollo-ci-123-4"
        env = {"DOCKER_HOST": "unix:///var/run/docker.sock", "RUNNER_TEMP": "/tmp",
               "APOLLO_OFFICE_CONTAINER": name, "APOLLO_OFFICE_CI_DOCKER_PREFLIGHT": name}
        with patch.dict("os.environ", {**env, "APOLLO_OFFICE_CI_DOCKER_PREFLIGHT": "old"}):
            with self.assertRaises(ValueError):
                gate.ci_target()
        image_id.assert_not_called()
        image_id.return_value = self.config
        with patch.dict("os.environ", env):
            self.assertEqual(gate.ci_target(), (self.config, Path("/tmp/worker-trivy")))
        image_id.assert_called_once_with(name)


if __name__ == "__main__":
    unittest.main()
