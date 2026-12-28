import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import local_acceptance as local


class LocalAcceptance(unittest.TestCase):
    def test_pinned_commands_and_refusal_on_drift(self):
        source = (local.ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        for profile in local.STEPS:
            with self.assertRaises(ValueError):
                local.shell_block(source + " ", profile)
            block = local.shell_block(source, profile)
            if local.sys.platform.startswith("linux"):
                subprocess.run(["bash", "-n"], input=block, text=True, check=True)
        docker = local.shell_block(source, "docker")
        self.assertIn("ci_docker_cleanup.py --preflight", docker)
        self.assertIn("worker_advisories.py", docker)
        self.assertIn("APOLLO_VPN_BROWSER_COMPLETE", local.shell_block(source, "firefox"))
        self.assertEqual(local.shell_block(source, "ssh"), "bash quality/ci_ssh_acceptance.sh")

    def test_checkout_mismatch_or_dirty(self):
        sha = "a" * 40
        with patch.object(local, "git", side_effect=["b" * 40, sha, "?? extra", sha, ""]):
            with self.assertRaises(ValueError):
                local.check_checkout(sha)
            with self.assertRaises(ValueError):
                local.check_checkout(sha)
            local.check_checkout(sha)

    def test_missing_evidence(self):
        with tempfile.TemporaryDirectory() as tmp:
            for profile in ("docker", "chromium"):
                with self.assertRaises((ValueError, AssertionError, OSError)):
                    local.check_artifacts(Path(tmp), profile)

    def test_failed_attempt_does_not_count_as_success(self):
        import json
        with tempfile.TemporaryDirectory() as tmp:
            args = ["runner", "--sha", "a" * 40, "--evidence", tmp, "--profile", "firefox"]
            with patch.object(local.sys, "argv", args), patch.object(local, "check_checkout"), \
                    patch.object(local, "run_profile", side_effect=ValueError("fixture")):
                self.assertEqual(local.main(), 1)
            report = json.loads(next(Path(tmp).glob("*/manifest.json")).read_text())
            self.assertEqual(report["profiles"]["firefox"], "FAIL")
            self.assertEqual(report["profiles"]["docker"], "NOT_RUN")

    def test_privileged_profiles_require_explicit_disposable_vm(self):
        for profile in ("docker", "ssh"):
            args = ["runner", "--sha", "a" * 40, "--evidence", ".", "--profile", profile]
            with patch.object(local.sys, "argv", args), patch.object(local, "run_profile") as run:
                with self.assertRaises(SystemExit) as exc:
                    local.main()
                self.assertEqual(exc.exception.code, 2)
                run.assert_not_called()
