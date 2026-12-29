"""Offline checks for the evidence retained by local_acceptance."""
from datetime import datetime, timedelta
import hashlib
import re
import stat

from check_release_identity import LINUX, identity
from scripts.private_release import MAX_SIZE, digest
from worker_evidence import decode, read_evidence, require, sha256

MANIFEST_LIMIT = 4 * 1024 * 1024
LOG_LIMIT = 128 * 1024 * 1024
CHROMIUM_VIEWS = (("desktop", (1366, 768), (1656, 1146)), ("mobile", (390, 844), (390, 844)))
FIELDS = {"repository", "pr", "sha", "attempt", "platform", "machine", "profiles",
          "executable", "workflow_sha256", "finished", "retain_until", "sha256"}


def inventory(directory):
    """Do not follow links or silently skip directories that cannot be listed."""
    hashes = {}
    pending = [directory]
    while pending:
        path = pending.pop()
        info = path.lstat()
        require(not (getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT),
                "Unexpected reparse point")
        if stat.S_ISDIR(info.st_mode):
            pending.extend(path.iterdir())
        else:
            require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "Unexpected artifact type")
            hashes[path.relative_to(directory).as_posix()] = sha256(path)
    return hashes


def check_run(repository, pr, sha):
    require(isinstance(repository, str) and re.fullmatch(r"[\w.-]+/[\w.-]+", repository, re.ASCII)
            and type(pr) is int and pr >= 0 and isinstance(sha, str)
            and re.fullmatch("[0-9a-f]{40}", sha) and sha != "0" * 40, "Invalid run identity")


def check_executable(executable, sha):
    require(isinstance(executable, dict)
            and set(executable) == {"asset", "v", "source_commit", "size", "sha256"}
            and executable["asset"] == LINUX and executable["source_commit"] == sha
            and type(executable["size"]) is int and 0 < executable["size"] <= MAX_SIZE
            and digest(executable["sha256"]), "Invalid executable evidence")
    identity(executable["v"], sha)


def check_manifest(report, profiles, expected, *, available, workflow, retention):
    require(isinstance(report, dict) and set(report) == FIELDS, "Invalid manifest")
    check_run(report["repository"], report["pr"], report["sha"])
    for key, value in expected.items():
        require(key in report and type(report[key]) is type(value) and report[key] == value,
                f"Evidence belongs to another run: {key}")
    require(report["workflow_sha256"] == workflow, "Unreviewed workflow")
    require(type(report["attempt"]) is int and report["attempt"] > 0, "Invalid attempt")
    statuses = report["profiles"]
    require(isinstance(statuses, dict) and set(statuses) == set(available)
            and all(value in ("PASS", "FAIL", "NOT_RUN") for value in statuses.values()),
            "Invalid profile inventory")
    passed = {key for key, value in statuses.items() if value == "PASS"}
    require(profiles and set(profiles) <= passed, "A required profile did not pass")
    require(all(isinstance(report[key], str) and report[key].strip() for key in ("platform", "machine"))
            and (passed <= {"chromium"} or report["platform"] == "linux"), "Invalid platform")
    if passed & {"release", "process"}:
        require(report["machine"].lower() in ("amd64", "x86_64"), "Unsupported executable architecture")
        check_executable(report["executable"], report["sha"])
    else:
        require(report["executable"] is None, "Unexpected executable")
    finished, until = (datetime.fromisoformat(report[key]) for key in ("finished", "retain_until"))
    require(finished.utcoffset() == until.utcoffset() == timedelta()
            and until - finished >= timedelta(days=retention), "Invalid evidence retention")
    return passed


def check_process_log(data):
    """Match each exit code and final receipt inside its own replay envelope."""
    from ci_process_acceptance import LANES, receipt_matches

    first = re.search(rb"^::group::", data, re.MULTILINE)
    require(first and b"CI process acceptance:" not in data[:first.start()], "Invalid process log")
    start = first.start()
    markers = re.finditer(rb"^APOLLO_CI_PROCESS_COMPLETE ", data, re.MULTILINE)
    require(sum(1 for _ in markers) == sum(map(len, LANES)), "Unexpected process receipt count")
    header = re.compile(rb"::group::([^ \n]+) \(exit=0, elapsed=[0-9]+\.[0-9]{3}s\)\n"
                        rb"::stop-commands::([a-f0-9]{64})\n")
    for lane in LANES:
        for name, _ in lane:
            match = header.match(data, start)
            require(match and match[1] == name.encode(), "Missing or failed process suite")
            end_marker = b"\n::" + match[2] + b"::\n::endgroup::\n"
            end = data.find(end_marker, match.end())
            require(end >= 0 and receipt_matches(data[match.end():end], name),
                    "Invalid process suite receipt")
            start = end + len(end_marker)
    require(re.fullmatch(rb"CI process acceptance: 7/7 passed; wall=[0-9]+\.[0-9]{3}s; "
                         rb"sum=[0-9]+\.[0-9]{3}s; execution_wall=[0-9]+\.[0-9]{3}s; "
                         rb"replay_wall=[0-9]+\.[0-9]{3}s\n", data[start:]),
            "Incomplete process summary")


