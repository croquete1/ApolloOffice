"""Real Firefox against the TLS fixture, with an isolated CA and profile.

Run from the Rust TLS test. Only synthetic credentials cross the private pipe.
No TLS exceptions, global certificate changes or remote driver are needed.
"""

import contextlib
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import time


def require(condition, stage):
    if not condition:
        raise RuntimeError(stage)


def provision(profile, pem):
    """Build NSS trust in this new directory only. Never invoke Windows certutil."""
    label = "Apollo ephemeral test root"
    if sys.platform == "win32":
        # A local, pinned Linux test image supplies Mozilla's NSS utility.
        image = os.environ.get("APOLLO_TEST_NSS_IMAGE", "")
        require(re.fullmatch(r"sha256:[a-f0-9]{64}", image), "NSS image ID missing")
        config = profile.parent / "docker"
        config.mkdir()
        command = [
            "docker", "--config", str(config), "--host=npipe:////./pipe/docker_engine",
            "run", "--rm", "--pull=never", "--network=none", "--read-only",
            "--tmpfs=/db:rw,noexec,nosuid,nodev,size=8m,uid=1000,gid=1000,mode=0700",
            "--user=1000:1000", "--cap-drop=ALL", "--security-opt=no-new-privileges",
            "--memory=128m", "--pids-limit=32", "-i", image, "sh", "-ec",
            'certutil -N -d sql:/db --empty-password && '
            'certutil -A -a -n "$1" -t C,, -d sql:/db && cat /db/cert9.db',
            "nss", label,
        ]
        data = subprocess.run(command, input=pem, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL, check=True, timeout=30).stdout
        require(data.startswith(b"SQLite format 3\0") and len(data) <= 1024 * 1024, "NSS database")
        (profile / "cert9.db").write_bytes(data)
    else:
        db = "sql:" + str(profile)
        subprocess.run(["certutil", "-N", "-d", db, "--empty-password"],
                       stdin=subprocess.DEVNULL, check=True, timeout=10)
        subprocess.run(["certutil", "-A", "-a", "-n", label, "-t", "C,,", "-d", db],
                       input=pem, check=True, timeout=10)


def eventually(probe, stage, budget=20):
    end = time.monotonic() + budget
    while time.monotonic() < end:
        value = probe()
        if value:
            return value
        time.sleep(0.05)
    raise RuntimeError(stage)


class Driver:
    """The subset of Firefox Marionette protocol 3 used by this test."""

    def __init__(self, stream):
        self.stream = stream
        self.seq = 0
        greeting = self.receive()
        require(greeting.get("applicationType") == "gecko"
                and greeting.get("marionetteProtocol") == 3, "Marionette greeting")

    def receive(self):
        size = bytearray()
        while True:
            digit = self.stream.read(1)
            if digit == b":":
                break
            require(len(size) < 7 and digit.isdigit(), "Marionette frame")
            size.extend(digit)
        require(size and 0 < int(size) <= 2_000_000, "Marionette frame length")
        data = self.stream.read(int(size))
        require(len(data) == int(size), "incomplete Marionette frame")
        return json.loads(data)

    def call(self, operation, args=None, *, reject=None):
        self.seq += 1
        data = json.dumps([0, self.seq, operation, args or {}], ensure_ascii=True).encode()
        self.stream.write(str(len(data)).encode() + b":" + data)
        self.stream.flush()
        kind, seq, error, result = self.receive()
        require(kind == 1 and seq == self.seq, "Marionette sequence")
        if reject is not None:
            require(error and error.get("error") == reject, "missing " + reject)
            return None
        require(error is None, "Firefox " + operation)
        return result

    def execute(self, script, *args, asynchronous=False):
        name = "ExecuteAsyncScript" if asynchronous else "ExecuteScript"
        result = self.call("WebDriver:" + name, {
            "script": script, "args": list(args), "newSandbox": True, "sandbox": None,
        })
        return result["value"]


