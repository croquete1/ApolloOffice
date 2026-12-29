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
        self.assertTrue(local.shell_block(source, "process").startswith("python3 quality/ci_process_acceptance.py "))
        release = local.shell_block(source, "release")
        commands = ('export APOLLO_OFFICE_BUILD_COMMIT="$GITHUB_SHA"', "cargo build --release --locked",
                    "quality/check_release_identity.py target/release/apollo-office ", "release_embedded_")
        positions = [release.index(command) for command in commands]
        self.assertEqual(positions, sorted(positions))

    def test_every_workflow_step_has_a_class(self):
        source = (local.ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        self.assertEqual(local.workflow_steps(source), list(local.COVERAGE))
        for extra in ("      - name: New gate\n        run: true\n", "      - uses: some/action@v1\n"):
            self.assertNotEqual(local.workflow_steps(source + extra), list(local.COVERAGE))
        with self.assertRaises(ValueError):
            local.workflow_steps(source + "      - run: true\n")
        for names in local.STEPS.values():
            for name in (names,) if isinstance(names, str) else names:
                self.assertIn(name, local.COVERAGE)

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
        for profile in ("docker", "ssh", "process"):
            args = ["runner", "--sha", "a" * 40, "--evidence", ".", "--profile", profile]
            with patch.object(local.sys, "argv", args), patch.object(local, "run_profile") as run:
                with self.assertRaises(SystemExit) as exc:
                    local.main()
                self.assertEqual(exc.exception.code, 2)
                run.assert_not_called()

    def test_executable_of_another_commit_never_reaches_process_tests(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(local.sys, "platform", "linux"), \
                patch.object(local.os, "getuid", return_value=1000, create=True), \
                patch.object(local, "release_identity", side_effect=ValueError("identity")), \
                patch.object(local.subprocess, "run") as run:
            with self.assertRaisesRegex(ValueError, "identity"):
                local.run_profile("process", Path(tmp), "", "a" * 40)
            run.assert_not_called()

    def test_ssh_uses_a_short_private_folder_outside_the_evidence(self):
        source = (local.ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as tmp:
            evidence, home = Path(tmp, "evidence"), Path(tmp, "home")
            evidence.mkdir()
            home.mkdir()
            with patch.object(local.sys, "platform", "linux"), \
                    patch.object(local.os, "getuid", return_value=1000, create=True), \
                    patch.object(local.os, "access", return_value=True), \
                    patch.object(local.Path, "home", return_value=home), \
                    patch.object(local.subprocess, "run") as run:
                for profile in ("ssh", "firefox"):
                    with patch.object(local.shutil, "which", return_value="found"):
                        local.run_profile(profile, evidence, source, "a" * 40)
            short, firefox = (Path(call.kwargs["env"]["RUNNER_TEMP"]) for call in run.call_args_list)
            self.assertEqual(firefox, evidence)
            for key in ("CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG"):
                self.assertIn(f"      {key}: line-tables-only\n", source)
                for call in run.call_args_list:
                    self.assertEqual(call.kwargs["env"][key], "line-tables-only")
            self.assertEqual(short.parent, home)
            self.assertLess(len(str(short.relative_to(home))), 24)
            self.assertEqual(list(home.iterdir()), [])

    def test_verify_accepts_only_intact_evidence_of_the_same_run(self):
        sha = "a" * 40
        with tempfile.TemporaryDirectory() as tmp:
            def run(attempt):
                def profile(name, directory, *_):
                    (directory / f"{name}.log").write_text("evidence")
                args = ["runner", "--sha", sha, "--pr", "7", "--evidence", tmp, "--profile", "release"]
                before = set(Path(tmp).iterdir())
                with patch.object(local.sys, "argv", args), patch.object(local, "check_checkout"), \
                        patch.object(local, "release_identity", return_value={"source_commit": sha}), \
                        patch.object(local, "run_profile", side_effect=profile):
                    self.assertEqual(local.main(), 0)
                folder, = set(Path(tmp).iterdir()) - before
                report = local.verify_evidence(folder, ["release"], sha=sha, pr=7, attempt=attempt,
                                               repository="croquete1/ApolloOffice")
                self.assertTrue(report["platform"] and report["machine"])
                return folder

            folder = run(1)
            for bad in ({"sha": "b" * 40}, {"pr": 8}, {"attempt": 2}, {"repository": "other/repo"}):
                with self.subTest(bad), self.assertRaises(ValueError):
                    local.verify_evidence(folder, ["release"], **bad)
            with self.assertRaises(ValueError):
                local.verify_evidence(folder, ["release", "docker"])
            manifest = (folder / "manifest.json").read_text(encoding="utf-8")
            for old, new in ((f'"source_commit": "{sha}"', f'"source_commit": "{"b" * 40}"'),
                             ('"retain_until": "2', '"retain_until": "1')):
                (folder / "manifest.json").write_text(manifest.replace(old, new), encoding="utf-8")
                with self.subTest(old), self.assertRaises(ValueError):
                    local.verify_evidence(folder, ["release"])
            (folder / "manifest.json").write_text(manifest, encoding="utf-8")
            local.verify_evidence(folder, ["release"])
            for attempt, damage in enumerate((
                    lambda path: (path / "release.log").write_text("other"),
                    lambda path: (path / "release.log").unlink(),
                    lambda path: (path / "extra").write_text("x"),
                    lambda path: (path / "manifest.json").unlink()), 2):
                folder = run(attempt)
                damage(folder)
                with self.subTest(attempt), self.assertRaises(ValueError):
                    local.verify_evidence(folder, ["release"])
