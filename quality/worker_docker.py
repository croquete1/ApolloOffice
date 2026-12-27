"""Use an explicit local engine and disposable, credential-free Docker settings."""
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile

from worker_evidence import require


def endpoint():
    require(not os.environ.get("DOCKER_CONTEXT"), "clear the Docker context before verification")
    if os.name == "nt":
        default = "npipe:////./pipe/docker_engine"
    else:
        require(sys.platform == "linux", "unsupported worker host")
        default = "unix:///var/run/docker.sock"
        uid = os.geteuid()
        rootless = f"unix:///run/user/{uid}/docker.sock"
        if uid and os.environ.get("DOCKER_HOST") == rootless:
            return rootless
    require(os.environ.get("DOCKER_HOST", default) == default, "local Docker endpoint required")
    return default


def protected(path):
    if not path.is_absolute() or ".." in path.parts:
        return False
    try:
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode):
            return False
        if os.name == "nt":
            import ctypes
            return (path.suffix.lower() == ".exe" and len(path.drive) == 2
                    and ctypes.windll.kernel32.GetDriveTypeW(path.anchor) == 3
                    and not any(p.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
                                for p in (path, *path.parents)))
        return (path.resolve(strict=True) == path and info.st_uid in (0, os.geteuid())
                and info.st_mode & 0o6022 == 0 and info.st_mode & 0o111 != 0)
    except (OSError, ValueError):
        return False


def executable():
    explicit = os.environ.get("APOLLO_OFFICE_DOCKER")
    if explicit is not None:
        path = Path(explicit)
        require(protected(path), "invalid Docker executable")
        return str(path)
    name = "docker.exe" if os.name == "nt" else "docker"
    for folder in os.environ.get("PATH", "").split(os.pathsep):
        path = Path(folder) / name
        if protected(path):
            return str(path)
    raise ValueError("trusted Docker executable required")


def run_docker(args, **options):
    host = endpoint()
    client = executable()
    with tempfile.TemporaryDirectory(prefix="apollo-scan-cli-") as directory:
        config = Path(directory) / "config.json"
        # An empty registry entry disables implicit system credential helpers.
        config.write_bytes(b'{"auths":{"https://index.docker.io/v1/":{}}}')
        env = {key: os.environ[key] for key in ("SYSTEMROOT", "WINDIR") if key in os.environ}
        env.update(HOME=directory, USERPROFILE=directory, TMP=directory, TEMP=directory,
                   TMPDIR=directory)
        return subprocess.run([client, f"--host={host}", f"--config={directory}", *args],
                              env=env, **options)
