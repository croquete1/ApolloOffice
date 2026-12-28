"""Exercise the image gate with real report parsers and local transport fixtures."""
from contextlib import redirect_stdout
from datetime import datetime, timedelta, timezone
from email.utils import format_datetime
import hashlib
from io import BytesIO, StringIO
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import test_worker_security_gate as fixture
from test_worker_advisories import CVE, CVE_URL, affected, score
import worker_advisories as advisories
import worker_release_gate as release
import worker_security_gate as scan


class WorkerRelease(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.image = "sha256:" + "d" * 64

    def scanner(self, image_id, folder):
        test = fixture.SecurityGateTests()
        test.setUp()
        expected, files = test.snapshot()
        self.assertEqual(image_id, expected)
        source = json.loads(files["source.json"])
        source["database"]["DownloadedAt"] = json.loads(files["rust.json"])["checked_at"]
        image = json.loads(files["image.json"])
        for pkg in image["Results"][0]["Packages"]:
            pkg["ID"] = pkg["Name"] + "@" + pkg["Version"]
        result = json.loads(files["result.json"])
        for name, value in (("image.json", image), ("source.json", source)):
            files[name] = json.dumps(value).encode()
            result["sha256"][name] = hashlib.sha256(files[name]).hexdigest()
        files["result.json"] = json.dumps(result).encode()
        folder.mkdir()
        for name, data in files.items():
            (folder / name).write_bytes(data)
        return scan.replay(folder, expected, live=True)

    @staticmethod
    def response(url, content):
        reply = BytesIO(content)
        reply.headers = {"Content-Length": str(len(content)),
                         "Last-Modified": format_datetime(datetime.now(timezone.utc), usegmt=True)}
        reply.status = 200
        reply.geturl = lambda: url
        return reply

    def capture(self, folder, rating, alias=True):
        stream = BytesIO()
        with ZipFile(stream, "w") as archive:
            archive.writestr("a.json", json.dumps({
                "id": "a", "affected": [affected()], "aliases": [CVE] if alias else []}))

        def fetch(url, timeout):
            if url == advisories.WOLFI:
                self.assertEqual(timeout, 90)
                return self.response(url, stream.getvalue())
            self.assertEqual((url, timeout), (CVE_URL, 30))
            return self.response(url, json.dumps({
                "cveMetadata": {"cveId": CVE, "state": "PUBLISHED"},
                "containers": {"cna": score(rating) if rating is not None else {}},
            }).encode())

        with (patch.object(release, "run", side_effect=self.scanner) as scanner,
              patch.object(advisories, "open_advisory", side_effect=fetch) as read,
              redirect_stdout(StringIO())):
            ok = release.check(self.image, folder)
            scanner.assert_called_once_with(self.image, folder)
            self.assertEqual(read.call_count, 2 if alias else 1)
        result = json.loads((folder / "worker-security.json").read_bytes())
        self.assertIs(result["worker_security_passed"], ok)
        self.assertIs(result["production_authorized"], False)
        self.assertEqual(result["format"], "apollo-office.worker-security/v1")
        self.assertEqual(result["repository"], "croquete1/ApolloOffice")
        self.assertEqual(result["layers"], json.loads((folder / "inventory.json").read_bytes())["layers"])
        self.assertEqual(set(result["rust"]), {"cargo", "fnm", "pnpm"})
        self.assertLessEqual(result["rustsec_updated"], result["checked_at"])
        self.assertLessEqual(result["osv_modified"], result["checked_at"])
        self.assertLessEqual(result["trivy_updated"], result["checked_at"])
        self.assertLess(result["checked_at"], result["trivy_next"])
        return result

    def test_trivy_clean_cannot_clear_independent_blockers(self):
        for i, rating in enumerate([6.9, 7, 9.5, None]):
            with self.subTest(rating=rating):
                result = self.capture(self.root / str(i), rating)
                self.assertEqual(result["trivy"]["HIGH"], 0)
                self.assertEqual(result["trivy"]["CRITICAL"], 0)
                self.assertIs(result["worker_security_passed"], rating == 6.9)
                self.assertEqual(result["review_required"], [] if rating == 6.9 else [CVE])
        no_id = self.capture(self.root / "no-id", None, alias=False)
        self.assertIs(no_id["worker_security_passed"], False)
        self.assertEqual(no_id["unclassified"], ["a"])

    def test_rejects_reuse_substitution_and_expiry(self):
        folder = self.root / "review"
        started = datetime.now(timezone.utc)
        self.capture(folder, 8)
        independent = folder / "independent.json"
        report = json.loads(independent.read_bytes())
        observed = scan.replay(folder, self.image, live=True)
        for key, value in (("capture", "offline"), ("image_id", "sha256:" + "a" * 64),
                           ("rust_verified", 1), ("review_required", []), ("cves", {}),
                           ("osv_last_modified", (started - timedelta(days=2)).isoformat()),
                           ("generated_at", (started + timedelta(days=1)).isoformat())):
            changed = {**report, key: value}
            independent.write_text(json.dumps(changed), encoding="utf-8")
            with self.subTest(key=key), self.assertRaises(ValueError):
                release.readback(folder, self.image, started, observed, changed)
        with self.assertRaisesRegex(ValueError, "independent report changed"):
            release.readback(folder, self.image, started, observed, report)
        independent.write_text(json.dumps(report), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "stale"):
            release.readback(folder, self.image, datetime.now(timezone.utc), observed, report)
        with self.assertRaisesRegex(ValueError, "worker scan changed"):
            release.readback(folder, self.image, started, {**observed, "passed": 1}, report)
        for filename in ("wolfi.zip", "cves/" + CVE + ".json", "result.json"):
            file = folder / filename
            raw = file.read_bytes()
            file.write_bytes(raw + b" ")
            with self.subTest(filename=filename), self.assertRaises(ValueError):
                release.readback(folder, self.image, started, observed, report)
            file.write_bytes(raw)

    def test_scan_failure_prevents_network_review_and_verdict(self):
        with patch.object(release, "run", side_effect=ValueError("incomplete")), \
                patch.object(release, "review_live") as second:
            with self.assertRaisesRegex(ValueError, "incomplete"):
                release.check(self.image, self.root)
            second.assert_not_called()
        self.assertFalse((self.root / "worker-security.json").exists())
