"""Check a worker on its local engine. This does not sign or deploy a release."""
import argparse
from datetime import datetime, timedelta, timezone
import hashlib
import json
from pathlib import Path
import sys

if __name__ == "__main__" and sys.flags.isolated:
    sys.path.insert(0, str(Path(__file__).resolve().parent))

from worker_advisories import cvss_review, read_cve, review_live
from worker_cve_snapshot import validate as validate_cve_snapshot
from worker_evidence import WORKER_TOOLS, decode, read_evidence, require
from worker_rust_binaries import validate_report
from worker_security_gate import REPORT_LIMIT, replay_snapshot, run, sha256, snapshot, write_json


def exact(a, b):
    return json.dumps(a, sort_keys=True, allow_nan=False) == json.dumps(b, sort_keys=True, allow_nan=False)


def utc(value):
    stamp = datetime.fromisoformat(value.replace("Z", "+00:00"))
    require(stamp.utcoffset() == timedelta(), "UTC timestamp required")
    return stamp


def readback(folder, image_id, started, scan, review):
    """Only compare with results obtained in this invocation, never an operator's verdict."""
    raw = read_evidence(folder / "independent.json", REPORT_LIMIT)
    require(exact(decode(raw), review), "independent report changed")
    require(review["image_id"] == image_id and review["capture"] == "fresh"
            and review["rust_verified"] is True, "live review of this worker required")
    archive = folder / "wolfi.zip"
    require(archive.is_file() and not archive.is_symlink() and archive.stat().st_nlink == 1
            and sha256(archive) == review["osv_sha256"], "OSV archive changed")
    for cve, info in review["cves"].items():
        checked = read_cve(folder / "cves", cve, True)
        require(exact({**checked, "packages": info["packages"]}, info), "CVE evidence changed")
    rows = review["entries"]
    require({cve for row in rows for cve in row["cves"]} == set(review["cves"]),
            "incomplete CVE coverage")
    unknown, attention = cvss_review(rows, review["cves"])
    require(review["unclassified"] == unknown and review["review_required"] == attention,
            "inconsistent independent verdict")
    files = snapshot(folder)
    require(exact(replay_snapshot(files, image_id, live=True), scan)
            and hashlib.sha256(files["result.json"]).hexdigest() == review["trivy_result_sha256"],
            "worker scan changed")
    source = decode(files["source.json"])
    rust = decode(files["rust.json"])
    now = datetime.now(timezone.utc)
    finished = utc(review["generated_at"])
    if len(review["cves"]) > 1:
        proof = review.get("cve_snapshot")
        validate_cve_snapshot(proof, now)
        require(utc(proof["fetch_time"]) <= finished, "CVE snapshot postdates review")
    else:
        require("cve_snapshot" not in review, "unexpected CVE archive evidence")
    require(now - timedelta(hours=24) <= utc(review["osv_last_modified"]) <= finished <= now
            and started <= utc(source["database"]["DownloadedAt"]) <= utc(rust["checked_at"]) <= finished,
            "stale or reordered security checks")
    for name, tool in rust["tools"].items():
        validate_report(tool["rustsec"], scan["rust"][name], now)
    rustsec = min(datetime.fromisoformat(tool["rustsec"]["database"]["last-updated"].replace("Z", "+00:00"))
                  for tool in rust["tools"].values())
    return {
        "format": "apollo-office.worker-security/v1", "repository": "croquete1/ApolloOffice",
        "image_id": image_id, "config": source["config"], "architecture": source["architecture"],
        "worker_tools": WORKER_TOOLS, "archive_sha256": source["archive_sha256"],
        "trivy_result_sha256": review["trivy_result_sha256"],
        "independent_sha256": hashlib.sha256(raw).hexdigest(),
        "layers": decode(files["inventory.json"])["layers"],
        "checked_at": int(now.timestamp()), "trivy": scan["findings"],
        "trivy_updated": int(utc(source["database"]["UpdatedAt"]).timestamp()),
        "trivy_next": int(utc(source["database"]["NextUpdate"]).timestamp()),
        "rustsec_updated": int(rustsec.timestamp()), "rust": scan["rust"],
        "osv_modified": int(utc(review["osv_last_modified"]).timestamp()),
        "review_required": attention, "unclassified": unknown,
        "worker_security_passed": scan["passed"] is True and not attention and not unknown,
        "production_authorized": False,
    }


def check(image_id, folder):
    started = datetime.now(timezone.utc)
    scan = run(image_id, folder)
    review = review_live(image_id, folder, folder / "wolfi.zip",
                         folder / "cves", folder / "independent.json")
    result = readback(folder, image_id, started, scan, review)
    output = folder / "worker-security.json"
    write_json(output, result)
    require(exact(decode(read_evidence(output, REPORT_LIMIT)), result), "verdict changed")
    print(json.dumps(result, sort_keys=True))
    return result["worker_security_passed"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image_id", help="immutable local sha256 image ID")
    parser.add_argument("folder", type=Path, help="new private directory for all evidence")
    args = parser.parse_args()
    if not sys.flags.isolated:
        parser.error("run this command with python -I")
    if not check(args.image_id, args.folder):
        sys.exit("Worker blocked by unresolved or unclassified advisories.")
