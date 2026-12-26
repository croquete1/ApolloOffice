"""Independent checks for the advisory inventory and its failure modes."""
from datetime import datetime, timedelta, timezone
from email.utils import format_datetime
from io import BytesIO
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import worker_advisories as advisories


CVE = "CVE-2026-1234"


def affected(arch="x86_64", ecosystem="Wolfi", events=None):
    pkg = {"name": "expat", "ecosystem": ecosystem, "purl": "pkg:apk/wolfi/expat?arch=" + arch}
    return {"package": pkg, "ranges": [{"events": events or [{"introduced": "0"}]}]}


def score(value):
    return {"metrics": [{"cvssV3_1": {"baseScore": value}}]}


class WorkerAdvisories(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.archive = self.root / "wolfi.zip"
        self.packages = [{"Name": "libexpat1", "SrcName": "expat", "ID": "libexpat1@1"}]

    def test_require_complete_fresh_download(self):
        now = datetime.now(timezone.utc)
        for days, length, url, status in (
                (0, 3, advisories.WOLFI, 200), (2, 3, advisories.WOLFI, 200),
                (-1, 3, advisories.WOLFI, 200), (0, 2, advisories.WOLFI, 200),
                (0, 4, advisories.WOLFI, 200), (0, 3, "other", 200), (0, 3, advisories.WOLFI, 206)):
            with self.subTest(days=days, length=length, url=url, status=status):
                self.archive.unlink(missing_ok=True)
                reply = BytesIO(b"zip")
                reply.headers = {"Last-Modified": format_datetime(now - timedelta(days=days)),
                                 "Content-Length": str(length)}
                reply.geturl = lambda: url
                reply.status = status
                with patch("worker_advisories.build_opener") as opener:
                    opener.return_value.open.return_value = reply
                    if (days, length, url, status) == (0, 3, advisories.WOLFI, 200):
                        advisories.download_archive(self.archive)
                        self.assertEqual(self.archive.read_bytes(), b"zip")
                    else:
                        with self.assertRaises(ValueError):
                            advisories.download_archive(self.archive)

    def test_open_ranges_include_missing_and_reintroduced(self):
        closed = [{"introduced": "0"}, {"fixed": "1"}]
        for events, open_range in [(closed, False), ([], True), ([closed[1]], True),
                                   (closed + [{"introduced": "2"}], True),
                                   ([{"introduced": "0"}, {"last_affected": "1"}], True)]:
            self.assertEqual(advisories.has_open_range({"events": events}), open_range)
        for events in [[{"introduced": "1", "fixed": "2"}], [{"fixed": True}], [None]]:
            with self.assertRaises(ValueError):
                advisories.has_open_range({"events": events})
        item = affected(events=closed)
        self.assertFalse(advisories.relevant(item, {"expat"}, "x86_64"))
        item["ranges"].append({"events": [{"introduced": "2"}]})
        self.assertTrue(advisories.relevant(item, {"expat"}, "x86_64"))
        del item["ranges"]
        self.assertTrue(advisories.relevant(item, {"expat"}, "x86_64"))

    def test_architecture_and_source_match(self):
        with ZipFile(self.archive, "w") as archive:
            for index, item in enumerate([affected(), affected("aarch64"), affected("noarch"),
                                          affected(ecosystem="Chainguard")]):
                key = "test-" + str(index)
                archive.writestr(key + ".json", json.dumps({
                    "id": key, "affected": [item], "aliases": [CVE], "upstream": [CVE]}))
        count, rows = advisories.collect(self.archive, self.packages, "x86_64")
        self.assertEqual(count, 4)
        self.assertEqual([r["advisory"] for r in rows], ["test-0", "test-2"])
        self.assertEqual(rows[0]["cves"], [CVE])
        self.assertEqual(rows[0]["installed"], ["libexpat1@1"])
        for arch in ("", "nonsense", "aarch64&arch=x86_64"):
            with self.assertRaises(ValueError):
                advisories.relevant(affected(arch), {"expat"}, "x86_64")

    def test_reject_incomplete_or_unrecognized_archive(self):
        for key, item in (("bad", affected()), ("valid", affected(ecosystem="Chainguard"))):
            with ZipFile(self.archive, "w") as archive:
                archive.writestr("valid.json", json.dumps({"id": key, "affected": [item]}))
            with self.assertRaises(ValueError):
                advisories.collect(self.archive, self.packages, "x86_64")
        with patch.object(advisories, "RECORD_LIMIT", 4), self.assertRaisesRegex(ValueError, "size"):
            advisories.collect(self.archive, self.packages, "x86_64")

    def test_cve_identity_maximum_score_and_unavailable_data(self):
        def read(value, key=CVE, state="PUBLISHED"):
            body = {"cveMetadata": {"cveId": key, "state": state},
                    "containers": {"cna": score(5.1), "adp": [score(value)]}}
            (self.root / (CVE + ".json")).write_text(json.dumps(body), encoding="utf-8")
            return advisories.read_cve(self.root, CVE, True)["max_base_score"]

        with patch("worker_advisories.build_opener") as opener:
            with self.assertRaises(ValueError):
                advisories.read_cve(self.root, CVE, True)
            self.assertEqual(read(7.5), 7.5)
            self.assertEqual(read(1), 5.1)
            for args in ((True,), ("8.0",), (10.01,), (-1,), (7, "other"), (7, CVE, "REJECTED")):
                with self.assertRaises(ValueError):
                    read(*args)
            opener.assert_not_called()


if __name__ == "__main__":
    unittest.main()
