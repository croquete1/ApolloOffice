import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import inventory as m


def isolated_fixture_git_env():
    env = {key: value for key, value in os.environ.items()
           if not key.upper().startswith("GIT_")}
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    env["GIT_CONFIG_GLOBAL"] = os.devnull
    env["GIT_NO_REPLACE_OBJECTS"] = "1"
    return env


def git_command(repo, *args):
    return subprocess.run(["git", *args], cwd=repo, env=isolated_fixture_git_env(),
                          check=True, capture_output=True)


class InventoryTests(unittest.TestCase):
    def test_records_and_spaces(self):
        path = os.fsencode(os.path.abspath("checkout with spaces"))
        rows = m.parse_worktrees(b"worktree " + path + b"\0HEAD " + b"a" * 40 + b"\0branch refs/heads/main\0\0worktree " + path + b"-two\0HEAD " + b"b" * 40 + b"\0detached\0locked reason\0\0")
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[1]["flags"], ["detached", "locked"])
        self.assertEqual(rows[0]["path"], os.fsdecode(path))

    def test_invalid_records(self):
        for raw in (b"garbage\0\0", b"worktree relative\0\0",
                    b"worktree /missing-terminator\0",
                    b"worktree /missing-head\0branch refs/heads/main\0\0",
                    b"worktree /invalid-head\0HEAD abc\0branch refs/heads/main\0\0",
                    b"worktree /missing-state\0HEAD " + b"a" * 40 + b"\0\0",
                    b"worktree /unknown-flag\0HEAD " + b"a" * 40 + b"\0future-flag\0\0"):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                m.parse_worktrees(raw)

    def test_git_failure_not_empty_success(self):
        with patch.object(m, "command", return_value={"status": "unavailable"}):
            self.assertEqual(m.worktree_inventory(".")["status"], "unavailable")

    def test_real_git_worktree(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "repo"
            root.mkdir()
            git_command(root, "init", "-q")
            git_command(root, "-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "--allow-empty", "-qm", "test")
            other = Path(tmp) / "other space"
            git_command(root, "worktree", "add", "--detach", str(other))
            (other / "keep").write_text("preserve")
            result = m.worktree_inventory(root)
            self.assertEqual(result["status"], "ok")
            self.assertEqual(len(result["worktrees"]), 2)
            self.assertTrue(all(x["disposal"] == "not_authorized_by_inventory" for x in result["worktrees"]))
            self.assertEqual((other / "keep").read_text(), "preserve")

    def test_empty_or_malformed_success_is_unavailable(self):
        path = os.fsencode(os.path.abspath("fixture"))
        valid = b"worktree " + path + b"\0HEAD " + b"a" * 40 + b"\0detached\0\0"
        for raw in (b"", b"\0\0", b"\0\0" + valid, valid + b"\0\0"):
            with self.subTest(raw=raw):
                with patch.object(m, "command", return_value={"status": "ok", "output": raw}):
                    self.assertEqual(m.worktree_inventory(".")["status"], "unavailable")
        self.assertEqual(len(m.parse_worktrees(valid)), 1)

    def test_bare_does_not_relax_other_identity_checks(self):
        prefix = b"worktree " + os.fsencode(os.path.abspath("fixture")) + b"\0"
        for metadata in (
            b"detached\0\0",
            b"branch refs/heads/main\0\0",
            b"bare\0detached\0\0",
            b"bare\0branch refs/heads/main\0\0",
            b"bare\0HEAD wrong\0\0",
            b"bare\0unknown\0\0",
        ):
            with self.subTest(metadata=metadata), self.assertRaises(ValueError):
                m.parse_worktrees(prefix + metadata)
        bare = prefix + b"bare\0\0"
        with self.assertRaises(ValueError):
            m.parse_worktrees(bare + bare)

    def test_only_lock_and_prune_flags_may_have_reasons(self):
        prefix = b"worktree " + os.fsencode(os.path.abspath("fixture")) + b"\0"
        head = b"HEAD " + b"a" * 40 + b"\0"
        for metadata in (
            b"bare unexpected\0\0",
            b"bare \0\0",
            head + b"detached unexpected\0\0",
            head + b"detached \0\0",
        ):
            with self.subTest(metadata=metadata), self.assertRaises(ValueError):
                m.parse_worktrees(prefix + metadata)
        self.assertEqual(m.parse_worktrees(prefix + b"bare\0\0")[0]["flags"], ["bare"])
        for flags, expected in (
            (b"detached\0locked reason with spaces\0\0", ["detached", "locked"]),
            (b"detached\0prunable missing gitdir\0\0", ["detached", "prunable"]),
            (b"detached\0locked\0\0", ["detached", "locked"]),
            (b"detached\0prunable\0\0", ["detached", "prunable"]),
        ):
            with self.subTest(flags=flags):
                self.assertEqual(m.parse_worktrees(prefix + head + flags)[0]["flags"], expected)

    def test_real_bare_repo_and_linked_worktree(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = Path(tmp) / "seed"
            seed.mkdir()
            git_command(seed, "init", "-q")
            git_command(seed, "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                        "commit", "--allow-empty", "-qm", "test")
            bare = Path(tmp) / "bare.git"
            git_command(seed, "clone", "--bare", str(seed), str(bare))
            initial = m.worktree_inventory(bare)
            self.assertEqual(initial["status"], "ok", initial)
            self.assertEqual(len(initial["worktrees"]), 1)
            bare_record = initial["worktrees"][0]
            self.assertEqual(bare_record["flags"], ["bare"])
            self.assertNotIn("HEAD", bare_record)
            self.assertEqual(bare_record["disposal"], "not_authorized_by_inventory")
            linked = Path(tmp) / "linked checkout"
            git_command(bare, "worktree", "add", "--detach", str(linked))
            (linked / "keep").write_text("preserve")
            report = m.worktree_inventory(bare)
            self.assertEqual(report["status"], "ok", report)
            self.assertEqual(len(report["worktrees"]), 2)
            records = {Path(row["path"]): row for row in report["worktrees"]}
            self.assertIn("bare", records[bare]["flags"])
            self.assertIn("detached", records[linked]["flags"])
            self.assertEqual(records[linked]["HEAD"], git_command(linked, "rev-parse", "HEAD").stdout.decode().strip())
            self.assertTrue(all(row["disposal"] == "not_authorized_by_inventory" for row in records.values()))
            self.assertEqual((linked / "keep").read_text(), "preserve")

    def test_git_environment_isolation(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "repo"
            root.mkdir()
            git_command(root, "init", "-q")
            git_command(root, "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                        "commit", "--allow-empty", "-qm", "test")
            env = isolated_fixture_git_env()
            env.update(GIT_DIR=str(Path(tmp) / "missing.git"),
                       GIT_WORK_TREE=str(Path(tmp) / "other"),
                       GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="core.filemode")
            with patch.dict(os.environ, env, clear=True):
                result = m.worktree_inventory(root)
            self.assertEqual(result["status"], "ok")
            self.assertEqual(len(result["worktrees"]), 1)
            self.assertEqual(Path(result["worktrees"][0]["path"]), root)

    def test_docker_read_only(self):
        with patch.object(m, "command", side_effect=[{"status": "ok", "output": b"desktop-linux\n"}, {"status": "ok", "output": b'{"Type":"Images","Size":"2GB"}\n'}]) as call:
            result = m.docker_inventory(".")
        self.assertEqual(result["context"], "desktop-linux")
        self.assertEqual(result["disposal"], "not_authorized_by_inventory")
        self.assertEqual(call.call_args_list[1].args[0], ["docker", "system", "df", "--format", "{{json .}}"])

    def test_invalid_docker_output(self):
        with patch.object(m, "command", side_effect=[{"status": "ok", "output": b"default\n"}, {"status": "ok", "output": b"invalid"}]):
            self.assertEqual(m.docker_inventory(".")["status"], "unavailable")

    def test_timeout_not_success(self):
        with patch.object(m.subprocess, "run", side_effect=subprocess.TimeoutExpired("git", 30)):
            self.assertEqual(m.command(["git"], ".")["status"], "unavailable")


if __name__ == "__main__":
    unittest.main()
