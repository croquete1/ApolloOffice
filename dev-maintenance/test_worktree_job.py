import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import worktree_job as m


class WorktreeTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.pool = self.root / "pool"
        self.pool.mkdir()
        m.git(self.repo, "init", "-q")
        m.git(self.repo, "config", "user.name", "Test")
        m.git(self.repo, "config", "user.email", "test@example.invalid")
        (self.repo / ".gitignore").write_text("ignored\n")
        (self.repo / "tracked").write_text("original")
        m.git(self.repo, "add", ".")
        m.git(self.repo, "commit", "-qm", "initial")
        self.sha = m.git(self.repo, "rev-parse", "HEAD").decode().strip()

    def run_code(self, code):
        return m.run(self.repo, self.sha, [sys.executable, "-S", "-c", code], self.pool)

    def test_clean_success_and_failure(self):
        for code in (0, 7):
            self.assertEqual(self.run_code(f"raise SystemExit({code})"), code)
            self.assertEqual(list(self.pool.iterdir()), [])

    def test_dirty_and_ignored_preserved(self):
        for name in ("untracked", "ignored", "tracked"):
            self.assertEqual(self.run_code(f"from pathlib import Path; Path({name!r}).write_text('keep')"), 1)
        retained = list(self.pool.glob("*/checkout"))
        self.assertEqual(len(retained), 3)
        self.assertEqual((self.repo / "tracked").read_text(), "original")
        for name in ("untracked", "ignored", "tracked"):
            self.assertTrue(any((p / name).is_file() and (p / name).read_text() == "keep" for p in retained))

    def test_new_commit_preserved(self):
        code = "import subprocess; subprocess.check_call(['git','commit','--allow-empty','-qm','new'])"
        self.assertEqual(self.run_code(code), 1)
        worktree = next(self.pool.glob("*/checkout"))
        self.assertNotEqual(m.git(worktree, "rev-parse", "HEAD").decode().strip(), self.sha)

    def test_reset_commit_preserved(self):
        code = "import subprocess; subprocess.check_call(['git','commit','--allow-empty','-qm','new']); subprocess.check_call(['git','reset','--hard','HEAD~1'])"
        self.assertEqual(self.run_code(code), 1)
        self.assertEqual(len(list(self.pool.glob("*/checkout"))), 1)

    def test_invalid_ref_rejected(self):
        with self.assertRaises(ValueError):
            m.run(self.repo, "HEAD", [sys.executable], self.pool)
        self.assertEqual(list(self.pool.iterdir()), [])

    def test_failed_dispatch_preserves(self):
        with self.assertRaises(FileNotFoundError):
            m.run(self.repo, self.sha, [str(self.root / "missing")], self.pool)
        self.assertEqual(len(list(self.pool.glob("*/checkout"))), 1)

    def test_index_flags_preserve_hidden_changes_without_removal(self):
        real_git = m.git
        def no_remove(repo, *args):
            if args[:2] == ("worktree", "remove"):
                self.fail("unsafe removal requested")
            return real_git(repo, *args)
        with patch.object(m, "git", side_effect=no_remove):
            for flag in ("--assume-unchanged", "--skip-worktree"):
                with self.subTest(flag=flag):
                    code = (
                        "import subprocess,pathlib; "
                        f"subprocess.check_call(['git','update-index',{flag!r},'tracked']); "
                        "pathlib.Path('tracked').write_text('hidden change')"
                    )
                    self.assertEqual(self.run_code(code), 1)
        retained = list(self.pool.glob("*/checkout"))
        self.assertEqual(len(retained), 2)
        for checkout in retained:
            self.assertEqual((checkout / "tracked").read_text(), "hidden change")
            self.assertEqual(real_git(checkout, "status", "--porcelain=v1", "-z"), b"")
            self.assertIn(real_git(checkout, "ls-files", "-v", "tracked")[:1], (b"h", b"S"))
        self.assertEqual((self.repo / "tracked").read_text(), "original")

    def test_index_flags_preserve_even_unchanged_flagged_file(self):
        real_git = m.git
        def no_remove(repo, *args):
            if args[:2] == ("worktree", "remove"):
                self.fail("flagged worktree removal requested")
            return real_git(repo, *args)
        with patch.object(m, "git", side_effect=no_remove):
            self.assertEqual(self.run_code(
                "import subprocess;subprocess.check_call(['git','update-index','--assume-unchanged','tracked'])"
            ), 1)
        self.assertEqual(len(list(self.pool.glob("*/checkout"))), 1)

    def test_index_flags_normal_clean_checkout_reaches_removal_boundary(self):
        real_git = m.git
        checked_index = []
        attempted_removal = []
        def guard(repo, *args):
            if args[:2] == ("worktree", "remove"):
                attempted_removal.append(args)
                raise PermissionError("fixture boundary: no removal")
            result = real_git(repo, *args)
            if args[:3] == ("ls-files", "-v", "-z"):
                checked_index.append(result)
            return result
        with patch.object(m, "git", side_effect=guard):
            with self.assertRaisesRegex(PermissionError, "fixture boundary"):
                self.run_code("pass")
        self.assertEqual(len(checked_index), 1)
        self.assertTrue(all(entry.startswith(b"H ") for entry in checked_index[0].split(b"\0") if entry))
        self.assertEqual(len(attempted_removal), 1)
        self.assertEqual(len(list(self.pool.glob("*/checkout"))), 1)

    def test_index_flags_command_error_retains_checkout(self):
        real_git = m.git
        def guard(repo, *args):
            if args[:2] == ("worktree", "remove"):
                self.fail("removal requested despite failed index check")
            if args[:3] == ("ls-files", "-v", "-z"):
                raise subprocess.CalledProcessError(1, ["git", *args])
            return real_git(repo, *args)
        with patch.object(m, "git", side_effect=guard):
            with self.assertRaises(subprocess.CalledProcessError):
                self.run_code("pass")
        self.assertEqual(len(list(self.pool.glob("*/checkout"))), 1)
        self.assertEqual((self.repo / "tracked").read_text(), "original")

    def test_index_flags_malformed_records_are_not_clean(self):
        for raw in (
            b"h tracked\0", b"S tracked\0", b"s tracked\0",
            b"M tracked\0", b"H \0", b"H tracked", b"H tracked\0\0",
            b"H tracked\0S hidden\0", b"unknown\0",
        ):
            with self.subTest(raw=raw):
                self.assertFalse(m.index_entries_visible(raw))
        self.assertTrue(m.index_entries_visible(b""))
        self.assertTrue(m.index_entries_visible(b"H file with spaces\0H line\nbreak\0"))

    def test_index_flags_does_not_replace_dirty_or_ignored_protection(self):
        real_git = m.git
        def guard(repo, *args):
            if args[:2] == ("worktree", "remove"):
                self.fail("dirty worktree removal requested")
            if args[:3] == ("ls-files", "-v", "-z"):
                self.fail("dirty worktree must already be retained")
            return real_git(repo, *args)
        with patch.object(m, "git", side_effect=guard):
            for name in ("untracked", "ignored", "tracked"):
                with self.subTest(name=name):
                    self.assertEqual(self.run_code(
                        f"from pathlib import Path; Path({name!r}).write_text('keep')"
                    ), 1)
        self.assertEqual(len(list(self.pool.glob("*/checkout"))), 3)

    def test_index_flags_preserve_foreground_failure_code(self):
        real_git = m.git
        def guard(repo, *args):
            if args[:2] == ("worktree", "remove"):
                self.fail("flagged worktree removal requested")
            return real_git(repo, *args)
        with patch.object(m, "git", side_effect=guard):
            self.assertEqual(self.run_code(
                "import subprocess;subprocess.check_call(['git','update-index','--skip-worktree','tracked']);raise SystemExit(7)"
            ), 7)
        self.assertEqual(len(list(self.pool.glob("*/checkout"))), 1)

    def test_git_environment_isolation(self):
        with patch.dict(os.environ, {"GIT_DIR": str(self.root / "missing")}):
            self.assertEqual(self.run_code("pass"), 0)
        self.assertEqual(list(self.pool.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
