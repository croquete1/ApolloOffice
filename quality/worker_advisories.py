"""Cross-check open Wolfi advisories. This inventory never certifies a release.

Read the full OSV archive without extracting files. Only offline review can
reuse existing CVE v5 records. Fresh multi-record reviews pin one public revision.
"""
import argparse
from collections import defaultdict
from datetime import datetime, timedelta, timezone
from email.utils import parsedate_to_datetime
import hashlib
import math
from pathlib import Path
import re
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener
from zipfile import ZipFile

import worker_cve_snapshot as snapshot
from worker_cve_snapshot import CVE_ID, RECORD_LIMIT
from worker_evidence import decode, read_evidence, require
from worker_security_gate import REPORT_LIMIT, ci_target, replay, sha256, write_json
from worker_rust_binaries import verified_counts, verify_trivy

WOLFI = "https://osv-vulnerabilities.storage.googleapis.com/Wolfi/all.zip"
ARCHIVE_LIMIT = 1024**3
CVE_INTERVAL_SECONDS = 1
ARCH = {"amd64": "x86_64", "arm64": "aarch64"}


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def one_header(headers, key):
    values = [value for name, value in headers.items() if name.lower() == key.lower()]
    require(len(values) <= 1, f"ambiguous {key}")
    return values[0] if values else None


def retry_delay(headers, minimum):
    delay = one_header(headers, "Retry-After")
    if delay is None:
        return minimum
    if re.fullmatch(r"[0-9]{1,3}", delay):
        seconds = int(delay)
    else:
        require(len(delay) <= 64, "invalid delay")
        when = parsedate_to_datetime(delay)
        require(when.tzinfo is not None, "invalid retry timestamp")
        seconds = math.ceil((when - datetime.now(timezone.utc)).total_seconds())
    require(seconds <= 30, "advisory source unavailable within retry budget")
    return max(minimum, seconds)


def open_advisory(url, timeout):
    # Retry only an explicit temporary HTTP status, before reading any data.
    # An invalid response, a certificate failure or a different URL is final.
    opener = build_opener(NoRedirect, ProxyHandler({}))
    for attempt in range(3):
        try:
            return opener.open(url, timeout=timeout)
        except HTTPError as error:
            with error:
                if (error.geturl() != url or error.code not in (429, 502, 503, 504)
                        or attempt == 2):
                    raise
                if error.code == 429 and one_header(error.headers, "Retry-After") is None:
                    raise
                delay = retry_delay(error.headers, 2 ** attempt)
                status = error.code
            print(f"Advisory source HTTP {status}, retry {attempt+1}/2 in {delay}s", file=sys.stderr)
            time.sleep(delay)
    raise RuntimeError("unavailable advisory source")


def response_size(response, limit):
    length = one_header(response.headers, "Content-Length")
    coding = one_header(response.headers, "Transfer-Encoding")
    require(one_header(response.headers, "Content-Encoding") in (None, "identity")
            and coding in (None, "chunked") and not (coding and length is not None),
            "unsupported or ambiguous advisory encoding")
    if length is None:
        return None
    require(bool(re.fullmatch(r"[1-9][0-9]{0,9}", length)) and int(length) <= limit,
            "invalid advisory size")
    return int(length)


def download_archive(path):
    with open_advisory(WOLFI, 90) as response:
        require(response.status == 200 and response.geturl() == WOLFI, "unexpected OSV response")
        modified = parsedate_to_datetime(one_header(response.headers, "Last-Modified"))
        now = datetime.now(timezone.utc)
        require(modified.tzinfo is not None and now - timedelta(hours=24) <= modified <= now,
                "stale or future OSV data")
        size = response_size(response, ARCHIVE_LIMIT)
        require(size is not None, "missing OSV data size")
        with path.open("xb") as archive:
            while chunk := response.read(min(size + 1, 1024**2)):
                size -= len(chunk)
                require(size >= 0, "oversized OSV response")
                require(archive.write(chunk) == len(chunk), "incomplete OSV write")
            require(size == 0, "truncated OSV response")
    return modified.isoformat()


