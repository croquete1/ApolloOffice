import hashlib
import tempfile
import unittest
from pathlib import Path

from scripts.fork_release_manifest import commit_claim, fork_manifest


class ForkReleaseManifestTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.asset = self.root / "apollo-office-linux-x64"
        self.asset.write_bytes(b"fixture binary")
        self.sha = "a" * 40

    def test_exact_publisher_contract(self):
        manifest = fork_manifest(self.root, "0.10.16", self.sha)
        self.assertEqual(manifest, {"v": "0.10.16", "source_commit": self.sha,
            "files": {self.asset.name: hashlib.sha256(b"fixture binary").hexdigest()}})
        self.assertEqual(commit_claim(manifest, self.sha), self.sha)

    def test_legacy_and_expected_commit(self):
        manifest = {"v": "0.10.16", "files": {self.asset.name: "0" * 64}}
        self.assertIsNone(commit_claim(manifest))
        with self.assertRaises(ValueError):
            commit_claim(manifest, self.sha)

    def test_invalid_claims_and_mismatch(self):
        manifest = fork_manifest(self.root, "0.10.16", self.sha)
        for claim in (None, True, "a" * 39, "A" * 40, "g" * 40):
            with self.subTest(claim=claim), self.assertRaises(ValueError):
                commit_claim({**manifest, "source_commit": claim})
        for expected in ("b" * 40, "a" * 39, True):
            with self.subTest(expected=expected), self.assertRaises(ValueError):
                commit_claim(manifest, expected)
        with self.assertRaises(ValueError):
            commit_claim({**manifest, "files": {**manifest["files"], "other": "0" * 64}})

    def test_invalid_publication_input(self):
        for version, sha in (("0.10", self.sha), ("0.10.16", "bad")):
            with self.subTest(version=version, sha=sha), self.assertRaises(ValueError):
                fork_manifest(self.root, version, sha)
        self.asset.write_bytes(b"")
        with self.assertRaises(ValueError):
            fork_manifest(self.root, "0.10.16", self.sha)
        self.asset.write_bytes(b"fixture binary")
        (self.root / "apollo-office-extra").touch()
        with self.assertRaises(ValueError):
            fork_manifest(self.root, "0.10.16", self.sha)


if __name__ == "__main__":
    unittest.main()
