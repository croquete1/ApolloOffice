"""The live worker gate must read a coherent set of CVEs from one revision."""
from contextlib import redirect_stdout
from datetime import datetime, timedelta, timezone
from hashlib import sha256
from io import BytesIO, StringIO
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from urllib.error import HTTPError
from zipfile import ZIP_DEFLATED, ZipFile

import test_worker_release_gate as gate_fixture
from test_worker_advisories import affected, score
import worker_advisories as advisories
import worker_cve_snapshot as snapshot
import worker_release_gate as gate

API = "https://api.github.com/repos/CVEProject/cvelistV5/git"
REF = API + "/ref/heads/main"
OID = "8b" * 20
URL = f"https://codeload.github.com/CVEProject/cvelistV5/zip/{OID}"
PREFIX = f"cvelistV5-{OID}/"
FIRST, SECOND = "CVE-2026-1234", "CVE-2026-12345"


def encode(value):
    return json.dumps(value, separators=(",", ":"), allow_nan=False).encode()


def archive(files, comment=OID.encode()):
    output = BytesIO()
    with ZipFile(output, "w", ZIP_DEFLATED) as z:
        z.comment = comment
        for path, data in files:
            z.writestr(path, data)
    return output.getvalue()


def record(cve, rating):
    return encode({"cveMetadata": {"cveId": cve, "state": "PUBLISHED"},
                   "containers": {"cna": score(4.5), "adp": [score(rating)]}})


def stamp(seconds=0):
    return (datetime.now(timezone.utc) + timedelta(seconds=seconds)).isoformat(
        timespec="milliseconds").replace("+00:00", "Z")


class SnapshotTransport:
    def __init__(self):
        self.requests = []
        self.aliases = [SECOND, FIRST, SECOND]
        self.ref = {"ref": "refs/heads/main", "url": API + "/refs/heads/main",
                    "object": {"sha": OID, "type": "commit", "url": API + "/commits/" + OID}}
        self.delta = {"fetchTime": stamp(-60), "numberOfChanges": 0, "new": [], "updated": [], "error": []}
        self.files = {
            PREFIX: b"",
            PREFIX + "cves/2026/1xxx/" + FIRST + ".json": record(FIRST, 6.9),
            PREFIX + "cves/2026/12xxx/" + SECOND + ".json": record(SECOND, 9.0),
        }
        self.comment = OID.encode()
        self.change = None
        self.payload = None

    def request(self, url, timeout):
        self.requests.append((url, timeout))
        if url == advisories.WOLFI:
            body = archive([("A.json", encode({"id": "A", "affected": [affected()],
                                              "aliases": self.aliases}))], comment=b"")
        elif url == REF:
            body = encode(self.ref)
        elif url == URL:
            self.payload = body = archive(
                [*self.files.items(), (PREFIX + "cves/delta.json", encode(self.delta))], self.comment)
        else:
            raise AssertionError("Unexpected endpoint or individual CVE request")
        reply = gate_fixture.WorkerRelease.response(url, body)
        if url == URL:
            reply.headers.update({"Content-Type": "application/zip",
                                  "Content-Disposition": f"attachment; filename=cvelistV5-{OID}.zip"})
        return self.change(url, reply) if self.change else reply


class LiveSnapshotTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.transport = SnapshotTransport()
        self.scanner = gate_fixture.WorkerRelease()
        self.image = "sha256:" + "d" * 64

    def check(self, folder):
        with patch.object(gate, "run", side_effect=self.scanner.scanner), \
                patch("worker_advisories.build_opener") as opener:
            opener.return_value.open.side_effect = self.transport.request
            with redirect_stdout(StringIO()):
                return gate.check(self.image, folder)

    def test_pinned_archive_covers_every_alias_and_preserves_a_high_score(self):
        folder = self.root / "capture"
        self.assertFalse(self.check(folder))
        self.assertEqual(self.transport.requests, [(advisories.WOLFI, 90), (REF, 30), (URL, 90)])
        evidence = json.loads((folder / "independent.json").read_bytes())
        self.assertEqual(evidence["review_required"], [SECOND])
        self.assertEqual(set(evidence["cves"]), {FIRST, SECOND})
        self.assertEqual(evidence["cve_snapshot"], {
            "commit": OID, "archive_sha256": sha256(self.transport.payload).hexdigest(),
            "bytes": len(self.transport.payload), "fetch_time": self.transport.delta["fetchTime"]})
        for cve, rating in [(FIRST, 6.9), (SECOND, 9.0)]:
            data = (folder / "cves" / (cve + ".json")).read_bytes()
            self.assertEqual(data, record(cve, rating))
            self.assertEqual(evidence["cves"][cve]["record_sha256"], sha256(data).hexdigest())
            self.assertEqual(evidence["cves"][cve]["max_base_score"], rating)
        self.assertFalse(json.loads((folder / "worker-security.json").read_bytes())[
            "worker_security_passed"])
        self.assertFalse(any(self.root.rglob("cvelistV5-*")))

    def assert_blocked(self, reason, error=ValueError):
        folder = self.root / str(len(list(self.root.iterdir())))
        with self.assertRaisesRegex(error, reason):
            self.check(folder)
        for key in ("worker-security.json", "independent.json"):
            self.assertFalse((folder / key).exists())

    def test_reference_must_identify_the_official_branch_and_commit_before_any_archive(self):
        for key, value in (("ref", "refs/heads/old"), ("url", API + "/refs/heads/old"),
                           ("sha", "A" * 40), ("sha", "0" * 40), ("sha", OID + "/other"),
                           ("type", "tag"), ("object_url", API + "/commits/" + "d" * 40)):
            with self.subTest(key=key):
                self.transport = SnapshotTransport()
                ref = self.transport.ref
                if key in ref:
                    ref[key] = value
                else:
                    ref["object"][key.removeprefix("object_")] = value
                self.assert_blocked("CVE (commit|repository)")
                self.assertEqual(self.transport.requests, [(advisories.WOLFI, 90), (REF, 30)])

    def test_repeated_gateway_failure_does_not_consume_a_partial_capture_or_publish(self):
        for failed, attempts in [(REF, []), (URL, [(REF, 30)])]:
            self.transport = SnapshotTransport()

            def unavailable(url, reply):
                if url == failed:
                    raise HTTPError(url, 503, "Backend.max_conn reached", {}, reply)
                return reply

            self.transport.change = unavailable
            with patch("worker_advisories.time.sleep") as wait:
                self.assert_blocked("503", HTTPError)
                self.assertEqual([c.args for c in wait.call_args_list], [(1,), (2,)])
            self.assertEqual(self.transport.requests, [(advisories.WOLFI, 90)] + attempts
                             + [(failed, 30 if failed == REF else 90)] * 3)
        self.transport = SnapshotTransport()
        self.assertFalse(self.check(self.root / "recovered"))
        self.assertEqual(self.transport.requests, [(advisories.WOLFI, 90), (REF, 30), (URL, 90)])

    def test_transient_error_retries_only_the_pinned_archive(self):
        def gateway(url, reply):
            if url == URL and len(self.transport.requests) == 3:
                raise HTTPError(url, 503, "unavailable", {"Retry-After": "4"}, reply)
            if url == URL:
                del reply.headers["Content-Length"]
                reply.headers["Transfer-Encoding"] = "chunked"
            return reply

        self.transport.change = gateway
        with patch("worker_advisories.time.sleep") as wait:
            self.assertFalse(self.check(self.root / "retry"))
            wait.assert_called_once_with(4)
        self.assertEqual(self.transport.requests, [(advisories.WOLFI, 90), (REF, 30), (URL, 90), (URL, 90)])

    def test_partial_oversized_or_redirected_responses_are_final(self):
        for which in (REF, URL):
            for fault in ("short", "oversize", "encoding", "redirect", "range"):
                self.transport = SnapshotTransport()

                def change(url, reply):
                    if url == which:
                        length = int(reply.headers["Content-Length"])
                        if fault == "short":
                            reply.headers["Content-Length"] = str(length + 1)
                        if fault == "oversize":
                            reply.headers["Content-Length"] = str(2 * 1024**3 + 1)
                        if fault == "encoding":
                            reply.headers["Content-Encoding"] = "gzip"
                        if fault == "redirect":
                            reply.geturl = lambda: url + "/moved"
                        if fault == "range":
                            reply.status = 206
                    return reply

                self.transport.change = change
                with self.subTest(endpoint=which, fault=fault):
                    self.assert_blocked("CVE|advisory")
                    self.assertEqual(len(self.transport.requests), 2 if which == REF else 3)

    def test_no_missing_or_changed_snapshot_can_become_a_successful_review(self):
        for fault in ("missing", "foreign", "root", "comment", "traversal", "absent-score",
                      "stale", "future", "error", "incomplete", "invalid-date"):
            self.transport = SnapshotTransport()
            t = self.transport
            selected = PREFIX + "cves/2026/12xxx/" + SECOND + ".json"
            if fault == "missing":
                del t.files[selected]
            if fault == "foreign":
                t.files[selected] = record(FIRST, 4)
            if fault == "root":
                t.files["cvelistV5-main/cves/2026/a.json"] = b"{}"
            if fault == "comment":
                t.comment = b"c" * 40
            if fault == "traversal":
                t.files[PREFIX + "cves/../a.json"] = b"{}"
            if fault == "absent-score":
                t.files[selected] = record(SECOND, None)
            if fault == "stale":
                t.delta["fetchTime"] = stamp(-3601)
            if fault == "future":
                t.delta["fetchTime"] = stamp(600)
            if fault == "invalid-date":
                t.delta["fetchTime"] = "2026-03-01"
            if fault == "error":
                t.delta["error"] = [{"cveId": FIRST}]
            if fault == "incomplete":
                t.delta["numberOfChanges"] = 1
            with self.subTest(fault=fault):
                self.assert_blocked("CVE|CVSS")
                self.assertEqual(len(t.requests), 3)

    def test_rate_limit_without_retry_after_has_no_alternate_endpoint(self):
        def limited(url, reply):
            if url == URL:
                raise HTTPError(url, 429, "Rate limited", {}, reply)
            return reply

        self.transport.change = limited
        with patch("worker_advisories.time.sleep") as wait:
            self.assert_blocked("429", HTTPError)
            wait.assert_not_called()
        self.assertEqual(self.transport.requests, [(advisories.WOLFI, 90), (REF, 30), (URL, 90)])

    def test_written_records_are_checked_before_the_verdict_and_offline_replay_is_network_free(self):
        save = advisories.store_cve

        def change_on_next_write(file, cve, data):
            result = save(file, cve, data)
            if cve == SECOND:
                (file.parent / (FIRST + ".json")).write_bytes(record(FIRST, 9.1))
            return result

        with patch.object(advisories, "store_cve", side_effect=change_on_next_write):
            self.assert_blocked("CVE changed during review")
        folder = self.root / "complete"
        self.assertFalse(self.check(folder))
        report = json.loads((folder / "independent.json").read_bytes())
        with patch.object(advisories, "open_advisory") as network, redirect_stdout(StringIO()):
            offline = advisories.review(folder, folder / "wolfi.zip", folder / "cves",
                                        self.root / "replay.json", True, expected_id=self.image)
            network.assert_not_called()
        self.assertEqual(offline["capture"], "offline")
        self.assertNotIn("cve_snapshot", offline)
        for key in ("entries", "cves", "review_required", "osv_sha256", "trivy_result_sha256"):
            self.assertEqual(offline[key], report[key])

    def test_clean_snapshot_can_pass_only_with_complete_proof_at_readback(self):
        started = datetime.now(timezone.utc)
        self.transport.files[PREFIX + "cves/2026/12xxx/" + SECOND + ".json"] = record(SECOND, 6.8)
        folder = self.root / "ok"
        self.assertTrue(self.check(folder))
        report = folder / "independent.json"
        original = json.loads(report.read_bytes())
        scan = json.loads((folder / "result.json").read_bytes())
        for field, value in ((None, None), ("bytes", True), ("commit", "a" * 39),
                             ("archive_sha256", "z" * 64), ("fetch_time", stamp(-7200))):
            changed = {**original, "cve_snapshot": dict(original["cve_snapshot"])}
            if field is None:
                del changed["cve_snapshot"]
            else:
                changed["cve_snapshot"][field] = value
            report.write_bytes(encode(changed))
            with self.assertRaisesRegex(ValueError, "CVE"):
                gate.readback(folder, self.image, started, scan, changed)
        report.write_bytes(encode(original))
        self.assertTrue(gate.readback(folder, self.image, started, scan, original)[
            "worker_security_passed"])


