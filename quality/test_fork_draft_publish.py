"""Fork draft promotion regression tests: real signature, simulated GitHub."""
import base64
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from scripts.fork_release_manifest import fork_manifest

ROOT = Path(__file__).resolve().parents[1]
SHA = "a" * 40
FAKE = r'''#!/usr/bin/env python3
import json, os, pathlib, shutil, sys
args = sys.argv[1:]
mode = os.environ["MODE"]
root = pathlib.Path(os.environ["FIXTURE"])
remote = root / "remote"
state = root / "state.json"
cmd = " ".join(args[:2]) if args[0] == "release" else args[0]
if cmd == "api":
    assert args[1:3] == ["--hostname", "github.com"]
    if any("/git/matching-refs/" in arg for arg in args):
        cmd = "tag refs"
    elif any(arg.startswith("repos/croquete1/ApolloOffice/releases/assets/") for arg in args):
        assert args[args.index("-H") + 1] == "Accept: application/octet-stream"
        endpoint = next(arg for arg in args if arg.startswith("repos/croquete1/ApolloOffice/releases/assets/"))
        asset_id = int(endpoint.rsplit("/", 1)[1])
        cmd = "asset download " + str(asset_id)
    elif "--method" in args:
        assert args[args.index("--method") + 1] == "PATCH"
        cmd = "release promote"
    elif "repos/croquete1/ApolloOffice/releases/42" in args:
        cmd = "release read"
    else:
        cmd = "release list"
elif cmd.startswith("release "):
    flag = "-R" if "-R" in args else "--repo"
    assert args[args.index(flag) + 1] == "github.com/croquete1/ApolloOffice"
with (root / "calls").open("a") as log:
    print(cmd, file=log)
if cmd == "tag refs":
    count = (root / "calls").read_text().count("tag refs")
    if mode == "tag-api-fail":
        sys.exit(1)
    if mode == "tag-malformed":
        print("{}")
    elif mode == "existing-tag" or (mode == "late-tag" and count == 2) or (mode == "wrong-published-tag" and count == 3):
        print(json.dumps([{"ref": "refs/tags/fork-v0.10.16", "object": {"type": "commit", "sha": "b" * 40}}]))
    elif state.exists() and state.read_text() == "published" and mode != "missing-published-tag":
        print(json.dumps([{"ref": "refs/tags/fork-v0.10.16", "object": {"type": "commit", "sha": "a" * 40}}]))
    else:
        print("[]")
elif cmd == "release list":
    if mode == "api-fail":
        sys.exit(1)
    if mode == "malformed":
        print("{}")
    elif not state.exists():
        print("[]")
    else:
        release = {"id": 0 if mode == "invalid-id" else 42, "tag_name": "fork-v0.10.16",
                   "draft": state.read_text() == "draft", "target_commitish": "a" * 40}
        print(json.dumps([release, release] if mode == "duplicate-release" else [release]))
elif cmd == "release create":
    assert "--draft" in args and "--latest" not in args
    state.write_text("draft")
    remote.mkdir()
    for arg in args:
        path = pathlib.Path(arg)
        if path.parent == root / "dist" and path.is_file():
            if mode == "omitted" and path.name == "latest.json.sig":
                continue
            shutil.copyfile(path, remote / path.name)
            if mode == "interrupted":
                sys.exit(1)
elif cmd in ("release read", "release promote"):
    count = (root / "calls").read_text().count("release read")
    if cmd == "release promote":
        assert "repos/croquete1/ApolloOffice/releases/42" in args
        assert "-F" in args and "draft=false" in args and "make_latest=true" in args
        state.write_text("published")
    assets = [{"id": i + 1, "name": path.name, "size": path.stat().st_size,
               "state": "uploaded", "digest": None}
              for i, path in enumerate(sorted(remote.iterdir()))]
    if mode == "duplicate-asset" and len(assets) >= 2:
        assets[1]["id"] = assets[0]["id"]
    if mode == "late-asset" and count >= 2 and assets:
        assets[0]["id"] += 100
    if mode == "not-uploaded" and assets:
        assets[0]["state"] = "new"
    if mode == "wrong-size" and assets:
        assets[0]["size"] += 1
    if mode == "wrong-promoted-asset" and cmd == "release promote" and assets:
        assets[0]["id"] += 100
    print(json.dumps({"id": 43 if mode == "replaced-release" else 42,
                      "draft": mode != "not-draft" and state.read_text() != "published",
                      "tag_name": "fork-v0.10.16",
                      "target_commitish": "b" * 40 if mode == "wrong-target" or (mode == "late-target" and count == 2) else "a" * 40,
                      "assets": assets}))
elif cmd.startswith("asset download "):
    paths = sorted(remote.iterdir())
    assert 1 <= asset_id <= len(paths)
    data = paths[asset_id - 1].read_bytes()
    if asset_id == 1:
        if mode == "changed":
            data = b"x" * len(data)
        elif mode == "oversized-download":
            data += b"x"
        elif mode == "short-download":
            data = data[:-1]
        elif mode == "download-json":
            data = b'{"id":1}'
        elif mode == "download-failed":
            sys.stdout.buffer.write(data)
            sys.exit(7)
        elif mode == "wrong-asset":
            data = paths[1].read_bytes()
    sys.stdout.buffer.write(data)
else:
    sys.exit(99)
'''


