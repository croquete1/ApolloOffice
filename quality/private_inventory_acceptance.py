"""Exercise private, read-only host checks with disposable signed installations."""
import base64
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

from operational_json import loads
from worker_evidence import WORKER_TOOLS


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def digest(blob):
    return hashlib.sha256(blob).hexdigest()


def inspect(binary, root, env, *options, success=True, reason=None):
    proc = subprocess.run([binary, "--data", root / "data", "inspect-host", *options],
                          env=env, cwd=root, capture_output=True, input=b"", timeout=40)
    stdout, stderr = proc.stdout, proc.stderr
    for private in [str(root), env.get("APOLLO_OFFICE_PRIVATE_INSTALLATION"),
                    env.get("GH_TOKEN"), env.get("APOLLO_OFFICE_UPDATE_PUBKEY"),
                    "10.112.7.12", "10.112.7.13", "BEGIN PRIVATE KEY"]:
        if private:
            require(private.encode() not in stdout + stderr, "sensitive inspection output")
    if not success:
        require(proc.returncode == 1 and not stdout and stderr, "inspection did not fail closed")
        if reason is not None:
            require(reason in stderr, "expected inspection failure was not reached")
        return None
    require(proc.returncode == 0 and not stderr and len(stdout.splitlines()) == 1,
            "private inspection failed")
    row = loads(stdout.decode("utf-8"))
    require(row["format"] == "apollo-office.host-inventory/v2" and row["scope"] == "inventory_only"
            and row["production_authorized"] is False and row["review_required"], "inventory scope")
    return row


def inspect_sqlite(binary, root, env):
    """Check release identity and an independent policy for the linked database."""
    row = inspect(binary, root, env, "--installed-release", "--sqlite-runtime")
    expected = {
        "scope": "memory_only",
        "source_id": "2026-12-07 14:18:39 c63252be05c68d554991a6c822b67595ea358916c16f2c27d1c611000e56a985",
        "version": "3.55.0", "version_number": 3055000,
        "defensive": True, "trusted_schema": False, "writable_schema": False,
        "double_quoted_dml": False, "double_quoted_ddl": False,
        "attach_create": False, "attach_write": False,
        "secure_delete": True, "omit_load_extension": True,
        "fts_modules": 0, "load_extension_functions": 0,
        "json_triggers_ok": True, "quick_check_ok": True,
    }
    # Keep booleans and numeric counts distinct.
    require(json.dumps(row["sqlite_runtime"], sort_keys=True) == json.dumps(expected, sort_keys=True),
            "unexpected embedded SQLite")
    return row


def installation(binary, root, env, expected, asset):
    data = root / "data"

    def snapshot():
        return {p.name: (p.stat().st_size, p.stat().st_mtime_ns) for p in data.iterdir() if p.is_file()}

    before = snapshot()
    receipt = data / "installed-release.json"
    old = receipt.read_bytes()
    body = base64.b64decode(loads(old.decode())["manifest_body"], validate=True)
    require(loads(body.decode()) == expected, "different local manifest")
    option = "--installed-release"
    inspect(binary, root, {**env, "APOLLO_OFFICE_UPDATE_PUBKEY": "0" * 64}, option, success=False)
    inspect(binary, root, {**env, "APOLLO_SIGNING_KEY_FILE": "forbidden"}, option, success=False)
    row = inspect(binary, root, env, option)
    require("sqlite_runtime" not in row, "legacy inspection changed")
    verified = inspect_sqlite(binary, root, env)
    require({k: v for k, v in verified.items() if k != "sqlite_runtime"} == row,
            "SQLite inventory changed installation evidence")
    require(row["installed_release"] == {
        "version": expected["v"], "source_commit": expected["source_commit"],
        "asset": asset, "asset_sha256": expected["files"][asset],
        "manifest_sha256": digest(body)
    }, "wrong registered identity")
    require(all(row[k] is None for k in ("docker", "worker_approval", "vpn_identity", "wireguard")),
            "unrequested checks")
    require(snapshot() == before and receipt.read_bytes() == old, "inspection changed data")
    pending = data / "update-pending.json"
    with pending.open("xb") as file:
        file.write(b"{}")
    try:
        inspect(binary, root, env, option, success=False)
        inspect(binary, root, env, option, "--sqlite-runtime", success=False)
    finally:
        pending.unlink()
    try:
        receipt.write_bytes(b"{}")
        inspect(binary, root, env, option, success=False)
        inspect(binary, root, env, option, "--sqlite-runtime", success=False)
    finally:
        receipt.write_bytes(old)
    require(inspect(binary, root, env, option) == row, "installed proof failed to recover")
    require(inspect_sqlite(binary, root, env) == verified, "SQLite proof failed to recover")
    print("Embedded SQLite verified with signed installation", flush=True)
    print("Signed installation verified in place", digest(body), flush=True)


