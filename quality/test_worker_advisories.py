"""Independent checks for the advisory inventory and its failure modes."""
from datetime import datetime, timedelta, timezone
from email.message import Message
from email.utils import format_datetime
from io import BytesIO
import json
from pathlib import Path
from ssl import SSLCertVerificationError
import tempfile
import unittest
from unittest.mock import call, patch
from urllib.error import HTTPError, URLError
from zipfile import ZipFile

import worker_advisories as advisories
from test_worker_rust_binaries import EXPECTED_COUNTS, SOURCE, evidence as rust_evidence, trivy_tools


CVE = "CVE-2026-1234"
CVE_URL = ("https://raw.githubusercontent.com/CVEProject/cvelistV5/main/"
           "cves/2026/1xxx/CVE-2026-1234.json")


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

    def reply(self, body=None, url=CVE_URL, headers=None):
        data = json.dumps({
            "cveMetadata": {"cveId": CVE, "state": "PUBLISHED"},
            "containers": {"cna": score(8.7)},
        }).encode() if body is None else body
        reply = BytesIO(data)
        reply.status = 200
        reply.geturl = lambda: url
        reply.headers = headers if headers is not None else {"Content-Length": str(len(data))}
        return reply

    @staticmethod
    def failure(status, url=CVE_URL, retry=None):
        headers = Message()
        if retry is not None:
            headers["Retry-After"] = retry
        return HTTPError(url, status, "unavailable", headers, BytesIO(b"untrusted response"))

    def test_online_request_never_uses_an_existing_cve_even_if_well_formed(self):
        stored = self.root / (CVE + ".json")
        previous = self.reply().read().replace(b"8.7", b"2.3")
        stored.write_bytes(previous)
        with patch("worker_advisories.open_advisory") as request:
            with self.assertRaisesRegex(ValueError, "existing CVE"):
                advisories.read_cve(self.root, CVE, False)
            self.assertEqual(advisories.read_cve(self.root, CVE, True)["max_base_score"], 2.3)
            request.assert_not_called()
        self.assertEqual(stored.read_bytes(), previous)

    def test_fresh_advisory_capture_binds_live_scan_before_and_after_download(self):
        result = self.root / "result.json"
        result.write_bytes(b"{}")
        records, output = self.root / "cves", self.root / "new.json"
        args = ("worker", self.root, self.archive, records, output)
        with (patch("worker_advisories.replay") as replay,
              patch("worker_advisories.download_archive") as download,
              patch("worker_advisories.review") as review):
            replay.side_effect = ValueError("stale")
            with self.assertRaisesRegex(ValueError, "stale"):
                advisories.review_live(*args)
            replay.assert_called_once_with(self.root, "worker", live=True)
            download.assert_not_called()
            replay.side_effect = None
            records.mkdir()
            with self.assertRaisesRegex(ValueError, "new"):
                advisories.review_live(*args)
            download.assert_not_called()
            records.rmdir()
            download.side_effect = lambda _: result.write_bytes(b'{"changed":true}')
            with self.assertRaisesRegex(ValueError, "scan changed"):
                advisories.review_live(*args)
            review.assert_not_called()
            download.side_effect = None
            download.return_value = "2026-12-26T12:00:00+00:00"
            advisories.review_live(*args)
            review.assert_called_once_with(*args[1:], offline=False,
                                           modified=download.return_value, expected_id="worker")
            self.assertEqual(replay.call_args, call(self.root, "worker", live=True))

    def test_gateway_outage_retries_only_the_same_read(self):
        failed = [self.failure(503), self.failure(502, retry="3")]
        with (patch("worker_advisories.build_opener") as opener, patch("time.sleep") as wait):
            request = opener.return_value.open
            request.side_effect = [*failed, self.reply()]
            row = advisories.read_cve(self.root, CVE, False)
            self.assertEqual(row["max_base_score"], 8.7)
            self.assertEqual(request.call_args_list, [call(CVE_URL, timeout=30)] * 3)
            self.assertEqual(wait.call_args_list, [call(1), call(3)])
            self.assertTrue(all(error.closed for error in failed))
            self.assertEqual(advisories.read_cve(self.root, CVE, True), row)
            self.assertEqual(request.call_count, 3)

    def test_retry_exhaustion_and_no_reclassification(self):
        for errors, waits in (
                ([self.failure(504) for _ in range(3)], [1, 2]),
                ([self.failure(429, retry="60")], []),
                ([self.failure(503, retry="1.5")], []),
                ([self.failure(503, retry="9" * 5000)], []),
                ([self.failure(502, url="other")], []),
                ([self.failure(403)], []), ([self.failure(301)], []),
                ([self.failure(404)], []),
                ([URLError(SSLCertVerificationError())], [])):
            with (self.subTest(error=type(errors[0]).__name__, waits=waits),
                  patch("worker_advisories.build_opener") as opener, patch("time.sleep") as wait):
                request = opener.return_value.open
                request.side_effect = [*errors, self.reply()]
                with self.assertRaises((ValueError, URLError)):
                    advisories.read_cve(self.root, CVE, False)
                self.assertEqual(request.call_count, len(errors))
                self.assertEqual(wait.call_args_list, [call(t) for t in waits])
                self.assertFalse((self.root / (CVE + ".json")).exists())

    def test_explicit_rate_limit_honours_bounded_retry_after(self):
        limited = self.failure(429, retry="12")
        with patch("worker_advisories.build_opener") as opener, patch("time.sleep") as wait:
            request = opener.return_value.open
            request.side_effect = [limited, self.reply()]
            self.assertEqual(advisories.read_cve(self.root, CVE, False)["max_base_score"], 8.7)
            self.assertEqual(request.call_args_list, [call(CVE_URL, timeout=30)] * 2)
            wait.assert_called_once_with(12)
            self.assertTrue(limited.closed)

    def test_never_retry_or_cache_untrusted_records(self):
        def sample(score_value=2, identifier=CVE, state="PUBLISHED"):
            return json.dumps({"cveMetadata": {"cveId": identifier, "state": state},
                               "containers": {"cna": score(score_value)}}).encode()

        bad_headers = Message()
        bad_headers["Content-Length"] = bad_headers["Content-Length"] = str(len(sample()))
        replies = [self.reply(sample(identifier="CVE-2026-1235")), self.reply(sample(11)),
                   self.reply(sample(state="REJECTED")), self.reply(url="other"),
                   self.reply(sample(), headers=bad_headers), self.reply(b'{"duplicate":1,"duplicate":2}'),
                   self.reply(sample(), headers={"Content-Length": str(len(sample()) + 1)}),
                   self.reply(sample(), headers={"Content-Encoding": "gzip"})]
        for reply in replies:
            with patch("worker_advisories.build_opener") as opener, patch("time.sleep") as wait:
                request = opener.return_value.open
                request.side_effect = [reply, self.reply()]
                with self.assertRaises((ValueError, KeyError)):
                    advisories.read_cve(self.root, CVE, False)
                request.assert_called_once_with(CVE_URL, timeout=30)
                wait.assert_not_called()
                self.assertFalse((self.root / (CVE + ".json")).exists())

    def test_archive_uses_same_retry_and_still_requires_fresh_complete_data(self):
        failed = self.failure(503, advisories.WOLFI)
        reply = self.reply(b"zip", advisories.WOLFI, {
            "Content-Length": "3",
            "Last-Modified": format_datetime(datetime.now(timezone.utc)),
        })
        with patch("worker_advisories.build_opener") as opener, patch("time.sleep") as wait:
            request = opener.return_value.open
            request.side_effect = [failed, reply]
            advisories.download_archive(self.archive)
            self.assertEqual(request.call_args_list, [call(advisories.WOLFI, timeout=90)] * 2)
            wait.assert_called_once_with(1)
            self.assertEqual(self.archive.read_bytes(), b"zip")

    def test_rate_limit_dates_and_ambiguous_retry_headers(self):
        now = datetime.now(timezone.utc).replace(microsecond=0)
        with patch("worker_advisories.datetime") as clock:
            clock.now.return_value = now
            self.assertEqual(advisories.retry_delay({
                "Retry-After": format_datetime(now + timedelta(seconds=12), usegmt=True)}, 1), 12)
            self.assertEqual(advisories.retry_delay({
                "Retry-After": format_datetime(now - timedelta(seconds=12), usegmt=True)}, 2), 2)
        duplicate = self.failure(429, retry="1")
        duplicate.headers["Retry-After"] = "2"
        with patch("worker_advisories.build_opener") as opener, patch("time.sleep") as wait:
            request = opener.return_value.open
            request.side_effect = [duplicate, self.reply()]
            with self.assertRaisesRegex(ValueError, "ambiguous"):
                advisories.read_cve(self.root, CVE, False)
            request.assert_called_once_with(CVE_URL, timeout=30)
            wait.assert_not_called()

    def prepare_review(self, *cves):
        image = {"Metadata": {"ImageID": "config"}, "Results": [
            {"Type": "wolfi", "Packages": self.packages}, *trivy_tools()]}
        source = dict(SOURCE)
        hashes = {}
        for name, value in (("image.json", image), ("source.json", source), ("xdo.json", {}),
                            ("rust.json", rust_evidence())):
            advisories.write_json(self.root / name, value)
            hashes[name] = advisories.sha256(self.root / name)
        advisories.write_json(self.root / "result.json", {
            "image_id": "worker", "wolfi": 1, "sha256": hashes, "rust": dict(EXPECTED_COUNTS)})
        with ZipFile(self.archive, "w") as archive:
            archive.writestr("a.json", json.dumps({
                "id": "a", "affected": [affected()], "aliases": list(cves)}))
        return image

    def test_online_capture_spaces_unique_records_only_and_replays_without_network(self):
        second = "CVE-2026-1235"
        second_url = CVE_URL.replace(CVE, second)
        self.prepare_review(second, CVE, second)
        output = self.root / "independent.json"
        records = self.root / "cves"
        args = (self.root, self.archive, records, output)
        calls = []

        def request(url, timeout):
            calls.append((url, timeout))
            cve = {CVE_URL: CVE, second_url: second}[url]
            body = self.reply().getvalue().replace(CVE.encode(), cve.encode())
            return self.reply(body, url)

        with (patch("worker_advisories.build_opener") as opener,
              patch("time.sleep", side_effect=lambda delay: calls.append(("pause", delay)))):
            opener.return_value.open.side_effect = request
            advisories.review(*args, offline=False, expected_id="worker")
            capture = json.loads(output.read_bytes())
            self.assertEqual(capture["review_required"], [CVE, second])
            output.unlink()
            advisories.review(*args, offline=True, expected_id="worker")
            self.assertEqual(json.loads(output.read_bytes())["cves"], capture["cves"])
        self.assertEqual(calls, [(CVE_URL, 30), ("pause", 1), (second_url, 30)])

    def test_rate_limit_without_retry_after_stops_midway_without_a_verdict(self):
        second = "CVE-2026-1235"
        second_url = CVE_URL.replace(CVE, second)
        self.prepare_review(CVE, second, "CVE-2026-1236")
        records = self.root / "cves"
        output = self.root / "independent.json"
        denied = self.failure(429, second_url)
        with patch("worker_advisories.build_opener") as opener, patch("time.sleep") as wait:
            request = opener.return_value.open
            request.side_effect = [self.reply(), denied]
            with self.assertRaises(HTTPError):
                advisories.review(self.root, self.archive, records, output, offline=False, expected_id="worker")
            self.assertEqual(request.call_args_list, [call(CVE_URL, timeout=30), call(second_url, timeout=30)])
            wait.assert_called_once_with(1)
        self.assertTrue(denied.closed)
        self.assertEqual(list(records.iterdir()), [records / (CVE + ".json")])
        self.assertFalse(output.exists())

    def test_complete_review_is_required_after_temporary_outage(self):
        image = self.prepare_review(CVE)
        output = self.root / "independent.json"
        records = self.root / "cves"
        args = (self.root, self.archive, records, output)
        with patch("worker_advisories.build_opener") as opener, patch("time.sleep"):
            request = opener.return_value.open
            request.side_effect = [self.failure(503) for _ in range(3)] + [self.reply()]
            with self.assertRaises(HTTPError):
                advisories.review(*args, offline=False, expected_id="worker")
            self.assertFalse(output.exists())
            self.assertEqual(list(records.iterdir()), [])
            advisories.review(*args, offline=False, expected_id="worker")
            self.assertEqual(request.call_args_list, [call(CVE_URL, timeout=30)] * 4)
        result = json.loads(output.read_text(encoding="utf-8"))
        self.assertEqual(result["review_required"], [CVE])
        self.assertEqual(result["cves"][CVE]["packages"], ["expat"])
        self.assertEqual(result["cves"][CVE]["record_sha256"],
                         advisories.sha256(records / (CVE + ".json")))
        self.assertTrue(result["rust_verified"])
        self.assertEqual(result["capture"], "local_archive")
        output.unlink()
        stored = records / (CVE + ".json")
        previous = stored.read_bytes()
        read = advisories.read_cve

        def mutate_after_read(*input_args):
            fact = read(*input_args)
            stored.write_bytes(previous.replace(b"8.7", b"2.3"))
            return fact

        with patch("worker_advisories.read_cve", side_effect=mutate_after_read), \
                self.assertRaisesRegex(ValueError, "CVE changed"):
            advisories.review(*args, offline=True, expected_id="worker")
        self.assertFalse(output.exists())
        stored.write_bytes(previous)
        rust = self.root / "rust.json"
        report = json.loads(rust.read_bytes())
        report["image_id"] = "other"
        rust.write_text(json.dumps(report), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "evidence changed"):
            advisories.review(*args, offline=True, expected_id="worker")
        manifest = self.root / "result.json"
        scan = json.loads(manifest.read_bytes())
        scan["sha256"]["rust.json"] = advisories.sha256(rust)
        manifest.write_text(json.dumps(scan), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "identity"):
            advisories.review(*args, offline=True, expected_id="worker")
        report["image_id"] = "worker"
        rust.write_text(json.dumps(report), encoding="utf-8")
        scan["rust"]["pnpm"] = 9
        scan["sha256"]["rust.json"] = advisories.sha256(rust)
        manifest.write_text(json.dumps(scan), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "count"):
            advisories.review(*args, offline=True, expected_id="worker")
        del scan["rust"], scan["sha256"]["rust.json"]
        manifest.write_text(json.dumps(scan), encoding="utf-8")
        rust.unlink()
        with self.assertRaisesRegex(ValueError, "Rust"):
            advisories.review(*args, offline=False, expected_id="worker")
        with self.assertRaisesRegex(ValueError, "Rust"):
            advisories.review(*args, offline=True)
        self.assertFalse(output.exists())
        image["Results"] = image["Results"][:1]
        source_image = self.root / "image.json"
        source_image.write_text(json.dumps(image), encoding="utf-8")
        scan["sha256"]["image.json"] = advisories.sha256(source_image)
        manifest.write_text(json.dumps(scan), encoding="utf-8")
        advisories.review(*args, offline=True)
        result = json.loads(output.read_bytes())
        self.assertFalse(result["rust_verified"])
        self.assertEqual(result["capture"], "offline")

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