@unittest.skipUnless(os.name == "posix" and all(shutil.which(x) for x in ("bash", "openssl", "jq")), "Linux publisher tools")
class ForkDraftTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.dist = self.root / "dist"
        self.dist.mkdir()
        (self.dist / "apollo-office-linux-x64").write_bytes(b"binary")
        (self.dist / "latest.json").write_text(json.dumps(fork_manifest(self.dist, "0.10.16", SHA)))
        key = self.root / "key"
        sig = self.root / "sig"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(key)], check=True)
        self.trusted = subprocess.check_output(["openssl", "pkey", "-in", str(key), "-pubout", "-outform", "DER"])[-32:].hex()
        subprocess.run(["openssl", "pkeyutl", "-sign", "-inkey", str(key), "-rawin", "-in", str(self.dist / "latest.json"), "-out", str(sig)], check=True)
        (self.dist / "latest.json.sig").write_bytes(base64.b64encode(sig.read_bytes()))
        gh = self.root / "gh"
        gh.write_text(FAKE)
        gh.chmod(0o700)

    def publish(self, mode, preserve=False):
        if not preserve:
            shutil.rmtree(self.root / "remote", ignore_errors=True)
            (self.root / "state.json").unlink(missing_ok=True)
        calls = self.root / "calls"
        calls.unlink(missing_ok=True)
        env = dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ["PATH"],
                   MODE=mode, FIXTURE=str(self.root), APOLLO_OFFICE_UPDATE_PUBKEY=self.trusted)
        result = subprocess.run(["bash", str(ROOT / "scripts/publish_fork_draft.sh"), str(self.dist), "0.10.16", SHA],
                                env=env, capture_output=True, text=True, timeout=15)
        return result, calls.read_text().splitlines() if calls.exists() else []

    def test_complete_verified_draft_promotes(self):
        result, calls = self.publish("ok")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls, ["release list", "tag refs", "release create", "release list", "release read", "asset download 1", "asset download 2", "asset download 3", "release read", "tag refs", "release promote", "tag refs", "release read"])
        self.assertEqual((self.root / "state.json").read_text(), "published")

    def test_invalid_remote_never_promotes(self):
        for mode in ("api-fail", "malformed", "omitted", "changed", "wrong-target", "late-target", "not-draft", "existing-tag", "late-tag", "tag-api-fail", "tag-malformed",
                     "invalid-id", "duplicate-release", "replaced-release", "duplicate-asset", "late-asset", "not-uploaded", "wrong-size", "oversized-download", "short-download",
                     "download-json", "download-failed", "wrong-asset"):
            with self.subTest(mode=mode):
                result, calls = self.publish(mode)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("release promote", calls)

    def test_interrupted_upload_is_not_overwritten(self):
        result, calls = self.publish("interrupted")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(calls, ["release list", "tag refs", "release create"])
        remote = self.root / "remote"
        before = {p.name: p.read_bytes() for p in remote.iterdir()}
        result, calls = self.publish("ok", preserve=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(calls, ["release list"])
        self.assertEqual({p.name: p.read_bytes() for p in remote.iterdir()}, before)

    def test_bad_local_manifest_never_contacts_github(self):
        (self.dist / "apollo-office-linux-x64").write_bytes(b"tampered")
        result, calls = self.publish("ok")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(calls, [])

    def test_published_tag_must_resolve_to_signed_source(self):
        for mode in ("wrong-published-tag", "missing-published-tag"):
            with self.subTest(mode=mode):
                result, calls = self.publish(mode)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("release promote", calls)
                self.assertEqual(calls[-1], "tag refs")
                self.assertEqual((self.root / "state.json").read_text(), "published")

    def test_promotion_response_must_preserve_verified_inventory(self):
        result, calls = self.publish("wrong-promoted-asset")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(calls[-1], "release promote")
        # A failed readback cannot undo a mutation already made remotely.
        self.assertEqual((self.root / "state.json").read_text(), "published")

    def test_size_mismatch_stops_before_asset_download(self):
        result, calls = self.publish("wrong-size")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(any(call.startswith("asset download ") for call in calls))
        self.assertNotIn("release promote", calls)
