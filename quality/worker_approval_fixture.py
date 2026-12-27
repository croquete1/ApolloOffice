"""Synthetic, disposable statements for the isolated private startup drill only."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import time

from worker_evidence import WORKER_TOOLS


def statement(image):
    now = int(time.time())
    return {
        "format": "apollo-office.worker-security/v1", "repository": "croquete1/ApolloOffice",
        "image_id": image, "architecture": "amd64", "layers": ["sha256:" + "a" * 64],
        "worker_tools": WORKER_TOOLS, "config": "sha256:" + "b" * 64,
        "archive_sha256": "c" * 64, "trivy_result_sha256": "d" * 64,
        "independent_sha256": "e" * 64, "trivy": {"CRITICAL": 0, "HIGH": 0, "MEDIUM": 1, "LOW": 1},
        "rust": {"cargo": 324, "fnm": 259, "pnpm": 651},
        "review_required": [], "unclassified": [], "worker_security_passed": True,
        "production_authorized": False, "checked_at": now, "trivy_updated": now - 60,
        "trivy_next": now + 3600, "rustsec_updated": now - 240, "osv_modified": now - 120,
    }


def sign_for_process(tmp, binary, image, public, destination):
    # Stage only the trusted signer code. The key stays outside the code and
    # input trees even in the fixture runner with /scripts mounted read-only.
    source = Path(__file__).resolve().parent
    tool = tmp / "issuer"
    (tool / "scripts").mkdir(parents=True)
    (tool / "quality").mkdir()
    for name in ("sign_private_release.py", "sign_worker_security.py", "private_release.py"):
        shutil.copyfile(source.parent / "scripts" / name, tool / "scripts" / name)
    shutil.copyfile(source / "operational_json.py", tool / "quality" / "operational_json.py")
    report = tmp / "scan" / "worker-security.json"
    report.parent.mkdir()
    with binary.open("rb") as f:
        verifier = hashlib.file_digest(f, "sha256").hexdigest()
    env = {"PATH": "/usr/bin:/bin", "APOLLO_SIGNING_KEY_FILE": str(tmp / "ephemeral.pem"),
           "APOLLO_OFFICE_UPDATE_PUBKEY": public}

    def attempt(data, success=False):
        body = json.dumps(data).encode("ascii")
        report.write_bytes(body)
        signed = subprocess.run(
            [sys.executable, "-I", tool / "scripts" / "sign_worker_security.py",
             "--verifier", binary, "--verifier-sha256", verifier, "--report", report,
             "--report-sha256", hashlib.sha256(body).hexdigest(),
             "--image-id", image, "--destination", destination],
            cwd=tmp, env=env, input=b"", capture_output=True, timeout=30)
        assert (signed.returncode == 0) == success and destination.exists() == success, "worker signer verdict"
        if success:
            assert hashlib.sha256(destination.read_bytes()).hexdigest().encode() in signed.stdout
            verified = subprocess.run([binary, "verify-worker-approval", "--file", destination,
                                       "--image-id", image], cwd=tmp, env={"APOLLO_OFFICE_UPDATE_PUBKEY": public},
                                      input=b"", capture_output=True, check=True, timeout=15)
            assert verified.stdout == body, "worker proof readback"

    good = statement(image)
    attempt({**good, "review_required": ["CVE-2023-5574"]})
    attempt({**good, "trivy": {**good["trivy"], "HIGH": 1}})
    attempt({**good, "trivy_next": good["checked_at"]})
    attempt({**good, "rust": {"pnpm": 651, "fnm": 259}})
    attempt(good, success=True)
