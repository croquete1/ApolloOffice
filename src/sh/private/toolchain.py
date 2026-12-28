"""Private worker preflight. Run with the image Python in isolated mode."""
import json
import math
import os
import re
import stat
import subprocess
import sys


VERSIONS = {"node": "24.24.0", "npm": "12.2.3", "pnpm": "12.31.0", "yarn": "1.22.22"}
MANAGERS = {name for name in VERSIONS if name != "node"}
PINS = {f"{name}@{VERSIONS[name]}" for name in MANAGERS}
PINS.add("pnpm@12.31.0+sha512."
         "90cdfee8c65ef9820815252693b0ca14d16bb15283fb5729d82b37dc33c46f69"
         "a0dc2539c0cca8a7f737a5a1e20a351d630611ce0809504f824daa7e36f4b9d0")


def read_regular(name, limit):
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    except FileNotFoundError:
        return None
    try:
        info = os.fstat(fd)
        if not (stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and 0 < info.st_size <= limit):
            raise ValueError
        with os.fdopen(fd, "rb", closefd=False) as stream:
            body = stream.read(info.st_size + 1)
        current = os.fstat(fd)
        path = os.stat(name, follow_symlinks=False)
        if (len(body) != info.st_size or current.st_ctime_ns != info.st_ctime_ns
                or current.st_mtime_ns != info.st_mtime_ns or current.st_size != info.st_size
                or current.st_nlink != 1 or not os.path.samestat(info, path)
                or path.st_ctime_ns != info.st_ctime_ns):
            raise ValueError
        return body.decode("utf-8-sig")
    finally:
        os.close(fd)


def unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError
        result[key] = value
    return result


def invalid(_):
    raise ValueError


def finite(value):
    number = float(value)
    if not math.isfinite(number):
        raise ValueError
    return number


def requirements():
    constraints = []
    for name in (".node-version", ".nvmrc"):
        value = read_regular(name, 1024)
        if value is not None:
            versions = [line.partition("#")[0].strip() for line in value.splitlines()]
            [wanted] = [version for version in versions if version]
            if not re.fullmatch(r"v?[0-9]{1,3}(?:\.[0-9]{1,5}){0,2}", wanted):
                raise ValueError
            constraints.append(["node", wanted.removeprefix("v")])
    raw = read_regular("package.json", 1024 * 1024)
    if raw is None:
        return constraints
    data = json.loads(raw, object_pairs_hook=unique, parse_constant=invalid, parse_float=finite)
    if not isinstance(data, dict):
        raise ValueError
    engines = data.get("engines", {})
    if not isinstance(engines, dict):
        raise ValueError
    for name in VERSIONS:
        if name in engines:
            constraints.append([name, engines[name]])
    if "packageManager" in data:
        pm = data["packageManager"]
        if not isinstance(pm, str) or pm not in PINS:
            raise ValueError
    dev = data.get("devEngines", {})
    if not isinstance(dev, dict):
        raise ValueError
    for key in ("runtime", "packageManager"):
        entries = dev.get(key, [])
        if key in dev and entries == []:
            raise ValueError
        for requirement in entries if isinstance(entries, list) else [entries]:
            if not isinstance(requirement, dict) or not isinstance(requirement.get("name"), str):
                raise ValueError
            name = requirement["name"]
            if name not in ({"node"} if key == "runtime" else MANAGERS):
                raise ValueError
            if "version" in requirement:
                constraints.append([name, requirement["version"]])
    if len(constraints) > 32 or any(not isinstance(value, str) or not 1 <= len(value) <= 256
                                    or not value.isascii() or not value.strip()
                                    or not value.isprintable() for _, value in constraints):
        raise ValueError
    return constraints


CHECK = """
const fs = require('node:fs')
const semver = require('/usr/local/lib/node_modules/npm/node_modules/semver')
const [versions, checks] = JSON.parse(fs.readFileSync(0, 'utf8'))
if (process.versions.node !== versions.node || process.versions.icu !== '78.3'
    || process.versions.sqlite !== '3.55.0') process.exit(1)
const db = new (require('node:sqlite').DatabaseSync)(':memory:')
if (db.prepare('select sqlite_source_id() id').get().id !==
    '2026-12-07 14:18:39 c63252be05c68d554991a6c822b67595ea358916c16f2c27d1c611000e56alt1') process.exit(1)
db.close()
for (const [name, range] of checks) {
  if (typeof range !== 'string' || range.length > 256 || !range.trim()
      || !semver.satisfies(versions[name], range)) process.exit(1)
}
"""


REFUSAL = "Private worker requires compatible Node and pnpm versions and verified project metadata"


class ToolTimeout(SystemExit):
    """Only a supervisor deadline may signal a temporary failure to the daemon."""


def main():
    stage = "project metadata"
    try:
        checks = requirements()
        # A project may shadow modules and tools. Load only image-owned code.
        env = {"PATH": "/usr/local/bin:/usr/bin:/bin", "HOME": "/nonexistent",
               "pnpm_config_pm_on_fail": "error", "pnpm_config_offline": "true"}
        stage = "node"
        subprocess.run(["/usr/local/bin/node", "-e", CHECK], cwd="/", env=env,
                       input=json.dumps([VERSIONS, checks]).encode("ascii"),
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True, timeout=15)
        for stage in sorted(MANAGERS):
            tool = subprocess.run([f"/usr/local/bin/{stage}", "--version"], env=env, cwd="/",
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=True, timeout=15)
            if tool.stdout != (VERSIONS[stage] + "\n").encode("ascii"):
                sys.exit(f"{REFUSAL} ({stage} version mismatch)")
    except subprocess.TimeoutExpired:
        raise ToolTimeout(f"{REFUSAL} ({stage} timed out)") from None
    except subprocess.SubprocessError:
        sys.exit(f"{REFUSAL} ({stage} check failed)")
    except OSError:
        sys.exit(f"{REFUSAL} ({stage} unavailable)")
    except (ValueError, RecursionError):
        sys.exit(f"{REFUSAL} ({stage} invalid)")


if __name__ == "__main__":
    try:
        main()
    except ToolTimeout as failure:
        print(failure, file=sys.stderr)
        sys.exit(75)
