"""Cross-check open Wolfi advisories. This inventory never certifies a release.

Read the full OSV archive without extracting files. Use local CVE v5 records
when available. Only public CVE IDs are used to fetch missing records.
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

from worker_security_gate import ci_target, decode, require, sha256, write_json

CVE_ID = re.compile(r"CVE-[0-9]{4}-[0-9]{4,12}")
WOLFI = "https://osv-vulnerabilities.storage.googleapis.com/Wolfi/all.zip"
RECORD_LIMIT = 8 * 1024**2
ARCHIVE_LIMIT = 1024**3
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


def read_cve(root, cve, offline):
    require(bool(CVE_ID.fullmatch(cve)), "invalid CVE ID")
    file = root / (cve + ".json")
    if not file.exists() and not offline:
        _, year, number = cve.split("-")
        url = (f"https://raw.githubusercontent.com/CVEProject/cvelistV5/main/cves/{year}/"
               f"{number[:-3]}xxx/{cve}.json")
        with open_advisory(url, 30) as resp:
            require(resp.status == 200 and resp.geturl() == url, "unexpected CVE response")
            expected = response_size(resp, RECORD_LIMIT)
            data = resp.read((expected or RECORD_LIMIT) + 1)
        require(0 < len(data) <= RECORD_LIMIT and (expected is None or len(data) == expected),
                "CVE response size")
        cve_metadata(data, cve)
        with file.open("xb") as target:
            require(target.write(data) == len(data), "incomplete CVE write")
    else:
        data = None
    require(file.is_file() and not file.is_symlink() and file.stat().st_size <= RECORD_LIMIT,
            "missing or invalid CVE file")
    with file.open("rb") as stream:
        payload = stream.read(RECORD_LIMIT + 1)
    require(len(payload) <= RECORD_LIMIT and (data is None or data == payload),
            "CVE cache size or contents changed")
    return cve_metadata(payload, cve)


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


def review(evidence, archive, records, output, offline, modified=None, expected_id=None):
    scan = decode((evidence / "result.json").read_bytes())
    for name in ("source.json", "image.json", "xdo.json"):
        require(sha256(evidence / name) == scan["sha256"][name], "scan evidence changed")
    source = decode((evidence / "source.json").read_bytes())
    image = decode((evidence / "image.json").read_bytes())
    require((expected_id is None or expected_id == source["image_id"])
            and image["Metadata"]["ImageID"] == source["config"]
            and scan["image_id"] == source["image_id"], "scan identity changed")
    [wolfi] = [row for row in image["Results"] if row["Type"] == "wolfi"]
    require(len(wolfi["Packages"]) == scan["wolfi"] > 0, "missing OS packages")
    require(0 < archive.stat().st_size <= ARCHIVE_LIMIT, "unsupported OSV archive size")
    total, rows = collect(archive, wolfi["Packages"], ARCH[source["architecture"]])
    index = defaultdict(set)
    for row in rows:
        for cve in row["cves"]:
            index[cve].add(row["package"])
    records.mkdir(parents=True, exist_ok=True)
    cves = {cve: {**read_cve(records, cve, offline), "packages": sorted(index[cve])}
            for cve in sorted(index)}
    unknown = [row["advisory"] for row in rows if not row["cves"]]
    attention = [key for key, value in cves.items()
                 if value["max_base_score"] is None or value["max_base_score"] >= 7]
    write_json(output, {"image_id": source["image_id"], "osv_sha256": sha256(archive),
                        "osv_last_modified": modified, "trivy_result_sha256": sha256(evidence / "result.json"),
                        "osv_records": total, "generated_at": datetime.now(timezone.utc).isoformat(),
                        "unclassified": unknown, "review_required": attention, "entries": rows,
                        "cves": cves})
    print(f"{total} records, {len(rows)} open matches, {len(cves)} CVEs, "
          f"{len(attention)} high/critical or unscored, {len(unknown)} without CVE IDs")
    print("Manual review is required. This is not a release verdict.")


def review_ci():
    image_id, evidence = ci_target()
    with tempfile.TemporaryDirectory() as work:
        archive = Path(work) / "wolfi.zip"
        modified = download_archive(archive)
        review(evidence, archive, evidence / "cves", evidence / "independent.json",
               offline=False, modified=modified, expected_id=image_id)


if __name__ == "__main__" and len(sys.argv) == 1:
    review_ci()
elif __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("archive", type=Path)
    parser.add_argument("records", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--offline", action="store_true")
    review(**vars(parser.parse_args()))
