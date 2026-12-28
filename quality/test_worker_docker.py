"""The scan and its acceptance probes may only use the selected local daemon."""
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import worker_docker as local
from worker_node_acceptance import docker_inspect
from worker_security_gate import docker


class LocalDocker(unittest.TestCase):
    def setUp(self):
        clean = patch.dict(os.environ, {k: os.environ[k] for k in ("TEMP", "TMP", "SYSTEMROOT", "WINDIR")
                                        if k in os.environ}, clear=True)
        clean.start()
        self.addCleanup(clean.stop)
        self.work = tempfile.TemporaryDirectory()
        self.addCleanup(self.work.cleanup)
        self.root = Path(self.work.name).resolve()
        self.tool = self.root / ("docker.exe" if os.name == "nt" else "docker")
        self.tool.write_bytes(b"fixture")
        self.tool.chmod(0o755)
        os.environ["PATH"] = "." + os.pathsep + str(self.root)

    @patch("subprocess.run")
    def test_rejects_remote_context_and_unprotected_client_before_launch(self, process):
        for key, value in (("DOCKER_CONTEXT", "alternate"), ("DOCKER_HOST", "tcp://localhost:2375"),
                           ("DOCKER_HOST", "unix:///run/user/other/docker.sock"),
                           ("APOLLO_OFFICE_DOCKER", "docker"), ("APOLLO_OFFICE_DOCKER", ""),
                           ("APOLLO_OFFICE_DOCKER", str(self.root / "missing"))):
            with self.subTest(key=key, value=value), patch.dict(os.environ, {key: value}):
                with self.assertRaises(ValueError):
                    docker("version")
                with self.assertRaises(ValueError):
                    docker_inspect("info")
        self.assertFalse(local.protected(self.root))
        if os.name == "nt":
            cmd = self.root / "docker.cmd"
            cmd.write_bytes(b"fixture")
            self.assertFalse(local.protected(cmd))
        else:
            link = self.root / "linked"
            link.symlink_to(self.tool)
            self.assertFalse(local.protected(link))
            for mode in (0o6755, 0o775, 0o757, 0o644):
                self.tool.chmod(mode)
                self.assertFalse(local.protected(self.tool))
        process.assert_not_called()

    def test_scanner_keeps_host_and_settings_separate(self):
        os.environ.update(HTTPS_PROXY="must-not-copy", DOCKER_CONFIG="not-a-config",
                          DOCKER_AUTH_CONFIG="must-not-copy", GITHUB_TOKEN="not-a-token",
                          BUILDKIT_HOST="not-a-host", HOME="not-a-home")
        endpoint = "npipe:////./pipe/docker_engine" if os.name == "nt" else "unix:///var/run/docker.sock"
        checks = []

        def observe(args, **options):
            self.assertEqual(args[:2], [str(self.tool), "--host=" + endpoint])
            self.assertEqual(args[3:], ["image", "inspect", "example"])
            path = Path(args[2].removeprefix("--config="))
            self.assertEqual(json.loads((path / "config.json").read_bytes()),
                             {"auths": {"https://index.docker.io/v1/": {}}})
            env = options["env"]
            self.assertEqual(env["HOME"], str(path))
            self.assertFalse(set(env) & {"HTTPS_PROXY", "DOCKER_CONFIG", "DOCKER_AUTH_CONFIG",
                                         "GITHUB_TOKEN", "BUILDKIT_HOST"})
            checks.append(path)
            raise RuntimeError("controlled failure")

        with patch("subprocess.run", side_effect=observe):
            for invoke in (docker, docker_inspect):
                with self.assertRaisesRegex(RuntimeError, "controlled failure"):
                    invoke("image", "inspect", "example")
        self.assertEqual(len(set(checks)), 2)
        self.assertTrue(all(not path.exists() for path in checks))

    def test_exact_rootless_endpoint_belongs_to_the_calling_user(self):
        if os.name == "nt":
            os.environ["DOCKER_HOST"] = "npipe:////./pipe/docker_engine"
            self.assertEqual(local.endpoint(), os.environ["DOCKER_HOST"])
            os.environ["DOCKER_HOST"] += "/other"
            with self.assertRaises(ValueError):
                local.endpoint()
            return
        os.environ["DOCKER_HOST"] = "unix:///run/user/12345/docker.sock"
        with patch("os.geteuid", return_value=12345):
            self.assertEqual(local.endpoint(), os.environ["DOCKER_HOST"])
        for uid in (0, 12346):
            with patch("os.geteuid", return_value=uid), self.assertRaises(ValueError):
                local.endpoint()