@contextlib.contextmanager
def browser(root, pem=None):
    profile = root / "profile"
    profile.mkdir(parents=True)
    if pem:
        provision(profile, pem)
    prefs = {
        "marionette.port": 0, "browser.shell.checkDefaultBrowser": False,
        "browser.startup.page": 0, "browser.startup.homepage": "about:blank",
        "browser.aboutwelcome.enabled": False, "browser.sessionstore.resume_from_crash": False,
        "datareporting.healthreport.uploadEnabled": False, "toolkit.telemetry.enabled": False,
        "signon.rememberSignons": False, "network.captive-portal-service.enabled": False,
        "network.connectivity-service.enabled": False, "network.trr.mode": 5,
        "network.proxy.type": 1, "network.proxy.no_proxies_on": "127.0.0.1,localhost",
        "network.proxy.http": "127.0.0.1", "network.proxy.http_port": 1,
        "network.proxy.ssl": "127.0.0.1", "network.proxy.ssl_port": 1,
        "security.enterprise_roots.enabled": False,
    }
    (profile / "user.js").write_text("".join(
        f"user_pref({json.dumps(k)}, {json.dumps(v)});\n" for k, v in prefs.items()
    ), encoding="ascii")
    exe = os.environ.get("APOLLO_TEST_FIREFOX", "")
    require(Path(exe).is_absolute() and Path(exe).is_file(), "absolute Firefox executable")
    env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "WINDIR", "LANG", "TMP", "TEMP")
           if k in os.environ}
    env.update(HOME=str(root), USERPROFILE=str(root), APPDATA=str(root),
               LOCALAPPDATA=str(root), MOZ_CRASHREPORTER_DISABLE="1")
    process = subprocess.Popen(
        [exe, "--headless", "--no-remote", "--profile", str(profile), "--marionette", "about:blank"],
        cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    try:
        def port():
            require(process.poll() is None, "Firefox exited during startup")
            file = profile / "MarionetteActivePort"
            if file.is_file():
                raw = file.read_bytes()
                if re.fullmatch(rb"[1-9][0-9]{3,4}\n?", raw) and 1024 <= int(raw) <= 65535:
                    return int(raw)
            return None

        address = ("127.0.0.1", eventually(port, "missing local Firefox port"))
        with socket.create_connection(address, timeout=15) as conn, conn.makefile("rwb") as stream:
            driver = Driver(stream)
            reply = driver.call("WebDriver:NewSession", {
                "capabilities": {"alwaysMatch": {"acceptInsecureCerts": False}}
            })
            caps = reply["capabilities"]
            require(caps["browserName"] == "firefox" and caps["acceptInsecureCerts"] is False
                    and os.path.samefile(caps["moz:profile"], profile), "Firefox profile or TLS policy")
            try:
                yield driver
            finally:
                with contextlib.suppress(Exception):
                    driver.call("Marionette:Quit", {"flags": ["eForceQuit"]})
    finally:
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


def exercise(driver, url, code):
    driver.call("WebDriver:Navigate", {"url": url + "/auth/vpn"})
    require(driver.execute("""
        const f = document.querySelector("form"), c = document.getElementById("c");
        if (!isSecureContext || location.origin !== arguments[0] || !c || !f ||
            c.type !== "password" || f.method !== "post" ||
            f.action !== location.origin + "/auth/vpn") return false;
        c.value = arguments[1];
        f.querySelector("button").click();
        return true;
    """, url, code), "trusted login page")
    eventually(lambda: driver.execute("""
        return location.pathname === "/" && isSecureContext &&
            document.readyState === "complete" && !!document.querySelector("canvas");
    """), "dashboard navigation")
    require(driver.execute("""
        const [code, done] = arguments;
        const replay = {method: "POST", headers: {"Content-Type": "application/x-www-form-urlencoded"},
                        body: "c=" + code};
        Promise.all([fetch("/api/state"), fetch("/auth/vpn", replay), fetch("/api/apitok")])
            .then(rs => done([document.cookie, ...rs.map(r => r.status)]), () => done([]));
    """, code, asynchronous=True) == ["", 200, 401, 403], "session, replay or local-only authorization")
    require(driver.execute("""
        const done = arguments[0], el = document.documentElement;
        const ws = new WebSocket("wss://" + location.host + "/api/ws");
        el.dataset.stream = "opening";
        ws.onclose = () => { el.dataset.stream = "closed"; };
        ws.onerror = () => done(false);
        ws.onmessage = e => {
            const frame = JSON.parse(e.data);
            if (el.dataset.stream === "opening") {
                el.dataset.stream = "open";
                done(frame !== null && typeof frame === "object");
            }
        };
    """, asynchronous=True), "no authenticated WSS frame")
    print("BROWSER_AUTHENTICATED", flush=True)
    require(sys.stdin.buffer.readline(64) == b"TUNNEL_CLOSED\n", "tunnel signal")
    eventually(lambda: driver.execute("""
        return document.documentElement.dataset.stream === "closed";
    """), "stale WSS connection", budget=8)
    require(driver.execute("""
        const done = arguments[0];
        fetch("/api/state").then(r => done(r.status), () => done(-1));
    """, asynchronous=True) == 403, "dashboard still available")


def main():
    request = json.loads(sys.stdin.buffer.readline(16384))
    port, code = request["port"], request["code"]
    require(type(port) is int and 1024 <= port <= 65535
            and re.fullmatch(r"[a-f0-9]{32}", code), "malformed loopback test")
    pem = request["root"].encode("ascii")
    require(pem.startswith(b"-----BEGIN CERTIFICATE-----")
            and b"PRIVATE" not in pem, "expected public test root only")
    url = f"https://127.0.0.1:{port}"
    with tempfile.TemporaryDirectory(prefix="apollo-vpn-browser-") as directory:
        root = Path(directory)
        with browser(root / "untrusted") as driver:
            driver.call("WebDriver:Navigate", {"url": url + "/auth/vpn"},
                        reject="insecure certificate")
        with browser(root / "trusted", pem) as driver:
            exercise(driver, url, code)
    print("BROWSER_REVOKED", flush=True)


if __name__ == "__main__":
    try:
        main()
    except RuntimeError as error:
        sys.exit(f"Firefox TLS acceptance failed at {error}")
    except Exception as error:
        sys.exit(f"Firefox TLS acceptance failed ({type(error).__name__})")
