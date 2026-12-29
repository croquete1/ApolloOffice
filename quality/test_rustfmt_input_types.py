"""Git-backed regression tests for formatter input types."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from git_fixture import init_git_fixture
from rustfmt_preflight import preflight, require_staged_format_snapshot


class RustfmtInputTypesTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        init_git_fixture(self, self.root)
        self.git("config", "core.symlinks", "false")
        (self.root / "quality").mkdir()
        (self.root / "quality" / "rust-version.txt").write_text("1.100.1\n", encoding="ascii")
        self.config = self.root / "rustfmt.toml"
        self.config.write_text("max_width = 100\n", encoding="ascii")
        self.git("add", ".")
        self.git("commit", "-qm", "base")

    def git(self, *args, **kwargs):
        return subprocess.run(["git", *args], cwd=self.root, check=True,
                              capture_output=True, **kwargs).stdout

    def test_incomplete_inherited_config_cannot_redirect_or_break_a_fixture(self):
        index = (self.root / ".git/index").read_bytes()
        inherited = {"GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "core.bare",
                     "GIT_INDEX_FILE": str(self.root / ".git/index")}
        with patch.dict(os.environ, inherited):
            os.environ.pop("GIT_CONFIG_VALUE_0", None)
            nested = type(self)("test_worktree_nonregular_input_refused")
            result = nested.run()
            self.assertEqual(result.testsRun, 1)
            self.assertTrue(result.wasSuccessful(), repr(result.errors + result.failures))
            self.assertEqual(os.environ["GIT_INDEX_FILE"], inherited["GIT_INDEX_FILE"])
        self.assertEqual((self.root / ".git/index").read_bytes(), index)

    def stage_link(self):
        # Construct the index mode directly, including on Windows where
        # creating a real filesystem symlink may require privileges.
        (self.root / ".git" / "info" / "exclude").write_text(".local-fmt\n", encoding="ascii")
        (self.root / ".local-fmt").write_text("max_width = 60\n", encoding="ascii")
        oid = self.git("hash-object", "-w", "--stdin", input=b".local-fmt").strip().decode("ascii")
        self.git("update-index", "--cacheinfo", f"120000,{oid},rustfmt.toml")
        self.config.write_text(".local-fmt", encoding="ascii")
        self.git("commit", "-qm", "link")
        self.assertEqual(self.git("diff", "--name-only"), b"")
        self.assertEqual(self.git("ls-files", "--others", "--exclude-standard"), b"")

    def test_index_link_refused_even_without_staged_changes(self):
        require_staged_format_snapshot(self.root)
        self.stage_link()
        self.assertEqual(self.git("diff", "--cached", "--name-only"), b"")
        with self.assertRaisesRegex(ValueError, "Non-regular or unresolved formatting input in index"):
            require_staged_format_snapshot(self.root)

    def test_worktree_nonregular_input_refused(self):
        self.config.unlink()
        self.config.mkdir()
        with self.assertRaisesRegex(ValueError, "Non-regular formatting input in worktree"):
            require_staged_format_snapshot(self.root)
        self.config.rmdir()
        self.config.write_text("max_width = 100\n", encoding="ascii")
        require_staged_format_snapshot(self.root)

    def test_content_filter_hides_worktree_difference(self):
        path = self.root / "a.rs"
        # Match the exact LF emitted by the clean filter on both platforms.
        original = b"fn main() {}\n"
        path.write_bytes(original)
        self.git("add", "a.rs")
        self.git("commit", "-qm", "source")
        # Git's ordinary check-attr output also uses these driver names
        # as sentinel strings. All three filters can hide changed content.
        for driver in ("mask", "unspecified", "unset"):
            with self.subTest(driver=driver):
                self.git("config", f"filter.{driver}.clean", "printf 'fn main() {}\\n'")
                info = self.root / ".git" / "info" / "attributes"
                info.write_text(f"a.rs filter={driver}\n", encoding="ascii")
                path.write_bytes(b'fn main(){println!("different");}\n')
                self.assertEqual(self.git("diff", "--name-only", "--", "a.rs"), b"")
                with self.assertRaisesRegex(ValueError, "Git content transformations"):
                    require_staged_format_snapshot(self.root)
                info.unlink()
                path.write_bytes(original)
                require_staged_format_snapshot(self.root)

    def test_index_only_transformations_and_normal_eol(self):
        path = self.root / "a.rs"
        path.write_text("fn main() {}\n", encoding="ascii")
        self.git("add", "a.rs")
        self.git("commit", "-qm", "source")
        attrs = self.root / ".gitattributes"
        for transformation in ("filter=mask", "filter=unspecified", "filter=unset", "-filter",
                               "ident", "-ident", "working-tree-encoding=UTF-8", "-working-tree-encoding"):
            with self.subTest(transformation=transformation):
                attrs.write_text(f"a.rs {transformation}\n", encoding="ascii")
                self.git("add", ".gitattributes")
                attrs.write_text("a.rs !filter !ident !working-tree-encoding\n", encoding="ascii")
                with self.assertRaisesRegex(ValueError, "Git content transformations"):
                    require_staged_format_snapshot(self.root)
        attrs.write_text("a.rs text eol=crlf\n", encoding="ascii")
        self.git("add", ".gitattributes")
        path.write_bytes(b"fn main() {}\r\n")
        require_staged_format_snapshot(self.root)

    def test_apply_refuses_index_link_before_mutation(self):
        self.stage_link()
        real_run = subprocess.run
        calls = []

        def run(args, **kwargs):
            if args[0] == "rustup":
                calls.append(args[3:])
                return subprocess.CompletedProcess(args, 0, stdout="rustc 1.100.1 (fixture)")
            return real_run(args, **kwargs)

        with patch("rustfmt_preflight.subprocess.run", side_effect=run):
            with self.assertRaisesRegex(ValueError, "Non-regular or unresolved formatting input in index"):
                preflight(self.root, apply=True)
        self.assertEqual(calls, [["rustc", "--version"], ["cargo", "fmt", "--version"]])
        self.assertEqual(self.config.read_text(encoding="ascii"), ".local-fmt")


if __name__ == "__main__":
    unittest.main()