def check_rust_log(data, batches):
    """A named pass alone is ambiguous without its ordered libtest summary."""
    records = (match[0] for match in re.finditer(
        rb"^(?:running [0-9]+ tests?|test result:[^\n]*|test [^ \n]+ \.\.\. [^\n]*)$", data, re.MULTILINE))
    for names in batches:
        count = len(names)
        expected = f"running {count} test{'s' if count > 1 else ''}".encode()
        require(next(records, None) == expected, "Missing Rust test header")
        for name in names:
            require(next(records, None) == f"test {name} ... ok".encode(), "Missing Rust test result")
        require(re.fullmatch(rb"test result: ok\. " + str(count).encode() +
                             rb" passed; 0 failed; 0 ignored; 0 measured; [0-9]+ filtered out; "
                             rb"finished in [0-9]+(?:\.[0-9]+)?s", next(records, b"")),
                "Incomplete Rust test summary")
    require(next(records, None) is None, "Unexpected Rust test result")


def check_chromium_log(data: bytes) -> None:
    """Replay browser_smoke.main in order, independently of the original evidence path."""
    settings_widths = (1366, 390)
    # Browser and summary, then two scenarios and one screenshot per view.
    records = 2 + 3 * len(CHROMIUM_VIEWS) + len(settings_widths)
    lines = data.split(b"\n", records)
    require(len(lines) == records + 1 and not lines[-1]
            and re.fullmatch(rb"Browser: [^\x00-\x20][^\x00-\x1f]*", lines[0]),
            "Incomplete Chromium capture")
    receipts = iter(lines[1:-1])
    folder = None
    for name, idle, active in CHROMIUM_VIEWS:
        for (width, height), label in ((idle, "agentes em repouso"), (active, "Fixer ativo")):
            expected = f"PASS: Chromium {width},{height} validou canvas, navegação e estado de {label}."
            require(next(receipts) == expected.encode(), "Unexpected Chromium scenario")
        # A Windows run may be replayed on Linux and vice versa.
        prefix, _, image = next(receipts).replace(b"\\", b"/").rpartition(b"/")
        require(prefix.startswith(b"Screenshot: ") and prefix.endswith(b"/visual-reference")
                and not re.search(rb"[\x00-\x1f]", prefix) and (folder is None or prefix == folder)
                and image == f"{name}-active.png ({active[0]},{active[1]})".encode(),
                "Unexpected Chromium screenshot")
        folder = prefix
    for width in settings_widths:
        require(next(receipts) == f"PASS: private settings, approval and legacy controls at {width}px".encode(),
                "Missing Chromium settings run")
    require(next(receipts) == "PASS: módulos, filtros, pipeline staged, produtividade e recursos.".encode(),
            "Missing Chromium completion")


def check_log(directory, profile, executable=None):
    """Replay the completion receipts emitted by the reviewed workflow."""
    data = read_evidence(directory / f"{profile}.log", LOG_LIMIT).replace(b"\r\n", b"\n")
    require(data.endswith(b"\n"), "Unterminated profile log")
    if profile == "process":
        check_process_log(data)
        return
    if profile == "docker":
        check_rust_log(data, [(f"sh::t::real_docker_{case}",) for case in (
            "worker_lifecycle", "untrusted_repositories_are_isolated", "private_workers",
            "image_migration_preserves_worker_data", "jobs_get_no_credentials_and_stop_with_their_transport")])
        return
    if profile == "ssh":
        check_rust_log(data, [("sh::t::real_ssh_worker_transport",)])
        return
    if profile == "release":
        check_rust_log(data, [("ai::release_embedded_prompts_match_sources",
                               "web::release_embedded_ui_matches_sources")])
        # check_release_identity.py prints the verified fields in this order.
        # Reconstruct that line from the typed manifest, never evaluate a log.
        receipt = {key: executable[key] for key in ("asset", "v", "source_commit", "size", "sha256")}
        marker = str(receipt)
    elif profile == "firefox":
        check_rust_log(data, [("vpn::tests::tunnel_loss_rejects_live_and_future_logins",)])
        marker = "APOLLO_VPN_BROWSER_COMPLETE"
    elif profile == "chromium":
        check_chromium_log(data)
        return
    else:
        raise ValueError("Unexpected profile")
    matches = re.finditer(rb"^" + re.escape(marker.encode()) + rb"(?=\n)", data, re.MULTILINE)
    require(next(matches, None) and not next(matches, None), f"Missing or repeated {profile} receipt")


def check_docker(reports):
    """Replay the recorded scan without fetching advisories or issuing release approval."""
    from worker_advisories import cvss_review, read_cve
    from worker_security_gate import REPORT_LIMIT, replay_snapshot, snapshot

    files = snapshot(reports)
    review = decode(read_evidence(reports / "independent.json", REPORT_LIMIT))
    require(isinstance(review, dict) and review.get("capture") == "fresh"
            and review.get("rust_verified") is True
            and review.get("trivy_result_sha256") == hashlib.sha256(files["result.json"]).hexdigest(),
            "Independent report does not match the scan")
    replay_snapshot(files, review["image_id"], live=False)
    rows, records = review["entries"], review["cves"]
    require(isinstance(rows, list) and isinstance(records, dict)
            and {cve for row in rows for cve in row["cves"]} == set(records), "Incomplete CVE coverage")
    packages = {key: set() for key in records}
    for row in rows:
        for cve in row["cves"]:
            packages[cve].add(row["package"])
    for cve, info in records.items():
        checked = read_cve(reports / "cves", cve, offline=True)
        require({**checked, "packages": sorted(packages[cve])} == info, "CVE evidence changed")
    unknown, attention = cvss_review(rows, records)
    require(review["unclassified"] == unknown and review["review_required"] == attention,
            "Independent findings changed")
