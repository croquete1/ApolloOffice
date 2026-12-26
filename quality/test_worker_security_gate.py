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
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import worker_security_gate as gate


class PrivateScanner(unittest.TestCase):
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

    def test_no_duplicate_keys_or_incomplete_apk_records(self):
        for data in ('{"Results":[],"Results":[]}', '{"x":NaN}'):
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
            layer = b"contents"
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
                config = add({"architecture": "amd64", "os": "linux",
                              "rootfs": {"diff_ids": self.layers}})
                manifest = add({"config": {"digest": config}})
                index = add({"manifests": [{"platform": {"os": "linux", "architecture": "amd64"},
                                            "digest": manifest}]})
                add([{"Config": "blobs/sha256/" + config[7:], "Layers": ["layer.tar"]}],
                    "manifest.json")
            inspect = {"Os": "linux", "Architecture": "amd64", "RootFS": {"Layers": self.layers}}
            for identity in (config, manifest, index):
                self.assertEqual(gate.read_config(archive, {**inspect, "Id": identity}), config)
            for change in ({"Architecture": "arm64"}, {"RootFS": {"Layers": [config]}}):
                with self.assertRaises(ValueError):
                    gate.read_config(archive, {**inspect, "Id": config, **change})
            archive.write_bytes(archive.read_bytes().replace(layer, b"tampered", 1))
            with self.assertRaisesRegex(ValueError, "layer contents"):
                gate.read_config(archive, {**inspect, "Id": config})

    def test_hashes_the_decompressed_payload(self):
        raw = BytesIO()
        with tarfile.open(fileobj=raw, mode="w") as tar:
            info = tarfile.TarInfo("blob")
            packed = gzip.compress(b"contents")
            info.size = len(packed)
            tar.addfile(info, BytesIO(packed))
        raw.seek(0)
        with tarfile.open(fileobj=raw) as tar:
            for content in (b"contents", packed):
                digest = "sha256:" + hashlib.sha256(content).hexdigest()
                args = (tar, {"blob": tar.getmember("blob")}, ["blob"], [digest])
                if content == packed:
                    with self.assertRaisesRegex(ValueError, "layer contents"):
                        gate.verify_layers(*args)
                else:
                    gate.verify_layers(*args)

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
