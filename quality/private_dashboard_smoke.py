"""Exercise settings in a real browser against a local, credential-free API."""
from __future__ import annotations

import json
import subprocess
import tempfile
import threading
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit


def configuration(private: bool) -> dict:
    providers = [{"id": "cc", "nm": "Claude Code", "ms": [], "has": True, "tok": False}]
    if not private:
        providers.append({"id": "ollama", "nm": "Legacy", "ms": [], "dbase": ""})
    return {
        "private_installation": private, "asset": "test", "data": "private",
        "repos": [{"full": "owner/project", "on_": 0, "ci": "", "setup": "",
                   "maxo": 3, "maxd": 5, "bud": 7.5,
                   "merge_activation": "c" * 32}],
        "api": {"on": False, "port": 8000, "inbound_reports": not private},
        "prov": providers, "upd": {"configured": False}, "hook": {"on": True, "t0": 1},
        "set": {"md": {}, "wh": {}, "hunters": 0, "tokday": 0, "ntfy": "", "discord": ""},
    }


PROBE = r"""
<script>
window.addEventListener("load", async () => {
    const frame = document.getElementById("panel").contentWindow;
    const doc = frame.document;
    const byId = id => doc.getElementById(id);
    const check = (condition, name) => { if (!condition) throw new Error(name); };
    const nextForm = () => new Promise(resolve => {
        const original = byId("fs");
        const observer = new MutationObserver(() => {
            if (byId("fs") && original !== byId("fs")) {
                observer.disconnect();
                resolve();
            }
        });
        observer.observe(byId("drB"), { childList: true });
    });
    try {
        check(frame.innerWidth === WIDTH, "viewport");
    const repoReady = new Promise(resolve => {
      const observer = new MutationObserver(() => {
        const repo = doc.querySelector("form[data-r='owner/project']");
        if (repo) {
          observer.disconnect();
          resolve(repo);
        }
      });
      observer.observe(byId("drB"), { childList: true, subtree: true });
    });
    byId("bRepos").click();
    const repo = await repoReady;
    repo.querySelector("details").open = true;
    const detect = repo.querySelector('button[data-op="detect"]');
    const ci = repo.elements.namedItem("ci");
    const setup = repo.elements.namedItem("setup");
    const status = repo.querySelector(".msg");
    const active = repo.elements.namedItem("on_");
    check(detect.textContent.includes("Autorizar leitura") && !active.checked, "read-only action");
    const suggest = async (edit) => {
      const done = new Promise(resolve => {
        const observer = new MutationObserver(() => {
          if (!detect.disabled) {
            observer.disconnect();
            resolve();
          }
        });
        observer.observe(detect, { attributes: true, attributeFilter: ["disabled"] });
      });
      detect.click();
      check(detect.disabled, "busy");
      if (edit) {
        ci.value = "unsaved";
        ci.dispatchEvent(new frame.Event("input", {bubbles: true}));
      }
      await done;
    };
    await suggest(false);
    check(status.textContent.includes("Identidade") && !ci.value, "identity only");
    await suggest(false);
    check(status.textContent === "source unavailable" && !ci.value && !setup.value, "refusal");
    await suggest(true);
    check(ci.value === "unsaved" && !setup.value, "edits during detection");
    await suggest(false);
    check(ci.value === "npm test" && setup.value === "npm ci" && !active.checked, "paused suggestion");
    check(status.textContent.includes("aaaaaaaaaaaa") && !repo.querySelector('[data-op="set"]').disabled, "review");
    const save = repo.querySelector('[data-op="set"]');
    const remove = repo.querySelector('[data-op="del"]');
    const budget = repo.elements.namedItem("bud");
    budget.value = "";
    save.click();
    check(!save.disabled && status.textContent.includes("limite"), "blank limit blocked");
    budget.value = "7.5";
    const apply = async (button, whilePending) => {
      const completed = new Promise(resolve => {
        const observer = new MutationObserver(() => {
          if (!button.textContent.endsWith("…")) {
            observer.disconnect();
            resolve();
          }
        });
        observer.observe(button, { childList: true });
      });
      button.click();
      check(button.disabled, "busy mutation");
      if (whilePending) whilePending();
      await completed;
    };
    await apply(save, () => {
      ci.value = "npm test --verbose";
      ci.dispatchEvent(new frame.Event("input", {bubbles: true}));
      save.click();
      detect.click();
    });
    check(!save.disabled && ci.value === "npm test --verbose"
      && status.textContent.includes("por guardar"), "edits during save");
    active.click();
    await apply(save);
    check(!save.disabled && status.textContent === "stale settings", "stale save");
    await apply(save);
    check(!save.disabled && status.textContent.includes("Identidade"), "identity before activation");
    await apply(save);
    check(save.disabled && save.textContent === "Saved" && active.checked, "confirmed save");
    remove.click();
    await apply(remove);
    check(repo.isConnected && status.textContent === "stale removal"
      && !remove.dataset.sure && ci.value === "npm test --verbose", "stale removal");
        const first = nextForm();
        byId("bSet").click();
        await first;
        const form = byId("fs");
        const rendered = form.textContent;
        check(byId("an") && byId("ho"), "local credentials and legacy revocation");
        check(!byId("hn") && !byId("htv") && !rendered.includes("POST http"), "inbound");
        check(!rendered.includes("Downloads/") && !rendered.includes("CachyOS"), "unsigned update");
        check(form.elements.updates.disabled, "unconfigured channel");
        check(byId("bt").hidden && byId("bt").disabled, "external notifications");
        for (const key of ["auto", "ntfy", "discord", "cckc", "octx", "ollama"]) {
            check(!form.elements.namedItem(key), "private field " + key);
        }
        check(form.querySelector("[data-key=cc]"), "permitted credential");
    const files = [];
    const links = [];
    const oldURL = frame.URL.createObjectURL;
    const oldClick = frame.HTMLAnchorElement.prototype.click;
    frame.URL.createObjectURL = blob => { files.push(blob); return oldURL.call(frame.URL, blob); };
    frame.HTMLAnchorElement.prototype.click = function() { links.push(this.download); };
    try {
      await byId("ex").onclick();
      check(!links.length && !files.length && byId("xm").classList.contains("bad2"), "failed export");
      await byId("ex").onclick();
      check(files.length === 1 && links.length === 1 && links[0].endsWith(".json"), "download");
      check((await files[0].text()).includes("9007199254740993"), "exact exported bytes");
    } finally {
      frame.URL.createObjectURL = oldURL;
      frame.HTMLAnchorElement.prototype.click = oldClick;
    }
    const select = async bytes => {
      const transfer = new frame.DataTransfer();
      transfer.items.add(new frame.File([bytes], "test.json", {type:"application/json"}));
      const input = byId("imf");
      input.files = transfer.files;
      await input.onchange();
      check(!input.value && !byId("im").disabled && !byId("ex").disabled, "reset file");
    };
    const previous = frame.confirm;
    try {
      frame.confirm = () => false;
      await select(files[0]);
      frame.confirm = () => true;
      await select(new Uint8Array(1024 * 1024 + 1));
      check(byId("xm").textContent.includes("1 MiB"), "file limit");
      await select('{"set":{},"set":{}}');
      check(byId("xm").classList.contains("bad2") && byId("fs") === form, "duplicate fields");
      await select(new Uint8Array([0x7b, 0x22, 0xff, 0x22, 0x7d]));
      check(byId("xm").classList.contains("bad2") && byId("fs") === form, "invalid bytes");
      await select(files[0]);
      check(byId("xm").textContent === "restored" && byId("fs") !== form, "upload");
    } finally {
      frame.confirm = previous;
    }
    const restored = byId("fs");
    restored.elements.hunters.value = "2";
    const saved = nextForm();
    restored.requestSubmit();
        await saved;
        check(byId("sm").textContent === "Saved.", "save");
        check(byId("hn") && byId("htv") && byId("fs").elements.ntfy, "legacy positive control");
        await frame.AO.job(71);
        const raw = byId("approvalRaw");
        check(raw && raw.textContent.includes("old mode 100644\nnew mode 100755"), "metadata");
        check(raw.textContent.includes("+<i>text</i>") && !raw.querySelector("i"), "escaped diff");
        byId("pt").value = "Reviewed title";
        const rejection = new Promise(resolve => {
            const observer = new MutationObserver(() => {
                if (byId("jm").textContent === "stale preview") {
                    observer.disconnect();
                    resolve();
                }
            });
            observer.observe(byId("jm"), { childList: true, subtree: true });
        });
        byId("ba").click();
        await rejection;
        check(!byId("ba").disabled && byId("pt").value === "Reviewed title", "stale preview");
        document.body.dataset.settings = "passed";
    } catch (error) {
        document.body.dataset.settings = "failed";
        document.body.dataset.reason = String(error);
    }
});
</script>
"""