def read_response(url, limit):
    with open_advisory(url, 30) as resp:
        require(resp.status == 200 and resp.geturl() == url, "unexpected CVE response")
        expected = response_size(resp, limit)
        data = resp.read((expected or limit) + 1)
    require(0 < len(data) <= limit and (expected is None or len(data) == expected),
            "CVE response size")
    return data


def download_snapshot(stream, commit):
    url = snapshot.url(commit)
    digest = hashlib.sha256()
    size = 0
    with open_advisory(url, 90) as response:
        require(response.status == 200 and response.geturl() == url
                and one_header(response.headers, "Content-Type") == "application/zip"
                and one_header(response.headers, "Content-Disposition")
                == f"attachment; filename=cvelistV5-{commit}.zip", "unexpected CVE archive")
        expected = response_size(response, snapshot.BULK_LIMIT)
        limit = expected or snapshot.BULK_LIMIT
        deadline = time.monotonic() + 420
        while chunk := response.read(min(1024**2, limit + 1 - size)):
            size += len(chunk)
            require(size <= limit and time.monotonic() <= deadline, "CVE transfer limit")
            require(stream.write(chunk) == len(chunk), "incomplete CVE archive write")
            digest.update(chunk)
    require(size > 0 and expected in (None, size), "truncated CVE archive")
    return size, digest.hexdigest()


def store_cve(file, cve, data):
    expected = cve_metadata(data, cve)
    with file.open("xb") as target:
        require(target.write(data) == len(data), "incomplete CVE write")
    require(read_evidence(file, RECORD_LIMIT) == data, "CVE contents changed")
    return expected


def capture_snapshot(records, index):
    commit = snapshot.reference(read_response(snapshot.REF, 64 * 1024))
    with tempfile.TemporaryFile() as stream:
        size, digest = download_snapshot(stream, commit)
        proof, payloads = snapshot.select(stream, commit, size, digest, index)
    cves = {}
    for cve, data in payloads.items():
        fields = store_cve(records / (cve + ".json"), cve, data)
        cves[cve] = {**fields, "packages": sorted(index[cve])}
    require(set(cves) == set(index), "incomplete CVE snapshot")
    return proof, cves


def read_cve(root, cve, offline):
    path = snapshot.record_path(cve)
    file = root / (cve + ".json")
    if offline:
        return cve_metadata(read_evidence(file, RECORD_LIMIT), cve)
    require(not file.exists() and not file.is_symlink(), "existing CVE in online capture")
    url = "https://raw.githubusercontent.com/CVEProject/cvelistV5/main/" + path
    return store_cve(file, cve, read_response(url, RECORD_LIMIT))


def cve_metadata(payload, cve):
    data = decode(payload)
    require(data["cveMetadata"]["cveId"] == cve and data["cveMetadata"]["state"] == "PUBLISHED",
            "mismatched or unavailable CVE")
    scores = []
    containers = data["containers"]
    for org in [containers["cna"], *containers.get("adp", [])]:
        for metric in org.get("metrics", []):
            for name, value in metric.items():
                if name.startswith("cvss"):
                    score = value["baseScore"]
                    require(type(score) in (float, int) and 0 <= score <= 10,
                            "invalid CVSS score")
                    scores.append(score)
    return {"max_base_score": max(scores, default=None),
            "record_sha256": hashlib.sha256(payload).hexdigest()}


def has_open_range(affected):
    # Reintroduction after a fix re-opens a range. Only a final "fixed"
    # after its corresponding introduction is evidence of a published fix.
    events = affected["events"]
    require(isinstance(events, list), "invalid affected range")
    pending = False
    for event in events:
        require(isinstance(event, dict) and len(event) == 1, "invalid OSV event")
        [(name, version)] = event.items()
        require(isinstance(version, str) and version.strip(), "empty OSV version")
        if name == "introduced" and not pending:
            pending = True
        elif name == "fixed" and pending:
            pending = False
        else:
            return True
    return pending or not events


