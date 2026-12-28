"""Exercise the actual hosted CI Docker shell with simulated gate commands."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
NAME = "apollo-ci-123-2"
OVERRIDES = (
    "DOCKER_CONTEXT", "DOCKER_TLS", "DOCKER_TLS_VERIFY", "DOCKER_CERT_PATH",
    "DOCKER_API_VERSION", "DOCKER_AUTH_CONFIG", "BUILDX_BUILDER",
    "BUILDKIT_HOST", "BUILDKIT_TLS_DIR", "BUILDKIT_TLS_SERVER_NAME",
)

FAKE = r'''
import json
import os
from pathlib import Path
import sys

env = os.environ
config = Path(env["DOCKER_CONFIG"])
assert config.parent == Path(env["RUNNER_TEMP"])
assert config.name.startswith("apollo-docker.")
assert env["BUILDX_CONFIG"] == str(config / "buildx")
assert env["DOCKER_HOST"] == "unix:///var/run/docker.sock"
assert not any(key in env for key in json.loads(env["FIXTURE_OVERRIDES"]))
assert json.loads((config / "config.json").read_text()) == {
    "auths": {"https://index.docker.io/v1/": {}},
}
assert config.stat().st_mode & 0o077 == 0
assert (config / "config.json").stat().st_mode & 0o077 == 0
args = sys.argv[1:]
if args == ["quality/ci_docker_cleanup.py", "--preflight"]:
    assert "APOLLO_OFFICE_CI_DOCKER_PREFLIGHT" not in env
    stage = "preflight"
elif args == ["quality/ci_docker_cleanup.py"]:
    assert env["APOLLO_OFFICE_CI_DOCKER_PREFLIGHT"] == env["APOLLO_OFFICE_CONTAINER"]
    stage = "cleanup"
elif Path(sys.argv[0]).name == "docker":
    assert env["APOLLO_OFFICE_CI_DOCKER_PREFLIGHT"] == env["APOLLO_OFFICE_CONTAINER"]
    assert env["DOCKER_BUILDKIT"] == "1"
    assert args == ["build", "--progress", "plain", "--target", "nodebuild",
                    "--output", "type=cacheonly", "--file", "src/worker.Dockerfile", "src/worker"]
    stage = "nodebuild"
else:
    assert env["APOLLO_OFFICE_CI_DOCKER_PREFLIGHT"] == env["APOLLO_OFFICE_CONTAINER"]
    stage = args[-1]
with open(env["FIXTURE_TRACE"], "a") as out:
    out.write(json.dumps([stage, str(config)]) + "\n")
if stage == env.get("FIXTURE_FAIL"):
    sys.exit(7)
if stage == "cleanup" and env.get("FIXTURE_CLEANUP_FAIL"):
    sys.exit(8)
'''


@unittest.skipUnless(sys.platform.startswith("linux") and shutil.which("bash"), "Linux Bash gate")
class DockerEnvironmentTests(unittest.TestCase):
    def run_gate(self, failure="", cleanup_failure=False):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        block = workflow.split("      - name: Real Docker worker lifecycle (isolated hosted runner)\n", 1)[1]
        block = block.split("\n      - name: Real SSH worker transport", 1)[0]
        shell = block.split("        run: |\n", 1)[1]
        script = "\n".join(line[10:] for line in shell.splitlines())
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            inherited = root / "inherited"
            inherited.mkdir()
            original = inherited / "config.json"
            original.write_text('{"credsStore":"fixture-never-use"}')
            for command in ("python3", "bash", "docker"):
                stub = bin_dir / command
                stub.write_text("#!" + sys.executable + "\n" + FAKE)
                stub.chmod(0o700)
            trace = root / "trace"
            env = dict(os.environ, **{key: "fixture-override" for key in OVERRIDES})
            env.update(PATH=str(bin_dir) + os.pathsep + os.environ["PATH"],
                       RUNNER_TEMP=tmp, DOCKER_CONFIG=str(inherited),
                       BUILDX_CONFIG=str(inherited / "buildx"),
                       APOLLO_OFFICE_CONTAINER=NAME, APOLLO_OFFICE_REAL_DOCKER="1",
                       APOLLO_OFFICE_CI_DOCKER_PREFLIGHT="stale",
                       FIXTURE_OVERRIDES=json.dumps(OVERRIDES), FIXTURE_TRACE=str(trace),
                       FIXTURE_FAIL=failure, FIXTURE_CLEANUP_FAIL="1" if cleanup_failure else "")
            result = subprocess.run([shutil.which("bash"), "-c", script], env=env,
                                    capture_output=True, text=True, timeout=20)
            self.assertTrue(trace.exists(), result.stderr)
            rows = [json.loads(line) for line in trace.read_text().splitlines()]
            configs = {row[1] for row in rows}
            self.assertEqual(len(configs), 1)
            self.assertFalse(Path(configs.pop()).exists())
            self.assertEqual(original.read_text(), '{"credsStore":"fixture-never-use"}')
            return result.returncode, [row[0] for row in rows]

    def test_isolated_config_and_all_required_gates(self):
        status, stages = self.run_gate()
        self.assertEqual(status, 0)
        self.assertEqual(stages, [
            "preflight", "nodebuild", "sh::t::real_docker_worker_lifecycle",
            "sh::t::real_docker_untrusted_repositories_are_isolated",
            "sh::t::real_docker_private_workers",
            "quality/worker_node_acceptance.py",
            "quality/worker_security_gate.py",
            "quality/worker_advisories.py",
            "quality/worker_build_failure_acceptance.py",
            "sh::t::real_docker_image_migration_preserves_worker_data",
            "sh::t::real_docker_jobs_get_no_credentials_and_stop_with_their_transport",
            "cleanup",
        ])

    def test_preflight_failure_never_arms_daemon_cleanup(self):
        self.assertEqual(self.run_gate("preflight"), (7, ["preflight"]))

    def test_node_build_failure_never_attempts_the_worker(self):
        self.assertEqual(self.run_gate("nodebuild"), (7, ["preflight", "nodebuild", "cleanup"]))

    def test_security_gate_failure_stops_worker_replacement_and_runs_cleanup(self):
        stage = "quality/worker_security_gate.py"
        status, stages = self.run_gate(stage)
        self.assertEqual(status, 7)
        self.assertEqual(stages[-3:], ["quality/worker_node_acceptance.py", stage, "cleanup"])
        secondary = "quality/worker_advisories.py"
        status, stages = self.run_gate(secondary)
        self.assertEqual(status, 7)
        self.assertEqual(stages[-3:], [stage, secondary, "cleanup"])

    def test_gate_failure_preserves_status_even_if_cleanup_fails(self):
        gate = "sh::t::real_docker_worker_lifecycle"
        self.assertEqual(self.run_gate(gate, cleanup_failure=True),
                         (7, ["preflight", "nodebuild", gate, "cleanup"]))

    def test_cleanup_failure_cannot_report_success(self):
        status, stages = self.run_gate(cleanup_failure=True)
        self.assertEqual(status, 1)
        self.assertEqual(stages[-1], "cleanup")


if __name__ == "__main__":
    unittest.main()
