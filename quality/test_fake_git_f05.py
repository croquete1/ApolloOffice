"""Prove the public E2E transport fault still fires with canonical Git arguments."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class PublicGitFaultTests(unittest.TestCase):
    def test_canonical_object_flag_preserves_push_fault_and_reconciliation(self):
        fixture = Path(__file__).resolve().parents[1] / "tests" / "fake-git-f05.py"
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            markers = root / "markers"
            markers.mkdir()
            (markers / "push-receipt-released").touch()
            remote = root / "tester" / "r.git"
            remote.parent.mkdir()
            work = root / "work"
            env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1",
                       GIT_CONFIG_GLOBAL=os.devnull, FAKE_GH_DIR=str(markers), FAKE_GH_FORK="1")
            def git(*args):
                return subprocess.check_output(["git", *map(str, args)], env=env,
                                               text=True, stderr=subprocess.PIPE, timeout=10).strip()
            git("init", "-q", "--bare", remote)
            git("init", "-q", work)
            git("-C", work, "-c", "user.name=Fixture", "-c",
                "user.email=fixture@example.invalid", "commit", "-qm", "seed", "--allow-empty")
            expected = git("-C", work, "rev-parse", "HEAD")
            argv = [sys.executable, str(fixture), "--no-replace-objects",
                    "--git-dir", str(work / ".git")]
            target, ref = remote.as_uri(), "refs/heads/fix/1"
            def invoke(*args):
                return subprocess.run([*argv, *args], env=env, capture_output=True, timeout=10)
            pushed = invoke("push", "-q", target, "HEAD:" + ref)
            self.assertEqual(pushed.returncode, 1, pushed.stderr)
            self.assertTrue((markers / "push-receipt-fault").exists())
            self.assertEqual(git("--git-dir", remote, "rev-parse", ref), expected)
            self.assertEqual(len(list((markers / "push-dispatches").iterdir())), 1)
            first = invoke("ls-remote", "--refs", target, ref)
            self.assertEqual(first.returncode, 1)
            self.assertTrue((markers / "push-observation-fault").exists())
            second = invoke("ls-remote", "--refs", target, ref)
            self.assertEqual(second.returncode, 0, second.stderr)
            self.assertIn(expected.encode(), second.stdout)
            self.assertTrue((markers / "push-recovery-observed").exists())
            self.assertFalse((markers / "push-receipt-gate-timed-out").exists())