def run_settings(browser: str, ui: Path, state: dict, width: int) -> None:
    configured = 0
    posted = []
    approvals = []
    suggestions = []
    mutations = []
    exports = []
    imports = []
    sample = {"apollo_office": "0.10.16", "t": 1, "set": {"tokday": 9007199254740993},
              "repos": [], "hosts": []}

    class Service(SimpleHTTPRequestHandler):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=str(ui), **kwargs)

        def log_message(self, *_):
            pass

        def send_value(self, value, status=200):
            html = isinstance(value, str)
            data = (value if html else json.dumps(value)).encode()
            self.send_response(status)
            self.send_header("Content-Type", ("text/html" if html else "application/json") + "; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            nonlocal configured
            path = urlsplit(self.path).path
            if path == "/settings-test":
                return self.send_value(
                    f'<!doctype html><body><iframe id="panel" width="{width}" height="844" '
                    'src="/index.html"></iframe>' + PROBE.replace("WIDTH", str(width)) + "</body>"
                )
            if path == "/api/state":
                return self.send_value(state)
            if self.path == "/api/job?id=71":
                return self.send_value({
                    "id": 71, "kind": "fix", "st": "approve", "num": 2, "repo": "owner/project",
                    "pt": "Original title", "pb": "Reviewed body", "revision": "b" * 64,
                    "df": "diff --git a/a b/a\nold mode 100644\nnew mode 100755\n@@ -0,0 +1 @@\n+<i>text</i>\n",
                    "ev": [],
                })
            if path == "/api/failures":
                return self.send_value({"blocked": [], "jobs": []})
            if path == "/api/export":
                exports.append(True)
                if len(exports) == 1:
                    return self.send_value({"error": "inventory unavailable"}, 503)
                return self.send_value(sample)
            if path == "/api/cfg":
                configured += 1
                return self.send_value(configuration(private=not posted))
            if path.startswith("/api/"):
                return self.send_error(404)
            return super().do_GET()

        def do_POST(self):
            size = int(self.headers.get("Content-Length", 0))
            if (self.path not in ("/api/set", "/api/act", "/api/repo", "/api/import") or not 1 <= size <= 4096
                    or self.headers.get("X-AO") != "1" or self.headers.get("Origin") != origin
                    or self.headers.get_content_type() != "application/json"):
                posted.append({"unexpected": True})
                return self.send_error(400)
            if self.path == "/api/import":
                imports.append(self.rfile.read(size))
                if len(imports) < 3:
                    return self.send_value({"error": "invalid copy"}, 400)
                return self.send_value({"ok": True, "m": "restored"})
            if self.path == "/api/repo":
                data = json.loads(self.rfile.read(size))
                if data.get("op") != "detect":
                    mutations.append(data)
                    if len(mutations) == 1:
                        return self.send_value({"saved": True, "generation": "e" * 32})
                    if len(mutations) == 2:
                        return self.send_value({"error": "stale settings"}, 409)
                    if len(mutations) == 3:
                        return self.send_value({"identity_only": True, "generation": "f" * 32})
                    if len(mutations) == 4:
                        return self.send_value({"saved": True, "generation": "a" * 32})
                    return self.send_value({"error": "stale removal"}, 409)
                suggestions.append(data)
                if len(suggestions) == 1:
                    return self.send_value({"identity_only": True, "generation": "d" * 32})
                if len(suggestions) == 2:
                    return self.send_value({"error": "source unavailable"}, 403)
                return self.send_value({"ci": "npm test", "setup": "npm ci", "source_sha": "a" * 40})
            if self.path == "/api/act":
                approvals.append(json.loads(self.rfile.read(size)))
                return self.send_value({"error": "stale preview"}, 409)
            posted.append(json.loads(self.rfile.read(size)))
            return self.send_value({"ok": True})

    with ThreadingHTTPServer(("127.0.0.1", 0), Service) as server:
        origin = f"http://127.0.0.1:{server.server_port}"
        thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02})
        thread.start()
        try:
            with tempfile.TemporaryDirectory(prefix="apollo-settings-") as profile:
                command = [browser, "--headless=new", "--disable-background-networking", "--no-first-run",
                           "--disable-gpu", "--no-default-browser-check", f"--user-data-dir={profile}",
                           "--disable-background-timer-throttling", "--virtual-time-budget=12000",
                           "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
                           "--dump-dom", origin + "/settings-test"]
                result = subprocess.run(command, capture_output=True, timeout=45, check=True)
        finally:
            server.shutdown()
            thread.join()
    if b'data-settings="passed"' not in result.stdout:
        raise AssertionError(f"settings {width}: {result.stdout[:300]!r}")
    blocked = {"ntfy", "discord", "auto", "cckc", "octx", "ollama", "test", "prov", "key"}
    expected = [{"op": "detect", "full": "owner/project", "access": "read_once",
                 "generation": generation * 32} for generation in ("c", "d", "d", "d")]
    if suggestions != expected:
        raise AssertionError(f"unexpected repository traffic at {width}px")
    expected_writes = [("set", "d" * 32, False, "npm test"),
                       ("set", "e" * 32, True, "npm test --verbose"),
                       ("set", "e" * 32, True, "npm test --verbose"),
                       ("set", "f" * 32, True, "npm test --verbose"),
                       ("del", "a" * 32, None, None)]
    writes = [(row.get("op"), row.get("generation"), row.get("on_"), row.get("ci"))
              for row in mutations]
    if (writes != expected_writes or any(row.get("full") != "owner/project" for row in mutations)
            or any(row.get("bud") != 7.5 for row in mutations if row.get("op") == "set")):
        raise AssertionError(f"unexpected save or removal at {width}px")
    if len(exports) != 2 or imports != [b'{"set":{},"set":{}}', b'{"\xff"}', json.dumps(sample).encode()]:
        raise AssertionError(f"unexpected file transfer at {width}px")
    if (configured != 4 or len(posted) != 1 or posted[0].get("hunters") != 2
            or blocked.intersection(posted[0])):
        raise AssertionError(f"unexpected settings traffic at {width}px")
    if approvals != [{"a": "approve", "id": 71, "revision": "b" * 64,
                      "pt": "Reviewed title", "pb": "Reviewed body"}]:
        raise AssertionError(f"unexpected approval traffic at {width}px")
    print(f"PASS: private settings, approval and legacy controls at {width}px")