class SnapshotBoundsTests(unittest.TestCase):
    def source(self):
        fixture = SnapshotTransport()
        reply = fixture.request(URL, 90)
        return reply, fixture.payload

    def test_limit_is_applied_to_the_actual_reads_for_both_transfer_modes(self):
        class ReadTrace(BytesIO):
            def read(self, size=-1):
                calls.append(size)
                return super().read(size)

        for chunked in (False, True):
            for actual, expected, reads in [
                (4, 4, [5, 1]),
                (5, 4, [5]),
                (3, 4, [5, 2]),
                (1024**2 + 5, 1024**2 + 5, [1024**2, 6, 1]),
            ]:
                response, _ = self.source()
                calls = []
                traced = ReadTrace(b"a" * actual)
                traced.headers = response.headers.copy()
                response.close()
                traced.status = 200
                traced.geturl = lambda: URL
                if chunked:
                    del traced.headers["Content-Length"]
                    traced.headers["Transfer-Encoding"] = "chunked"
                else:
                    traced.headers["Content-Length"] = str(expected)
                with patch.object(advisories, "open_advisory", return_value=traced), \
                        patch.object(snapshot, "BULK_LIMIT", expected):
                    if actual == expected or (chunked and actual < expected):
                        size, digest = advisories.download_snapshot(BytesIO(), OID)
                        self.assertEqual((size, digest), (actual, sha256(b"a" * actual).hexdigest()))
                    else:
                        with self.assertRaisesRegex(ValueError, "transfer limit|truncated"):
                            advisories.download_snapshot(BytesIO(), OID)
                self.assertEqual(calls, reads)
                self.assertTrue(traced.closed)

    def test_rejects_mismatched_download_headers_and_elapsed_transfer_budget(self):
        for key, value in (("Content-Type", "text/plain"),
                           ("Content-Disposition", "attachment; filename=cvelistV5-main.zip")):
            reply, _ = self.source()
            reply.headers[key] = value
            with patch.object(advisories, "open_advisory", return_value=reply), \
                    self.assertRaisesRegex(ValueError, "unexpected CVE archive"):
                advisories.download_snapshot(BytesIO(), OID)
            self.assertTrue(reply.closed)
        reply, _ = self.source()
        with patch.object(advisories, "open_advisory", return_value=reply), \
                patch.object(advisories.time, "monotonic", side_effect=[0, 421]), \
                self.assertRaisesRegex(ValueError, "transfer limit"):
            advisories.download_snapshot(BytesIO(), OID)

    def test_zip64_footer_must_agree_with_the_directory_before_indexing(self):
        # The real CVE repository has more than 65,535 entries. Exercise the
        # directory checks without manufacturing thousands of reports.
        count = 65536
        offset, length = 400, count * 80
        stream = BytesIO()
        stream.seek(offset + length)
        stream.write(snapshot.END64.pack(b"PK\x06\x06", 44, 0, 45, 0, 0, count, count, length, offset))
        stream.write(snapshot.LOCATOR.pack(b"PK\x06\x07", 0, offset + length, 1))
        stream.write(snapshot.END.pack(b"PK\x05\x06", 0, 0, 65535, 65535, length, offset, 40))
        stream.write(OID.encode())
        size = stream.tell()
        self.assertEqual(snapshot.directory(stream, size, OID), (count, offset))
        for pos in (0, 4, 16, 24, 40, 48, 56, 64, 76, 80, 88, 98):
            altered = BytesIO(stream.getvalue())
            altered.seek(offset + length + pos)
            altered.write(b"\xff")
            with self.subTest(pos=pos), self.assertRaises(ValueError):
                snapshot.directory(altered, size, OID)

    def test_duplicate_entries_oversized_selection_and_changed_bytes_are_rejected(self):
        fixture = SnapshotTransport()
        target, content = list(fixture.files.items())[1]
        with self.assertWarnsRegex(UserWarning, "Duplicate"):
            duplicate = archive([*fixture.files.items(), (target, content)])
        with self.assertRaisesRegex(ValueError, "inconsistent"):
            snapshot.select(BytesIO(duplicate), OID, len(duplicate), sha256(duplicate).hexdigest(), [FIRST])
        reply, original = self.source()
        reply.close()
        args = (OID, len(original), sha256(original).hexdigest(), [FIRST, SECOND])
        for field in ("SELECTED_LIMIT", "DIRECTORY_LIMIT", "MAX_ENTRIES", "EXPANDED_LIMIT", "RECORD_LIMIT"):
            with self.subTest(field=field), patch.object(snapshot, field, 1), self.assertRaises(ValueError):
                snapshot.select(BytesIO(original), *args)
        with self.assertRaisesRegex(ValueError, "archive changed"):
            snapshot.select(BytesIO(original), OID, len(original), "3" * 64, [FIRST])
        with self.assertRaisesRegex(ValueError, "archive size changed"):
            snapshot.select(BytesIO(original[:-1]), *args)
