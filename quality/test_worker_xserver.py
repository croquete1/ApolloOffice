"""Exercise the Dockerfile download step offline. Only curl and the artifact are fixtures."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


NAME = "xorg-server-26.1.0.tar.xz"
PRIMARY = "https://xorg.freedesktop.org/archive/individual/xserver/" + NAME
SECONDARY = "https://distfiles.alpinelinux.org/distfiles/edge/" + NAME
CONTENT = b"expected"
CURL = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

log = Path("requests")
index = len(log.read_text().splitlines()) if log.exists() else 0
with log.open("a") as out:
    print(json.dumps(sys.argv[1:]), file=out)
code, status, body = json.loads(os.environ["REPLIES"])[index]
part = Path(sys.argv[-1])
if part.exists():
    raise RuntimeError("reused partial file")
part.write_bytes(body.encode())
print(status, end="")
sys.exit(code)
"""
OK = (0, "200", CONTENT.decode())


class XServerArchive(unittest.TestCase):
    def download(self, *replies):
        dockerfile = (Path(__file__).resolve().parents[1] / "src/worker.Dockerfile").read_text()
        self.assertEqual(dockerfile.count("RUN <<'X_SOURCE'\n"), 1)
        script = dockerfile.split("RUN <<'X_SOURCE'\n")[1].split("\nX_SOURCE\n")[0]
        self.assertIn("bytes=2890148\n", script)
        digest = "c6733ccc95bef576112c8df23ad76284352e339fefbdf60758376522db835f1c"
        self.assertIn("digest=" + digest + "\n", script)
        script = script.replace("bytes=2890148", f"bytes={len(CONTENT)}")
        script = script.replace(digest, hashlib.sha256(CONTENT).hexdigest())
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            curl = root / "curl"
            shell = "sh"
            env = {"REPLIES": json.dumps(replies)}
            if os.name == "nt":
                # Git for Windows is also the shell used by the desktop service.
                git = Path(shutil.which("git.exe")).resolve(strict=True)
                shell = str((git.parent.parent / "usr/bin/sh.exe").resolve(strict=True))
                env.update({"SystemRoot": os.environ["SystemRoot"], "PYTHON": sys.executable,
                            "MSYS2_ARG_CONV_EXCL": "*"})
                (root / "fixture.py").write_text(CURL, encoding="utf-8")
                curl.write_text('#!/bin/sh\nexec "$PYTHON" -I -S fixture.py "$@"\n', newline="\n")
                # Resolve only the test double and Git's bundled command-line tools.
                script = 'export PATH="$PWD:/usr/bin"\n' + script
            else:
                curl.write_text(CURL, newline="\n")
                env["PATH"] = directory + os.pathsep + os.defpath
            curl.chmod(0o700)
            result = subprocess.run(
                [shell, "-c", script], cwd=root, timeout=10, env=env,
                text=True, capture_output=True, check=False,
            )
            calls = [json.loads(row) for row in (root / "requests").read_text().splitlines()]
            self.assertEqual(len(calls), len(replies), result.stderr)
            for url, args in zip((PRIMARY, SECONDARY), calls):
                self.assertEqual(args, [
                    "-q", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "10",
                    "--max-time", "60", "--max-filesize", str(len(CONTENT)), "--fail", "--silent",
                    "--show-error", "--write-out", "%{http_code}", url, "-o", "server.part",
                ])
            archive = root / "server.tar.xz"
            if result.returncode:
                self.assertFalse(archive.exists())
            else:
                self.assertEqual(archive.read_bytes(), CONTENT)
                self.assertFalse((root / "server.part").exists())
            return result

    def test_primary_and_transport_failure(self):
        self.assertEqual(self.download(OK).returncode, 0)
        for failure in [(28, "000", "partial"), (22, "503", ""), (18, "200", "partial")]:
            with self.subTest(failure=failure):
                res = self.download(failure, OK)
                self.assertEqual(res.returncode, 0, res.stderr)
                self.assertIn("APOLLO_XSERVER_UNAVAILABLE", res.stderr)
        failed = self.download((28, "000", ""), (22, "404", ""))
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("APOLLO_XSERVER_SOURCES_EXHAUSTED", failed.stderr)

    def test_no_retry_after_integrity_tls_or_unexpected_response(self):
        for failure in [(0, "200", "modified"), (0, "200", "short"), (60, "000", ""),
                        (63, "200", "oversized"), (0, "301", "expected"), (0, "206", "expected")]:
            for previous in [(), ((28, "000", "partial"),)]:
                with self.subTest(failure=failure, previous=previous):
                    res = self.download(*previous, failure)
                    self.assertNotEqual(res.returncode, 0)
                    self.assertIn("APOLLO_XSERVER_" + ("INTEGRITY" if failure[0] == 0 else "DOWNLOAD")
                                  + "_FAILED", res.stderr)
