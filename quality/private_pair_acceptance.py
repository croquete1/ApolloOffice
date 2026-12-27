"""Cross-check a real signed test package and approval with simulated host reports."""
import base64
import copy
import hashlib
import json
import os
import secrets
import subprocess
import time

from check_release_identity import WINDOWS, LINUX
from operational_json import loads
from private_inventory_acceptance import digest, inspect_sqlite, require


def simulated(sample, challenge, manifest, statement, envelope, windows):
    asset = WINDOWS if windows else LINUX
    local = sample["installed_release"]
    instance = secrets.token_hex(16)
    system = ({"family": "windows", "architecture": "amd64", "distribution": "Professional",
               "version": "25H2", "running_kernel": "10.0.26200", "registered_build": "26200.10253",
               "privileged": False, "update_reference": None, "client": True} if windows else
              {"family": "linux", "architecture": "x86_64", "distribution": "debian",
               "version": "13", "running_kernel": "6.12.0-amd64", "privileged": False})
    installation = hashlib.sha256(b"apollo-office.installation/v1\0" + challenge.encode("ascii")
                                   + instance.encode("ascii")).hexdigest()
    return {
        **sample, "format": "apollo-office.host-inventory/v4", "system": system, "native_x64": True,
        "installed_release": {**local, "asset": asset, "asset_sha256": manifest["files"][asset]},
        "observation": {"observed_at": int(time.time()), "challenge_sha256": digest(challenge.encode("ascii")),
                        "installation_sha256": installation},
        "docker": {"image_id": statement["image_id"], "worker_tools": statement["worker_tools"],
                   "docker_server": "29.0.1", "linux_kernel": "6.12.0", "architecture": "amd64", "cpus": 4,
                   "memory_bytes": 8 * 1024**3, "cgroup_version": 2, "seccomp": "builtin"},
        "worker_approval": {"approval_sha256": digest(envelope), "checked_at": statement["checked_at"],
                            "expires_at": min(statement["trivy_next"], statement["trivy_updated"] + 86400,
                                              statement["osv_modified"] + 86400,
                                              statement["rustsec_updated"] + 7 * 86400)},
        "vpn_identity": {"protocol": "TLS1.3", "chain_and_ip": "verified", "key_match": "verified"},
        "wireguard": {"interface": "wireguard", "configured_peers": 1,
                      "socket_policy": "verified", "scope": "local_interface_only"},
    }


def compare(binary, root, env, package, manifest, approval):
    sample = inspect_sqlite(binary, root, env)
    folder = root / "comparison"
    subprocess.run([binary, "--data", folder, "init-storage"], env=env, cwd=root,
                   input=b"", capture_output=True, check=True, timeout=30)
    proof = folder / "test-approval.json"
    win, linux = folder / "windows.json", folder / "linux.json"
    challenge = secrets.token_hex(32)
    envelope = approval.read_bytes()
    statement = loads(base64.b64decode(loads(envelope.decode())["statement"], validate=True).decode())
    windows, peer = [simulated(sample, challenge, manifest, statement, envelope, platform)
                     for platform in (True, False)]

    def write(path, blob):
        with path.open("wb") as stream:
            if os.name == "posix":
                os.fchmod(stream.fileno(), 0o600)
            stream.write(blob)

    def invoke(accepted=False, profile=env):
        cmd = [binary, "--data", folder / "unused", "compare-installations", "--directory", package,
               "--version", manifest["v"], "--source-commit", manifest["source_commit"],
               "--windows-inventory", win, "--linux-inventory", linux, "--pair-challenge", challenge,
               "--windows-approval", proof, "--linux-approval", proof]
        proc = subprocess.run(cmd, env=profile, cwd=root, input=b"", capture_output=True, timeout=40)
        for private in [str(root), challenge, env["APOLLO_OFFICE_UPDATE_PUBKEY"], statement["image_id"]]:
            require(private.encode() not in proc.stdout + proc.stderr, "comparison output disclosure")
        require(not (folder / "unused").exists(), "comparison initialized data")
        if not accepted:
            require(proc.returncode == 1 and not proc.stdout and proc.stderr, "invalid comparison accepted")
            return
        require(proc.returncode == 0 and not proc.stderr, "signed comparison refused")
        require(loads(proc.stdout.decode()) == {
            "format": "apollo-office.installation-comparison/v1", "scope": "offline_comparison_only",
            "manifest_sha256": digest((package / "latest.json").read_bytes()),
            "windows_inventory_sha256": digest(win.read_bytes()),
            "linux_inventory_sha256": digest(linux.read_bytes()),
            "observations_authenticated": False, "production_authorized": False,
            "review_required": sample["review_required"],
        }, "comparison overclaimed or misidentified input")

    write(proof, envelope)
    write(win, json.dumps(windows).encode())
    raw = json.dumps(peer).encode()
    write(linux, raw)
    invoke(True)
    invoke(profile={**env, "APOLLO_SIGNING_KEY_FILE": "forbidden"})
    invoke(profile={**env, "APOLLO_OFFICE_UPDATE_PUBKEY": "0" * 64})
    for section, key, wrong in [
        ("installed_release", "manifest_sha256", "9" * 64),
        ("installed_release", "asset_sha256", windows["installed_release"]["asset_sha256"]),
        ("installed_release", "source_commit", "f" * 40),
        ("observation", "installation_sha256", windows["observation"]["installation_sha256"]),
        ("observation", "challenge_sha256", digest(b"other")),
        ("observation", "observed_at", statement["checked_at"] - 1),
        ("docker", "image_id", "sha256:" + "8" * 64),
        ("worker_approval", "expires_at", statement["checked_at"]),
        ("wireguard", "socket_policy", "unknown"),
        ("sqlite_runtime", "source_id", "unreviewed"),
        ("sqlite_runtime", "trusted_schema", True),
        ("sqlite_runtime", "fts_modules", 1),
        ("sqlite_runtime", "quick_check_ok", False),
    ]:
        broken = copy.deepcopy(peer)
        require(broken[section][key] != wrong, "inactive mutation")
        broken[section][key] = wrong
        write(linux, json.dumps(broken).encode())
        invoke()
    for mode in ("missing", "legacy", "other_source"):
        for path, report in ((win, windows), (linux, peer)):
            broken = copy.deepcopy(report)
            if mode == "legacy":
                broken["format"] = "apollo-office.host-inventory/v3"
            if mode == "other_source":
                broken["sqlite_runtime"]["source_id"] = "unreviewed"
            else:
                del broken["sqlite_runtime"]
            write(path, json.dumps(broken).encode())
        invoke()
    write(win, json.dumps(windows).encode())
    write(linux, b'{"scope":"inventory_only",' + raw[1:])
    invoke()
    write(linux, raw.ljust(16385))
    invoke()
    write(linux, raw)
    if os.name == "posix":
        linux.chmod(0o644)
        invoke()
        linux.chmod(0o600)
    write(proof, envelope + b"\n")
    invoke()
    write(proof, envelope)
    invoke(True)
    print("Paired SQLite policy and recovery verified", flush=True)
    print("Signed pair comparison passed with simulated inventories, rejection and recovery", flush=True)