def worker(binary, root, env):
    """Use a signed statement, scripted Docker observations and the real service CLI."""
    pin = env["APOLLO_OFFICE_WORKER_IMAGE_ID"]
    proof = Path(env["APOLLO_OFFICE_WORKER_APPROVAL"])
    raw = proof.read_bytes()
    statement = loads(base64.b64decode(loads(raw.decode())["statement"], validate=True).decode())
    require(statement["image_id"] == pin, "fixture did not bind worker")
    helper = root / "inventory-docker"
    log = root / "inventory-calls"
    response = root / "inventory-image"
    image = {
        "Id": pin, "Architecture": "amd64", "Os": "linux",
        "RootFS": {"Type": "layers", "Layers": statement["layers"]},
        "Config": {"User": "65532:65532", "WorkingDir": "/work", "Cmd": ["/bin/sh", "-l"],
                   "Labels": {"io.apollo-office.worker-tools": WORKER_TOOLS},
                   "Env": ["PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                           "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt", "RUSTUP_HOME=/usr/local/rustup",
                           "CARGO_TERM_COLOR=never", "CARGO_INCREMENTAL=0", "PIP_BREAK_SYSTEM_PACKAGES=1",
                           "CARGO_HOME=/usr/local/cargo", "FNM_DIR=/opt/apollo-fnm", "APOLLO_OFFICE_FNM=1"]}
    }
    helper.write_text("""#!/bin/sh
echo "$3" >> inventory-calls
test -f inventory-id || exit 9
test -z "$GH_TOKEN$APOLLO_OFFICE_WORKER_APPROVAL$APOLLO_OFFICE_UPDATE_PUBKEY$APOLLO_OFFICE_VPN_KEY_FILE" || exit 1
test "$1" = --host=unix:///var/run/docker.sock || exit 2
case "$2" in --config=*/ao-docker-*) ;; *) exit 3 ;; esac
case "$3" in
    info)
        test "$#" = 5 && test "$4" = --format || exit 4
        echo '["linux","x86_64",2,8589934592,"2",["name=seccomp,profile=builtin"],"6.18.1","29.10.2"]' ;;
    image)
        test "$#" = 7 && test "$4" = inspect && test "$5" = --format && test "$6" = '{{json .}}' || exit 5
        test "$7" = "$(/bin/cat inventory-id)" || exit 6
        if test -f inventory-withdraw; then
            case "$(/bin/cat inventory-withdraw)" in
                worker) /bin/mv -n worker-approval.json inventory-withdrawn || exit 7 ;;
                release) /bin/mv -n data/installed-release.json inventory-withdrawn || exit 8 ;;
                *) exit 9 ;;
            esac
        fi
        /bin/cat inventory-image ;;
    *) exit 8 ;;
esac
""", encoding="ascii")
    helper.chmod(0o700)
    (root / "inventory-id").write_text(pin, encoding="ascii")
    response.write_text(json.dumps(image), encoding="ascii")
    profile = {**env, "APOLLO_OFFICE_DOCKER": str(helper)}
    options = ["--installed-release", "--approved-worker"]
    inspect(binary, root, {k: v for k, v in profile.items() if k != "APOLLO_OFFICE_WORKER_APPROVAL"},
            *options, success=False)
    inspect(binary, root, {**profile, "APOLLO_OFFICE_WORKER_IMAGE_ID": "sha256:" + secrets.token_hex(32)},
            *options, success=False)
    require(not log.exists(), "engine ran before authorization")
    row = inspect(binary, root, profile, *options)
    require(row["docker"]["image_id"] == pin and row["worker_approval"] == {
        "approval_sha256": digest(raw), "checked_at": statement["checked_at"],
        "expires_at": statement["trivy_next"]}, "wrong approval or image")
    wrong = {**image, "RootFS": {"Type": "layers", "Layers": ["sha256:" + "1" * 64]}}
    response.write_text(json.dumps(wrong), encoding="ascii")
    plain = inspect(binary, root, profile, "--installed-release", "--docker")
    require(plain["docker"] == row["docker"] and plain["worker_approval"] is None,
            "control must pass ordinary compatibility without asserting approval")
    inspect(binary, root, profile, *options, success=False)
    response.write_text(json.dumps(image), encoding="ascii")
    withdraw = root / "inventory-withdraw"
    for reason, source in [("worker", proof), ("release", root / "data" / "installed-release.json")]:
        with withdraw.open("x", encoding="ascii") as marker:
            marker.write(reason)
        try:
            inspect(binary, root, profile, *options, success=False)
            require(not source.exists(), "proof withdrawal not exercised")
        finally:
            withdraw.unlink()
            if not source.exists():
                (root / "inventory-withdrawn").rename(source)
        require(inspect(binary, root, profile, "--docker", *options) == row, "evidence did not recover")
    require(log.read_text().splitlines() == ["info", "image"] * 7, "unexpected Docker invocations")
    print("Signed inventory confirmed Docker layers, proof withdrawals during inspection and recovery", flush=True)


