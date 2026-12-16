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
if cmd == "api" and "/git/matching-refs/" in args[-1]:
    cmd = "tag refs"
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
elif cmd == "api":
    if mode == "api-fail":
        sys.exit(1)
    if mode == "malformed":
        print("{}")
    else:
        print(json.dumps([{"tag_name": "fork-v0.10.16"}] if state.exists() else []))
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
elif cmd == "release view":
    count = (root / "calls").read_text().count("release view")
    print(json.dumps({"isDraft": mode != "not-draft" and state.read_text() != "published",
                      "tagName": "fork-v0.10.16",
                      "targetCommitish": "b" * 40 if mode == "wrong-target" or (mode == "late-target" and count == 2) else "a" * 40}))
elif cmd == "release download":
    dest = pathlib.Path(args[args.index("--dir") + 1])
    for path in remote.iterdir():
        shutil.copyfile(path, dest / path.name)
    if mode == "changed":
        (dest / "apollo-office-linux-x64").write_bytes(b"changed")
elif cmd == "release edit":
    assert "--draft=false" in args and "--latest" in args
    state.write_text("published")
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
        self.assertEqual(calls, ["api", "tag refs", "release create", "release view", "release download", "release view", "tag refs", "release edit", "tag refs", "release view"])
        self.assertEqual((self.root / "state.json").read_text(), "published")

    def test_invalid_remote_never_promotes(self):
        for mode in ("api-fail", "malformed", "omitted", "changed", "wrong-target", "late-target", "not-draft", "existing-tag", "late-tag", "tag-api-fail", "tag-malformed"):
            with self.subTest(mode=mode):
                result, calls = self.publish(mode)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("release edit", calls)

    def test_interrupted_upload_is_not_overwritten(self):
        result, calls = self.publish("interrupted")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(calls, ["api", "tag refs", "release create"])
        remote = self.root / "remote"
        before = {p.name: p.read_bytes() for p in remote.iterdir()}
        result, calls = self.publish("ok", preserve=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(calls, ["api"])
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
                self.assertIn("release edit", calls)
                self.assertEqual(calls[-1], "tag refs")
                self.assertEqual((self.root / "state.json").read_text(), "published")
