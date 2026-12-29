import contextlib
import copy
import io
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import local_acceptance as local


SHA = "a" * 40
EXECUTABLE = {"asset": "apollo-office-linux-x64", "v": "0.10.16", "source_commit": SHA,
              "size": 73, "sha256": "c" * 64}


def rust_run(*names, output=""):
    count = len(names)
    return (f"running {count} test{'s' if count > 1 else ''}\n" + output
            + "".join(f"test {name} ... ok\n" for name in names)
            + f"test result: ok. {count} passed; 0 failed; 0 ignored; 0 measured; "
              "1339 filtered out; finished in 0.01s\n\n")


RELEASE_LOG = f"{EXECUTABLE}\n" + rust_run(
    "ai::release_embedded_prompts_match_sources", "web::release_embedded_ui_matches_sources")
FIREFOX_LOG = rust_run("vpn::tests::tunnel_loss_rejects_live_and_future_logins",
                       output="APOLLO_VPN_BROWSER_COMPLETE\n")
SSH_LOG = rust_run("sh::t::real_ssh_worker_transport")
CHROMIUM_LOG = """Browser: /usr/bin/chromium
PASS: Chromium 1366,768 validou canvas, navegação e estado de agentes em repouso.
PASS: Chromium 1656,1146 validou canvas, navegação e estado de Fixer ativo.
Screenshot: /tmp/run/visual-reference/desktop-active.png (1656,1146)
PASS: Chromium 390,844 validou canvas, navegação e estado de agentes em repouso.
PASS: Chromium 390,844 validou canvas, navegação e estado de Fixer ativo.
Screenshot: /tmp/run/visual-reference/mobile-active.png (390,844)
PASS: private settings, approval and legacy controls at 1366px
PASS: private settings, approval and legacy controls at 390px
PASS: módulos, filtros, pipeline staged, produtividade e recursos.
"""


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

        def finish(_cmd, *, stdout, **_kwargs):
            stdout.write((SSH_LOG if Path(stdout.name).stem == "ssh" else FIREFOX_LOG).encode())

        with tempfile.TemporaryDirectory() as tmp:
            evidence, home = Path(tmp, "evidence"), Path(tmp, "home")
            evidence.mkdir()
            home.mkdir()
            with patch.object(local.sys, "platform", "linux"), \
                    patch.object(local.os, "getuid", return_value=1000, create=True), \
                    patch.object(local.os, "access", return_value=True), \
                    patch.object(local.Path, "home", return_value=home), \
                    patch.object(local.subprocess, "run", side_effect=finish) as run:
                for profile in ("ssh", "firefox"):
                    with patch.object(local.shutil, "which", return_value="found"):
                        local.run_profile(profile, evidence, source, "a" * 40)
            short, firefox = (Path(call.kwargs["env"]["RUNNER_TEMP"]) for call in run.call_args_list)
            self.assertEqual(firefox, evidence)
            self.assertEqual(short.parent, home)
            self.assertLess(len(str(short.relative_to(home))), 24)
            self.assertEqual(list(home.iterdir()), [])

    def test_verify_accepts_only_intact_evidence_of_the_same_run(self):
        sha = SHA
        with tempfile.TemporaryDirectory() as tmp:
            def run(attempt):
                def profile(name, directory, *_):
                    (directory / f"{name}.log").write_text(RELEASE_LOG)
                    return EXECUTABLE
                args = ["runner", "--sha", sha, "--pr", "7", "--evidence", tmp, "--profile", "release"]
                before = set(Path(tmp).iterdir())
                with patch.object(local.sys, "argv", args), patch.object(local, "check_checkout"), \
                        patch.object(local.sys, "platform", "linux"), \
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

    def evidence(self, profile):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        directory = Path(tmp.name)
        log = {"release": RELEASE_LOG, "chromium": CHROMIUM_LOG}.get(profile, FIREFOX_LOG)
        (directory / f"{profile}.log").write_text(log, encoding="utf-8")
        statuses = dict.fromkeys(local.PROFILES, "NOT_RUN")
        statuses[profile] = "PASS"
        report = dict(repository="croquete1/ApolloOffice", pr=7, sha=SHA, attempt=1,
                      platform="linux", machine="x86_64", profiles=statuses,
                      executable=dict(EXECUTABLE) if profile in ("release", "process") else None,
                      workflow_sha256=local.WORKFLOW_SHA256, finished="2026-12-01T04:30:00+00:00",
                      retain_until="2026-12-31T04:30:00+00:00", sha256=local.inventory(directory))
        return directory, report

    def verify(self, directory, report, profile):
        (directory / "manifest.json").write_text(json.dumps(report), encoding="utf-8")
        return local.verify_evidence(directory, [profile], sha=SHA, pr=7, repository="croquete1/ApolloOffice")

    def test_hashes_alone_do_not_prove_a_profile_ran(self):
        for profile in local.PROFILES:
            with self.subTest(profile=profile):
                directory, report = self.evidence(profile)
                (directory / f"{profile}.log").write_text("fixture", encoding="utf-8")
                report["sha256"] = local.inventory(directory)
                with self.assertRaises(ValueError):
                    self.verify(directory, report, profile)

    def test_verifier_rechecks_all_claimed_artifacts_including_unrequested_passes(self):
        directory, report = self.evidence("release")
        self.verify(directory, report, "release")
        for profile in ("chromium", "docker"):
            altered = copy.deepcopy(report)
            altered["profiles"][profile] = "PASS"
            with self.subTest(profile=profile), self.assertRaises(ValueError):
                self.verify(directory, altered, "release")

    def test_workflow_and_complete_build_identity_are_required(self):
        directory, report = self.evidence("release")
        self.verify(directory, report, "release")
        for change in (
            lambda r: r.update(workflow_sha256="b" * 64),
            lambda r: r.update(attempt=True),
            lambda r: r.update(attempt=0),
            lambda r: r.update(platform="win32"),
            lambda r: r.update(machine=""),
            lambda r: r.update(finished="2026-12-01T04:30:00", retain_until="2026-12-31T04:30:00"),
            lambda r: r["profiles"].pop("docker"),
            lambda r: r["profiles"].update(docker="SKIP"),
            lambda r: r["profiles"].update(other="PASS"),
            lambda r: r.update(executable={"source_commit": SHA}),
            lambda r: r["executable"].update(size=True),
            lambda r: r["executable"].update(size=0),
            lambda r: r["executable"].update(sha256="invalid"),
            lambda r: r["executable"].update(sha256="d" * 64),
            lambda r: r["executable"].update(size=74),
            lambda r: r["executable"].update(v="0.10.17"),
            lambda r: r["executable"].update(asset="apollo-office-windows-x64.exe"),
            lambda r: r["executable"].update(v="unversioned"),
        ):
            altered = copy.deepcopy(report)
            change(altered)
            with self.subTest(altered=altered), self.assertRaises(ValueError):
                self.verify(directory, altered, "release")

    def test_invalid_manifest_is_rejected_without_a_traceback(self):
        directory, _ = self.evidence("firefox")
        args = ["runner", "--sha", SHA, "--pr", "7", "--evidence", str(directory),
                "--profile", "firefox", "--verify"]
        for value in ([], 1, {"profiles": None}):
            (directory / "manifest.json").write_text(json.dumps(value), encoding="utf-8")
            with self.subTest(value=value), patch.object(local.sys, "argv", args):
                self.assertEqual(local.main(), 1)

    def test_chromium_rejects_workflow_drift_before_launch(self):
        source = (local.ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as tmp, patch.object(local.subprocess, "run") as run:
            with self.assertRaisesRegex(ValueError, "Workflow changed"):
                local.run_profile("chromium", Path(tmp), source + "\n", SHA)
            run.assert_not_called()

    def test_rust_receipts_reject_contradictory_or_partial_runs_even_after_rehashing(self):
        for profile, good in (("release", RELEASE_LOG), ("firefox", FIREFOX_LOG), ("ssh", SSH_LOG)):
            directory, report = self.evidence(profile)
            log = directory / f"{profile}.log"
            for text in (good, good.replace("test result: ok.", "test result: FAILED."),
                         good.replace("0 ignored", "1 ignored"), good.split("test result:")[0],
                         good.replace("running ", "missing "), good + "test result: FAILED.\n",
                         good.replace("running ", "test other ... FAILED\nrunning ")):
                log.write_text(text, encoding="utf-8")
                report["sha256"] = local.inventory(directory)
                report["sha256"].pop("manifest.json", None)
                with self.subTest(profile=profile, transcript=text):
                    if text == good:
                        self.verify(directory, report, profile)
                    else:
                        with self.assertRaises(ValueError):
                            self.verify(directory, report, profile)

    def test_docker_requires_the_five_distinct_ordered_transport_results(self):
        names = ["sh::t::real_docker_" + case for case in (
            "worker_lifecycle", "untrusted_repositories_are_isolated", "private_workers",
            "image_migration_preserves_worker_data", "jobs_get_no_credentials_and_stop_with_their_transport")]
        directory, _ = self.evidence("docker")
        for order in (names, names[::-1], names[:-1], names + names[:1]):
            data = "".join(rust_run(name) for name in order)
            (directory / "docker.log").write_text(data, encoding="utf-8")
            if order == names:
                local.check_log(directory, "docker")
            else:
                with self.assertRaises(ValueError):
                    local.check_log(directory, "docker")

    def test_process_receipts_are_unique_and_cover_every_suite(self):
        import ci_process_acceptance as ci

        def finish(_root, _binary, logs, name, _seconds):
            log = logs / name
            log.write_bytes(f"fixture output\nAPOLLO_CI_PROCESS_COMPLETE {name}\n".encode())
            return name, 0, 0.01, log

        directory, report = self.evidence("process")
        # Exercise the actual grouping, replay and summary on both platforms.
        with tempfile.TemporaryDirectory() as logs, contextlib.redirect_stdout(io.StringIO()) as out, \
                patch.object(ci, "open_regular_log", side_effect=lambda path, mode: path.open(mode)):
            self.assertEqual(ci.run_all(None, None, Path(logs), execute=finish), 0)
        good = out.getvalue()
        marker = f"APOLLO_CI_PROCESS_COMPLETE {ci.LANES[0][0][0]}\n"
        for text in (good, marker + good, good.split("CI process acceptance:")[0], good.replace(marker, ""),
                     good.replace(marker, marker * 2), good.replace(marker, marker + "extra\n"),
                     good.replace("exit=0", "exit=1", 1), good.replace("::endgroup::", "", 1),
                     good.replace("::stop-commands::", "::broken::", 1)):
            (directory / "process.log").write_text(text, encoding="utf-8")
            report["sha256"] = local.inventory(directory)
            report["sha256"].pop("manifest.json", None)
            if text == good:
                self.verify(directory, report, "process")
            else:
                with self.assertRaises(ValueError):
                    self.verify(directory, report, "process")

    def test_process_rechecks_the_exact_executable_after_success(self):
        source = (local.ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(local.sys, "platform", "linux"), \
                patch.object(local.os, "getuid", return_value=1000, create=True), \
                patch.object(local, "check_log"), patch.object(local.subprocess, "run") as run, \
                patch.object(local, "release_identity", side_effect=[
                    EXECUTABLE, {**EXECUTABLE, "sha256": "b" * 64}]):
            with self.assertRaisesRegex(ValueError, "Executable changed"):
                local.run_profile("process", Path(tmp), source, SHA)
            run.assert_called_once()

    def test_chromium_replays_the_complete_ordered_run_even_with_two_valid_captures(self):
        from test_browser_smoke import rgb_png

        directory, report = self.evidence("chromium")
        shots = directory / "visual-reference"
        shots.mkdir()
        (shots / "desktop-active.png").write_bytes(rgb_png(1656, 1146))
        (shots / "mobile-active.png").write_bytes(rgb_png(390, 844))

        def replay(transcript):
            (directory / "chromium.log").write_bytes(transcript.encode("utf-8"))
            report["sha256"] = local.inventory(directory)
            report["sha256"].pop("manifest.json", None)
            self.verify(directory, report, "chromium")

        replay(CHROMIUM_LOG)
        windows_log = CHROMIUM_LOG.replace("/usr/bin/chromium", "C:/Program Files/Chrome/chrome.exe")
        replay(windows_log.replace("/tmp/run/", "C:/Test Run/").replace("/", "\\").replace("\n", "\r\n"))
        lines = CHROMIUM_LOG.splitlines(keepends=True)
        for damaged in (lines[-1], CHROMIUM_LOG + "FAIL: Chromium\n",
                        "".join(lines[:4] + lines[7:]), "".join(lines[:3] + lines[1:]),
                        "".join(lines[:7] + [lines[8], lines[7], lines[9]]),
                        CHROMIUM_LOG.replace("(390,844)", "(1656,1146)"),
                        CHROMIUM_LOG.replace("mobile-active.png", "desktop-active.png"),
                        CHROMIUM_LOG.replace("/tmp/run/", "/tmp/another/", 1),
                        CHROMIUM_LOG.replace("Fixer ativo", "agentes em repouso"),
                        CHROMIUM_LOG.replace("Browser: /usr/bin/chromium", "FAIL: browser")):
            with self.subTest(damaged), self.assertRaises(ValueError):
                replay(damaged)

    def test_rehashed_wrong_size_screenshot_cannot_replace_the_capture(self):
        from test_browser_smoke import PNG

        directory, report = self.evidence("chromium")
        shots = directory / "visual-reference"
        shots.mkdir()
        for viewport in ("desktop", "mobile"):
            (shots / f"{viewport}-active.png").write_bytes(PNG)
        report["sha256"] = local.inventory(directory)
        with self.assertRaisesRegex(AssertionError, "dimensions"):
            self.verify(directory, report, "chromium")

    def test_worker_report_is_replayed_with_the_original_image_and_local_cve_records(self):
        from test_worker_release_gate import WorkerRelease
        import worker_advisories

        directory, _ = self.evidence("docker")
        folder = directory / "worker-trivy"
        fixture = WorkerRelease()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        fixture.capture(folder, 7.5)
        path = folder / "independent.json"
        original = json.loads(path.read_bytes())
        self.assertTrue(original["review_required"])
        with patch.object(worker_advisories, "open_advisory", side_effect=AssertionError("network")):
            local.check_artifacts(directory, "docker")
            for change in ({"review_required": []}, {"trivy_result_sha256": "0" * 64},
                           {"image_id": "sha256:" + "a" * 64}):
                path.write_text(json.dumps({**original, **change}), encoding="utf-8")
                with self.subTest(change=change), self.assertRaises(ValueError):
                    local.check_artifacts(directory, "docker")
            path.write_text(json.dumps(original), encoding="utf-8")
            next((folder / "cves").glob("*.json")).unlink()
            with self.assertRaises(ValueError):
                local.check_artifacts(directory, "docker")
