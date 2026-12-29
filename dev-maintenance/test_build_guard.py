from pathlib import Path
import os
import subprocess
import sys
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import patch

import build_guard as m


class GuardTests(unittest.TestCase):
    def test_lock_excludes_other_process_and_releases(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "guard.lock"
            child = "import sys; from pathlib import Path; import build_guard as g;\ntry:\n with g.exclusive(Path(sys.argv[1])): pass\nexcept g.Busy: sys.exit(75)"
            def run():
                return subprocess.run([sys.executable, "-B", "-c", child, str(path)], cwd=Path(m.__file__).parent, check=False).returncode
            with m.exclusive(path):
                self.assertEqual(run(), 75)
            self.assertEqual(run(), 0)
            self.assertTrue(path.is_file())

    def test_lock_releases_after_exception(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "guard.lock"
            with self.assertRaises(RuntimeError):
                with m.exclusive(path):
                    raise RuntimeError("failed")
            with m.exclusive(path):
                self.assertTrue(path.exists())

    def test_low_space_blocks_dispatch(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {"LOCALAPPDATA": tmp}), patch.object(m.shutil, "disk_usage", return_value=SimpleNamespace(free=24*m.m.GB)), patch.object(m.m, "run_job") as run:
            with self.assertRaises(m.Busy):
                m.guarded_run(Path(tmp), "apollo", ["unused"])
            run.assert_not_called()

    def test_eligible_command_runs_with_lock(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {"LOCALAPPDATA": tmp}), patch.object(m.shutil, "disk_usage", return_value=SimpleNamespace(free=26*m.m.GB)), patch.object(m.m, "run_job", return_value=7) as run:
            self.assertEqual(m.guarded_run(Path(tmp), "obdium", ["unused"]), 7)
            run.assert_called_once()

    def test_admission_checks_both_volumes_at_exact_threshold(self):
        # The checkout and managed job directory can be on different volumes.
        # Neither the larger free space nor just one of the two is sufficient.
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {"LOCALAPPDATA": tmp}):
            repo = Path(tmp) / "checkout"
            repo.mkdir()
            managed = m.m.scope(repo, "apollo")
            managed.mkdir(parents=True)
            # Contract: 25 decimal GB, independent of the production constant.
            threshold = 25_000_000_000
            for checkout_free, managed_free, allowed in (
                (threshold - 1, threshold + 1, False),
                (threshold + 1, threshold - 1, False),
                (threshold, threshold + 1, True),
                (threshold + 1, threshold, True),
                (threshold, threshold, True),
            ):
                with self.subTest(checkout=checkout_free, managed=managed_free):
                    free = {repo: checkout_free, managed: managed_free}
                    with (
                        patch.object(m.shutil, "disk_usage", side_effect=lambda path: SimpleNamespace(free=free[path])) as usage,
                        patch.object(m.m, "run_job", return_value=7) as run,
                    ):
                        if allowed:
                            self.assertEqual(m.guarded_run(repo, "apollo", ["unused"]), 7)
                            run.assert_called_once_with(managed, ["unused"])
                        else:
                            with self.assertRaises(m.Busy):
                                m.guarded_run(repo, "apollo", ["unused"])
                            run.assert_not_called()
                        self.assertCountEqual([call.args[0] for call in usage.call_args_list], [repo, managed])

    def test_guarded_dispatch_holds_lock_until_return(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.dict(os.environ, {"LOCALAPPDATA": tmp}),
            patch.object(m.shutil, "disk_usage", return_value=SimpleNamespace(free=26 * m.m.GB)),
        ):
            path = m.lock_path()
            child = (
                "import sys; from pathlib import Path; import build_guard as g;\n"
                "try:\n with g.exclusive(Path(sys.argv[1])): pass\n"
                "except g.Busy: sys.exit(75)"
            )

            def contender():
                return subprocess.run(
                    [sys.executable, "-B", "-c", child, str(path)],
                    cwd=Path(m.__file__).parent, check=False, timeout=10,
                ).returncode

            def dispatch(root, command):
                self.assertEqual(contender(), 75)
                return 7

            with patch.object(m.m, "run_job", side_effect=dispatch) as run:
                self.assertEqual(m.guarded_run(Path(tmp), "apollo", ["unused"]), 7)
                run.assert_called_once()
            self.assertEqual(contender(), 0)
            self.assertTrue(path.is_file())


if __name__ == "__main__":
    unittest.main()
