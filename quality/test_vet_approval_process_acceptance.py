from contextlib import redirect_stderr, redirect_stdout
import io
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

from vet_approval_process_acceptance import (
    assert_no_repository_gh_calls,
    fake_gh,
)


class VetGitHubProbeMarkerTests(unittest.TestCase):
    def test_allowed_rate_limit_probe_uses_one_classified_marker(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "stage").write_text("negative-restart", encoding="utf-8")
            env = {"VET_FIXTURE": str(root)}
            args = ["gh", "--fake-gh", "api", "rate_limit"]

            with patch.dict(os.environ, env), patch.object(sys, "argv", args):
                with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                    self.assertEqual(fake_gh(), 1)

            markers = list(root.glob("negative-restart-gh-call-*"))
            self.assertEqual(len(markers), 1)
            self.assertIn("-gh-call-rate-limit-probe-", markers[0].name)
            self.assertEqual(list(root.glob("negative-restart-gh-probe-*")), [])
            assert_no_repository_gh_calls(
                root, "negative-restart", allow_rate_limit_probe=True
            )
            with self.assertRaises(AssertionError):
                assert_no_repository_gh_calls(root, "negative-restart")

    def test_repository_data_call_still_fails_with_probe_allowance(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "stage").write_text("negative-restart", encoding="utf-8")
            env = {"VET_FIXTURE": str(root)}
            args = ["gh", "--fake-gh", "api", "user"]

            with patch.dict(os.environ, env), patch.object(sys, "argv", args):
                with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                    self.assertEqual(fake_gh(), 0)

            with self.assertRaisesRegex(AssertionError, "must not query repository data"):
                assert_no_repository_gh_calls(
                    root, "negative-restart", allow_rate_limit_probe=True
                )


if __name__ == "__main__":
    unittest.main()