def vpn_identity(binary, root, env):
    """Check the real TLS loader without any interface, socket or live key."""
    openssl = Path(r"C:\Program Files\Git\usr\bin\openssl.exe" if os.name == "nt" else "/usr/bin/openssl")
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        folder = Path(tmp)

        def run(*args):
            return subprocess.run([openssl, *args], env=env, cwd=folder, input=b"",
                                  capture_output=True, check=True, timeout=20).stdout

        args = ["req", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"]
        run(*args, "-x509", "-days", "1", "-subj", "/CN=Temporary inventory CA",
            "-keyout", "ca.key", "-out", "ca.crt", "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign")
        (folder / "extensions").write_text(
            "basicConstraints=critical,CA:FALSE\nsubjectAltName=IP:10.112.7.12\n"
            "keyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n", encoding="ascii")
        for name in ("local", "other"):
            run(*args, "-new", "-subj", "/CN=Disposable VPN fixture",
                "-keyout", name + ".key", "-out", name + ".csr")
            run("x509", "-req", "-days", "1", "-in", name + ".csr", "-CA", "ca.crt",
                "-CAkey", "ca.key", "-CAcreateserial", "-out", name + ".crt", "-extfile", "extensions")
        profile = {**env, "APOLLO_OFFICE_VPN_CERT_FILE": str(folder / "local.crt"),
                   "APOLLO_OFFICE_VPN_CA_FILE": str(folder / "ca.crt"),
                   "APOLLO_OFFICE_VPN_ADDR": "10.112.7.12:47443", "APOLLO_OFFICE_VPN_INTERFACE": "ao-no-tunnel",
                   "APOLLO_OFFICE_VPN_PEERS": "10.112.7.13"}

        def check(instance):
            profile["APOLLO_OFFICE_PRIVATE_INSTALLATION"] = instance
            options = ["--installed-release", "--vpn-identity"]
            row = inspect(binary, root, profile, *options)
            inspect(binary, root, profile, "--pair-challenge", secrets.token_hex(32),
                    success=False, reason=b"private tunnel verification failed")
            inspect(binary, root, {**profile, "APOLLO_OFFICE_UPDATE_PUBKEY": "0" * 64},
                    "--vpn-identity", success=False)
            require(inspect(binary, root, profile, "--vpn-identity") == row,
                    "VPN identity check did not require the registered executable")
            require(row["wireguard"] is None and row["vpn_identity"] == {
                "protocol": "TLS1.3", "chain_and_ip": "verified", "key_match": "verified"
            }, "unverified VPN identity or tunnel scope")
            inspect(binary, root, {**profile, "APOLLO_OFFICE_VPN_ADDR": "10.112.7.14:47443"},
                    *options, success=False)
            inspect(binary, root, {**profile, "APOLLO_OFFICE_VPN_CERT_FILE": str(folder / "other.crt")},
                    *options, success=False)
            inspect(binary, root, {**profile, "APOLLO_OFFICE_VPN_CA_FILE": str(folder / "other.crt")},
                    *options, success=False)
            require(inspect(binary, root, profile, *options) == row, "TLS identity did not recover")

        if os.name == "nt":
            from windows_credential_acceptance import temporary_entry
            key = run("pkcs8", "-topk8", "-nocrypt", "-in", "local.key", "-outform", "DER")
            with temporary_entry(binary, root, env, "vpn-key", base64.b64encode(key)) as instance:
                check(instance)
        else:
            local = folder / "local.key"
            profile["APOLLO_OFFICE_VPN_KEY_FILE"] = str(local)
            local.chmod(0o600)
            check(secrets.token_hex(16))
            local.chmod(0o640)
        inspect(binary, root, profile, "--vpn-identity", success=False)
    print("VPN identity passed offline with wrong IP, unrelated key and missing trust denied", flush=True)