def relevant(item, names, architecture):
    pkg = item["package"]
    if pkg["ecosystem"] != "Wolfi" or pkg["name"] not in names:
        return False
    # Include source matches conservatively, even if a subpackage was not
    # named separately. Architecture-neutral records apply to both targets.
    arch = parse_qs(urlsplit(pkg.get("purl", "")).query, keep_blank_values=True).get("arch")
    if arch is not None:
        require(len(arch) == 1 and arch[0] in (*ARCH.values(), "noarch"),
                "ambiguous advisory architecture")
        if arch[0] not in ("noarch", architecture):
            return False
    # Versioned fixes are checked in the full Trivy scan. An advisory is
    # open here if even one range lacks a fix or has no usable range data.
    ranges = item.get("ranges", [])
    return not ranges or any(has_open_range(r) for r in ranges)


def collect(archive, packages, architecture):
    rows = []
    names = {p[key] for p in packages for key in ("Name", "SrcName")}
    wolfi_seen = False
    with ZipFile(archive) as source:
        entries = source.infolist()
        require(0 < len(entries) <= 1000000 and len({f.filename for f in entries}) == len(entries)
                and sum(f.file_size for f in entries) <= 4 * 1024**3, "invalid OSV archive")
        for entry in entries:
            require(0 < entry.file_size <= RECORD_LIMIT, "invalid advisory size")
            row = decode(source.read(entry))
            require(entry.filename == row["id"] + ".json", "advisory ID differs from filename")
            if row.get("withdrawn"):
                continue
            for item in row["affected"]:
                if item["package"]["ecosystem"] == "Wolfi" and item["package"]["name"] in names:
                    wolfi_seen = True
                if not relevant(item, names, architecture):
                    continue
                ids = sorted({v for v in row.get("upstream", []) + row.get("aliases", [])
                              if CVE_ID.fullmatch(v)})
                name = item["package"]["name"]
                rows.append({"advisory": row["id"], "package": name, "cves": ids,
                             "installed": sorted({p["ID"] for p in packages
                                                  if name in (p["Name"], p["SrcName"])})})
    require(wolfi_seen, "no coverage for the installed Wolfi packages")
    return len(entries), rows


def cvss_review(rows, cves):
    unknown = [row["advisory"] for row in rows if not row["cves"]]
    attention = [key for key, value in cves.items()
                 if value["max_base_score"] is None or value["max_base_score"] >= 7]
    return unknown, attention


