"""On the offline Linux signer, authorize only a freshly verified worker scan."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from quality.operational_json import loads
from scripts.private_release import MAX_SIZE, digest
from scripts.sign_private_release import call, local, regular, sign_bytes, write

LIMIT = 8192


def check_statement(body, image):
    # The pinned native verifier checks the full schema and time bounds.
    # Check purpose, digest scope and every blocking verdict independently here.
    item = loads(body.decode("utf-8"))
    counts = item.get("trivy") if isinstance(item, dict) else None
    if (type(counts) is not dict or set(counts) != {"CRITICAL", "HIGH", "MEDIUM", "LOW"}
            or any(type(n) is not int or n < 0 for n in counts.values())
            or counts["HIGH"] or counts["CRITICAL"]
            or item.get("format") != "apollo-office.worker-security/v1"
            or item.get("repository") != "croquete1/ApolloOffice"
            or item.get("image_id") != image
            or item.get("review_required") != [] or item.get("unclassified") != []
            or item.get("worker_security_passed") is not True
            or item.get("production_authorized") is not False):
        raise ValueError("the worker scan does not authorize signing")


def sign(args):
    if sys.platform != "linux" or not sys.flags.isolated:
        raise ValueError("use python3 -I on the offline Linux signer")
    public = os.environ.get("APOLLO_OFFICE_UPDATE_PUBKEY")
    if (not args.image_id.startswith("sha256:") or args.image_id[7:] == "0" * 64
            or not all(map(digest, [args.image_id[7:], public, args.verifier_sha256, args.report_sha256]))):
        raise ValueError("independent public key, immutable image and report and verifier digests required")
    key_path = local(Path(os.environ.get("APOLLO_SIGNING_KEY_FILE", "")))
    source = local(args.report)
    verifier_path = local(args.verifier)
    target = args.destination
    parent = local(target.parent)
    if (not target.name or target.name == ".." or os.path.lexists(target)
            or key_path.is_relative_to(ROOT) or key_path.is_relative_to(source.parent)
            or verifier_path.is_relative_to(source.parent) or parent.is_relative_to(source.parent)
            or key_path == verifier_path):
        raise ValueError("separate key, trusted verifier, input directory and new output required")
    os.umask(0o077)
    with regular(source, LIMIT) as report:
        body = report.read(LIMIT + 1)
    if len(body) > LIMIT or hashlib.sha256(body).hexdigest() != args.report_sha256:
        raise ValueError("worker report digest mismatch")
    check_statement(body, args.image_id)
    with tempfile.TemporaryDirectory(prefix=".apollo-worker-sign-", dir=parent) as tmp:
        work = Path(tmp)
        stage = work / "statement.json"
        write(stage, body)
        with regular(verifier_path, MAX_SIZE) as verifier:
            mode = os.fstat(verifier.fileno()).st_mode
            if (mode & 0o022 or not mode & stat.S_IXUSR
                    or hashlib.file_digest(verifier, "sha256").hexdigest() != args.verifier_sha256):
                raise ValueError("untrusted verifier")
            fd = verifier.fileno()
            tool = f"/proc/self/fd/{fd}"
            flags = ["--image-id", args.image_id, "--file"]
            if call([tool, "worker-manifest", *flags, str(stage)], work, fd) != body:
                raise ValueError("worker report readback mismatch")
            signature = sign_bytes(body, key_path, public, work)
            envelope = json.dumps({
                "statement": base64.b64encode(body).decode("ascii"),
                "signature": base64.b64encode(signature).decode("ascii"),
            }, sort_keys=True).encode("ascii")
            output = work / "approval.json"
            write(output, envelope)
            if call([tool, "verify-worker-approval", *flags, str(output)], work, fd, public) != body:
                raise ValueError("signed worker readback mismatch")
        with regular(output, LIMIT * 2, private=True) as saved:
            if saved.read(LIMIT * 2 + 1) != envelope:
                raise ValueError("signed envelope changed")
        # No overwrite, even if another signer filled the requested path.
        os.link(output, target, follow_symlinks=False)
        output.unlink()
    return hashlib.sha256(envelope).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("report", "destination", "verifier"):
        parser.add_argument("--" + name, type=Path, required=True)
    for name in ("image-id", "verifier-sha256", "report-sha256"):
        parser.add_argument("--" + name, required=True)
    try:
        print("verified approval SHA-256", sign(parser.parse_args()))
    except (ValueError, OSError, subprocess.SubprocessError, RecursionError):
        print("worker approval rejected", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
