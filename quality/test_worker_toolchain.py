"""Policy checks parallel to the private worker's real Linux I/O tests."""
import importlib.util
import json
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "src/sh/private/toolchain.py"
SPEC = importlib.util.spec_from_file_location("private_toolchain", SCRIPT)
policy = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(policy)


def version(tool):
    return (policy.VERSIONS[tool] + "\n").encode()


class WorkerToolchain(unittest.TestCase):
    def assert_rejected(self, files):
        with patch.object(policy, "read_regular", side_effect=lambda name, limit: files.get(name)), \
                patch.object(subprocess, "run") as process:
            with self.assertRaisesRegex(SystemExit, "Private worker requires"):
                policy.main()
            process.assert_not_called()

    def test_requirements_fail_before_tool_launch(self):
        for text in ("[]", "null", '{"engines":[]}', '{"engines":{"node":null}}',
                     '{"engines":{"node":"24","node":"24"}}', '{"other":1e9999}',
                     '{"other":NaN}', '{"engines":{"node":"24\\n"}}',
                     '{"packageManager":1}', '{"packageManager":"pnpm"}',
                     '{"packageManager":"pnpm@12.30.1"}', '{"packageManager":"PNPM@12.31.0"}',
                     '{"packageManager":"pnpm@12.31.0+sha512.invalid"}',
                     '{"devEngines":{"runtime":[]}}', '{"devEngines":{"runtime":null}}',
                     '{"devEngines":{"runtime":{"name":"node","version":false}}}',
                     '{"devEngines":{"packageManager":{"name":"node"}}}',
                     json.dumps({"engines": {"node": "2" * 257}}),
                     json.dumps({"devEngines": {"runtime": [{"name": "node", "version": "*"}] * 33}})):
            with self.subTest(text=text):
                self.assert_rejected({"package.json": text})
        for name in (".node-version", ".nvmrc"):
            for value in ("", " ", "# comment", "24\n24", "latest", "24;id", "v24.0.-1", "24.0.0.1"):
                with self.subTest(name=name, value=value):
                    self.assert_rejected({name: value})

    def test_every_manifest_reaches_the_image_runtime_in_isolation(self):
        for pin in sorted(policy.PINS):
            files = {".node-version": "v24.24.0 # locked", ".nvmrc": "# CI\n24",
                     "package.json": json.dumps({"packageManager": pin,
                         "engines": {"node": "^24.0", "yarn": "1.22.22"},
                         "devEngines": {"packageManager": [{"name": "pnpm", "version": "12.31.0"}],
                                        "runtime": {"name": "node", "version": ">=24 <25"}}})}
            with self.subTest(pin=pin), \
                    patch.object(policy, "read_regular", side_effect=lambda name, limit: files.get(name)), \
                    patch.object(subprocess, "run") as process:
                process.side_effect = [None] + [subprocess.CompletedProcess([], 0, version(tool))
                                                for tool in ("npm", "pnpm", "yarn")]
                policy.main()
                self.assertEqual(len(process.call_args_list), 4)
                runtime, *managers = process.call_args_list
                self.assertEqual(runtime.args[0][:2], ["/usr/local/bin/node", "-e"])
                versions, required = json.loads(runtime.kwargs["input"])
                self.assertEqual(versions, {"node": "24.24.0", "npm": "12.2.3",
                                            "pnpm": "12.31.0", "yarn": "1.22.22"})
                self.assertCountEqual(required, [["node", "24.24.0"], ["node", "24"],
                    ["node", "^24.0"], ["yarn", "1.22.22"], ["node", ">=24 <25"], ["pnpm", "12.31.0"]])
                for name, call in zip(("npm", "pnpm", "yarn"), managers):
                    self.assertEqual(call.args[0], [f"/usr/local/bin/{name}", "--version"])
                for call in process.call_args_list:
                    self.assertEqual(call.kwargs["cwd"], "/")
                    self.assertEqual(call.kwargs["env"], {
                        "PATH": "/usr/local/bin:/usr/bin:/bin", "HOME": "/nonexistent",
                        "pnpm_config_pm_on_fail": "error", "pnpm_config_offline": "true"})
                    self.assertIs(call.kwargs["check"], True)
                    self.assertEqual(call.kwargs["timeout"], 15)

    def test_tool_error_and_unexpected_version_are_fatal_even_without_a_manifest(self):
        for responses in ([subprocess.TimeoutExpired("node", 15)], [subprocess.CalledProcessError(1, "node")],
                          [None, subprocess.CompletedProcess([], 0, b"12.2.3\ndifferent\n")],
                          [None, subprocess.CompletedProcess([], 0, version("npm")),
                           subprocess.CompletedProcess([], 0, b"12.30.1\n")]):
            with patch.object(policy, "read_regular", return_value=None), \
                    patch.object(subprocess, "run", side_effect=responses), \
                    self.assertRaisesRegex(SystemExit, "Private worker requires"):
                policy.main()


    def test_only_the_expected_tool_and_fixed_reason_reach_the_diagnostic(self):
        prefix = "Private worker requires compatible Node and pnpm versions and verified project metadata"
        tools = ("node", "npm", "pnpm", "yarn")
        for index, tool in enumerate(tools):
            for fault, reason in (
                (subprocess.TimeoutExpired("untrusted", 15, stderr=b"private"), "timed out"),
                (subprocess.CalledProcessError(75, "untrusted", stderr=b"private"), "check failed"),
                (OSError("private"), "unavailable"),
            ):
                responses = [None] + [subprocess.CompletedProcess([], 0, version(name))
                                      for name in tools[1:]]
                responses[index] = fault
                with self.subTest(tool=tool, reason=reason), \
                        patch.object(policy, "read_regular", return_value=None), \
                        patch.object(subprocess, "run", side_effect=responses) as process, \
                        self.assertRaises(SystemExit) as failure:
                    policy.main()
                self.assertEqual(str(failure.exception), f"{prefix} ({tool} {reason})")
                self.assertEqual(process.call_count, index + 1)
                for call in process.call_args_list:
                    self.assertEqual(call.kwargs["stderr"], subprocess.DEVNULL)
                    self.assertEqual(call.kwargs["timeout"], 15)
                self.assertEqual(process.call_args_list[0].kwargs["stdout"], subprocess.DEVNULL)

    def test_distinguishes_project_metadata_and_manager_version_violations(self):
        with patch.object(policy, "read_regular", return_value="[]"), \
                patch.object(subprocess, "run") as process, \
                self.assertRaisesRegex(SystemExit, r"\(project metadata invalid\)$"):
            policy.main()
        process.assert_not_called()
        with patch.object(policy, "read_regular", return_value=None), \
                patch.object(subprocess, "run", side_effect=[
                    None, subprocess.CompletedProcess([], 0, b"private\n")]), \
                self.assertRaisesRegex(SystemExit, r"\(npm version mismatch\)$"):
            policy.main()
