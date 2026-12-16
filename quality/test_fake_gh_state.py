"""Exercise fake GitHub state with independent processes and failure controls."""
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

SOURCE = Path(__file__).resolve().parents[1] / "tests" / "fake_gh_state.py"
SPEC = importlib.util.spec_from_file_location("fake_gh_state", SOURCE)
state = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(state)


class FakeGithubStateTests(unittest.TestCase):
    def test_atomic_snapshots_and_serialized_updates(self):
        code = '''import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from fake_gh_state import load_json, save_json, mutation
root = Path(sys.argv[2])
for i in range(25):
    with mutation(root):
        old = load_json(root, "prs.json", [])
        save_json(root, "prs.json", old + [sys.argv[3] + ":" + str(i)])
'''
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            state.save_json(root, "prs.json", [])
            workers = [subprocess.Popen([sys.executable, "-c", code, str(SOURCE.parent),
                                         directory, str(i)]) for i in range(4)]
            try:
                deadline = time.monotonic() + 15
                while any(p.poll() is None for p in workers):
                    self.assertLess(time.monotonic(), deadline, "workers exceeded deadline")
                    observed = state.load_json(root, "prs.json", None)
                    self.assertIsInstance(observed, list)
                    self.assertEqual(len(observed), len(set(observed)))
                    time.sleep(0.001)
                self.assertEqual([p.wait(timeout=10) for p in workers], [0] * 4)
                self.assertCountEqual(state.load_json(root, "prs.json", []),
                                      [f"{i}:{j}" for i in range(4) for j in range(25)])
                self.assertEqual(sorted(p.name for p in root.iterdir()), ["prs.json"])
            finally:
                for process in workers:
                    if process.poll() is None:
                        process.kill()
                    process.wait(timeout=10)

    def test_real_fake_cli_keeps_all_dispatches_and_injects_one_lost_receipt(self):
        cli = SOURCE.with_name("fake-gh.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            env = {k: v for k, v in os.environ.items() if not k.startswith("FAKE_GH_")}
            env.update(FAKE_GH_DIR=directory, FAKE_GH_FAIL_CREATION_RECEIPT="1")
            args = [sys.executable, str(cli), "pr", "create", "--body-file", "-",
                    "--head", "fixture", "--base", "main", "--title", "Fixture"]
            body = root / "body.txt"
            body.write_text("Fixture body", encoding="utf-8")
            workers = []
            try:
                for _ in range(4):
                    with body.open("rb") as stream:
                        workers.append(subprocess.Popen(args, env=env, stdin=stream,
                                                        stdout=subprocess.PIPE, stderr=subprocess.PIPE))
                results = [p.communicate(timeout=15) for p in workers]
                self.assertCountEqual([p.returncode for p in workers], [0, 0, 0, 1])
                self.assertEqual(sum(b"injected connection loss after PR creation" in err
                                     for _, err in results), 1)
                self.assertEqual([pr["number"] for pr in state.load_json(root, "prs.json", [])],
                                 [100, 101, 102, 103])
                self.assertEqual(state.load_json(root, "creation-receipt-fault.json", None),
                                 {"number": 100})
                self.assertEqual(len(list((root / "calls").glob("*.json"))), 4)
                self.assertEqual(len(list((root / "finished").iterdir())), 4)
                self.assertFalse((root / ".fake-gh-mutation").exists())
            finally:
                for process in workers:
                    if process.poll() is None:
                        process.kill()
                    process.communicate(timeout=10)

    def test_failed_publication_preserves_previous_snapshot(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            state.save_json(root, "prs.json", [1])
            with patch.object(state.Path, "replace", side_effect=OSError("injected failure")):
                with self.assertRaises(OSError):
                    state.save_json(root, "prs.json", [2])
            self.assertEqual(state.load_json(root, "prs.json", None), [1])
            self.assertEqual(sorted(p.name for p in root.iterdir()), ["prs.json"])

    def test_missing_and_corrupt_are_not_equivalent(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.assertEqual(state.load_json(root, "prs.json", []), [])
            (root / "prs.json").write_text("{", encoding="utf-8")
            with self.assertRaises(json.JSONDecodeError):
                state.load_json(root, "prs.json", [])

    def test_lock_timeout_preserves_other_owner_and_exception_releases_own_lock(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with state.mutation(root):
                with self.assertRaises(TimeoutError):
                    with state.mutation(root, timeout=0):
                        self.fail("second mutation admitted")
                self.assertTrue((root / ".fake-gh-mutation").is_dir())
            self.assertFalse((root / ".fake-gh-mutation").exists())
            with self.assertRaisesRegex(RuntimeError, "fault"):
                with state.mutation(root):
                    raise RuntimeError("fault")
            with state.mutation(root, timeout=0):
                pass


if __name__ == "__main__":
    unittest.main()
