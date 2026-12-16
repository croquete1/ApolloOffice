"""Exercise the CI SSH launcher without root, a server, or a network namespace."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
LAUNCHER = ROOT / "quality/ci_ssh_acceptance.sh"


@unittest.skipUnless(os.name == "posix" and os.getuid() != 0 and shutil.which("bash"),
                     "non-root POSIX fixture")
class SshAcceptanceTests(unittest.TestCase):
    def run_launcher(self, *, config=True, symlink=False, status=0):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            home = root / "home"
            temp = root / "temp"
            tools = root / "bin"
            for path in (home, temp, tools):
                path.mkdir()
            ssh = home / ".ssh"
            if symlink:
                ssh.symlink_to(temp, target_is_directory=True)
            elif config:
                ssh.mkdir(mode=0o755)
                (ssh / "config").write_text("original\n", encoding="utf-8")
                (ssh / "config").chmod(0o640)
            keygen = tools / "ssh-keygen"
            keygen.write_text("#!/usr/bin/env python3\nimport sys\nfrom pathlib import Path\n"
                              "p=Path(sys.argv[sys.argv.index('-f')+1]); "
                              "p.write_text('private'); Path(str(p)+'.pub').write_text('public')\n")
            sudo = tools / "sudo"
            sudo.write_text("#!/usr/bin/env python3\nimport json, os, sys\nfrom pathlib import Path\n"
                            "args=sys.argv[1:]\n"
                            "with open(os.environ['CALLS'], 'a') as f: f.write(json.dumps(args)+'\\n')\n"
                            "if args[0]=='timeout':\n"
                            "    fixture=Path(args[15])\n"
                            "    assert (fixture/'.ssh/config').is_file()\n"
                            "    assert 'StrictHostKeyChecking yes' in (fixture/'.ssh/config').read_text()\n"
                            "    assert 'ListenAddress 127.0.0.1' in (fixture/'sshd_config').read_text()\n"
                            "    sys.exit(int(os.environ['STATUS']))\n")
            for path in (keygen, sudo):
                path.chmod(0o700)
            calls = root / "calls.jsonl"
            env = dict(os.environ, HOME=str(home), RUNNER_TEMP=str(temp),
                       PATH=str(tools) + os.pathsep + os.environ["PATH"],
                       CALLS=str(calls), STATUS=str(status), SSH_AGENT_PID="123456",
                       SSH_AUTH_SOCK="/not-owned-agent", GH_TOKEN="synthetic-test-secret")
            result = subprocess.run(["bash", str(LAUNCHER)], env=env, capture_output=True,
                                    text=True, timeout=15)
            observed = [json.loads(line) for line in calls.read_text().splitlines()] if calls.exists() else []
            self.assertEqual(list(temp.iterdir()), [])
            if symlink:
                self.assertTrue(ssh.is_symlink())
            elif config:
                self.assertEqual((ssh / "config").read_text(), "original\n")
                self.assertEqual((ssh / "config").stat().st_mode & 0o777, 0o640)
                self.assertEqual(ssh.stat().st_mode & 0o777, 0o755)
            else:
                self.assertFalse(ssh.exists())
            return result, observed

    def test_namespace_invocation_preserves_config_and_ignores_ambient_agent(self):
        result, calls = self.run_launcher()
        self.assertEqual(result.returncode, 0, result.stderr)
        invocation = calls[-1]
        self.assertEqual(invocation[:13], ["timeout", "--kill-after=10s", "600s",
                         "unshare", "--net", "--pid", "--fork", "--kill-child",
                         "--mount", "--propagation", "private", "--mount-proc", "--"])
        self.assertEqual(invocation[13:15], ["bash", str(ROOT / "quality/ci_ssh_namespace.sh")])
        self.assertEqual(invocation[17:19], [str(os.getuid()), str(os.getgid())])
        self.assertNotIn("123456", invocation)
        self.assertNotIn("/not-owned-agent", invocation)
        self.assertNotIn("synthetic-test-secret", invocation)
        self.assertFalse(any(call[0] == "kill" for call in calls))

    def test_namespace_failure_is_propagated_and_owned_paths_are_removed(self):
        for status in (7, 124, 137):
            with self.subTest(status=status):
                result, calls = self.run_launcher(config=False, status=status)
                self.assertEqual(result.returncode, status, result.stderr)
                self.assertEqual(calls[-1][0], "timeout")

    def test_symlink_is_rejected_without_privileged_operations(self):
        result, calls = self.run_launcher(symlink=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(calls, [])

    def test_namespace_retains_real_transport_and_positive_control(self):
        source = (ROOT / "quality/ci_ssh_namespace.sh").read_text()
        self.assertIn('mount --bind "$fixture/.ssh" "$home/.ssh"', source)
        self.assertIn('ip link set lo up', source)
        self.assertIn('setpriv --reuid "$uid" --regid "$gid" --clear-groups -- env -i', source)
        self.assertIn('ssh-agent -a "$SSH_AUTH_SOCK"', source)
        self.assertIn('test "$NPM_TOKEN" = apollo-synthetic-npm', source)
        self.assertIn('quality/run_required_rust_test.sh sh::t::real_ssh_worker_transport', source)


if __name__ == "__main__":
    unittest.main()