def review(evidence, archive, records, output, offline, modified=None, expected_id=None):
    result = read_evidence(evidence / "result.json", REPORT_LIMIT)
    scan = decode(result)

    def checked_report(name):
        data = read_evidence(evidence / name, REPORT_LIMIT)
        require(hashlib.sha256(data).hexdigest() == scan["sha256"][name], "scan evidence changed")
        return decode(data)

    source = checked_report("source.json")
    image = checked_report("image.json")
    checked_report("xdo.json")
    rust = evidence / "rust.json"
    present = "rust" in scan or "rust.json" in scan["sha256"] or rust.exists()
    historical = offline and expected_id is None and not any(
        row["Type"] == "rustbinary" for row in image["Results"])
    require(present or historical, "Rust audit required")
    if present:
        audit = checked_report("rust.json")
        counts = verified_counts(audit, source, historical=offline and expected_id is None)
        verify_trivy(audit, image)
        require(scan["rust"] == counts
                and all(type(n) is int for n in scan["rust"].values()), "Rust count mismatch")
    require((expected_id is None or expected_id == source["image_id"])
            and image["Metadata"]["ImageID"] == source["config"]
            and scan["image_id"] == source["image_id"], "scan identity changed")
    [wolfi] = [row for row in image["Results"] if row["Type"] == "wolfi"]
    require(len(wolfi["Packages"]) == scan["wolfi"] > 0, "missing OS packages")
    require(archive.is_file() and not archive.is_symlink() and archive.stat().st_nlink == 1
            and 0 < archive.stat().st_size <= ARCHIVE_LIMIT, "unsupported OSV archive")
    archive_hash = sha256(archive)
    total, rows = collect(archive, wolfi["Packages"], ARCH[source["architecture"]])
    index = defaultdict(set)
    for row in rows:
        for cve in row["cves"]:
            index[cve].add(row["package"])
    records.mkdir(mode=0o700, parents=True, exist_ok=modified is None)
    require(not records.is_symlink(), "unsafe CVE directory")
    proof = None
    if modified is not None and not offline and len(index) > 1:
        proof, cves = capture_snapshot(records, index)
    else:
        cves = {}
        for cve in sorted(index):
            if cves and not offline:
                time.sleep(CVE_INTERVAL_SECONDS)
            cves[cve] = {**read_cve(records, cve, offline), "packages": sorted(index[cve])}
    unknown, attention = cvss_review(rows, cves)
    if modified is not None:
        require(not offline and expected_id is not None, "fresh capture requires an expected image")
        replay(evidence, expected_id, live=True)
    require(read_evidence(evidence / "result.json", REPORT_LIMIT) == result and sha256(archive) == archive_hash,
            "scan or archive changed during review")
    for cve, value in cves.items():
        require(read_cve(records, cve, True)["record_sha256"] == value["record_sha256"],
                "CVE changed during review")
    capture = {
        "image_id": source["image_id"], "osv_sha256": archive_hash,
        "osv_last_modified": modified, "trivy_result_sha256": hashlib.sha256(result).hexdigest(),
        "capture": "fresh" if modified is not None else "offline" if offline else "local_archive",
        "osv_records": total, "generated_at": datetime.now(timezone.utc).isoformat(),
        "rust_verified": present,
        "unclassified": unknown, "review_required": attention, "entries": rows,
        "cves": cves,
    }
    if proof is not None:
        snapshot.validate(proof, datetime.now(timezone.utc))
        capture["cve_snapshot"] = proof
    write_json(output, capture)
    print(f"{total} records, {len(rows)} open matches, {len(cves)} CVEs, "
          f"{len(attention)} high/critical or unscored, {len(unknown)} without CVE IDs")
    print("Manual review is required. This is not a release verdict.")
    return capture


def review_live(image_id, evidence, archive, records, output):
    replay(evidence, image_id, live=True)
    result = read_evidence(evidence / "result.json", REPORT_LIMIT)
    require(all(not path.exists() and not path.is_symlink() for path in (archive, records, output)),
            "fresh capture requires new archive, records and output paths")
    modified = download_archive(archive)
    require(read_evidence(evidence / "result.json", REPORT_LIMIT) == result, "scan changed during download")
    replay(evidence, image_id, live=True)
    return review(evidence, archive, records, output, offline=False, modified=modified, expected_id=image_id)


def review_ci():
    image_id, evidence = ci_target()
    with tempfile.TemporaryDirectory() as work:
        review_live(image_id, evidence, Path(work) / "wolfi.zip",
                    evidence / "cves", evidence / "independent.json")


if __name__ == "__main__" and len(sys.argv) == 1:
    review_ci()
elif __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("archive", type=Path)
    parser.add_argument("records", type=Path)
    parser.add_argument("output", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--offline", action="store_true")
    mode.add_argument("--fresh", metavar="IMAGE_ID",
                      help="verify the live scan, download OSV and collect new CVE records")
    options = parser.parse_args()
    image_id = vars(options).pop("fresh")
    if image_id is not None:
        review_live(image_id, options.evidence, options.archive, options.records, options.output)
        sys.exit(0)
    source = decode(read_evidence(options.evidence / "source.json", REPORT_LIMIT))
    if not options.offline or any((options.evidence / name).exists()
                                  for name in ("inventory.json", "rust.json")):
        replay(options.evidence, source["image_id"], live=not options.offline)
    review(**vars(options))
