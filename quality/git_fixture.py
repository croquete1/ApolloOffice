"""Private Git repositories for tests that exercise real Git subprocesses."""
import os
from pathlib import Path
import subprocess
from unittest import TestCase
from unittest.mock import patch


def init_git_fixture(case: TestCase, root: Path) -> None:
    """Keep the caller's repository, index and config out of all fixture commands."""
    if os.path.lexists(root / ".git"):
        raise ValueError("Expected a fresh fixture directory")
    # This applies to subprocesses started by the code under test as well.
    # On Windows a restored empty GIT_CONFIG_VALUE_n may be missing in a child.
    env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, GIT_TERMINAL_PROMPT="0")
    isolated = patch.dict(os.environ, env, clear=True)
    isolated.start()
    case.addCleanup(isolated.stop)

    def git(*args: str) -> None:
        subprocess.run(["git", *args], cwd=root, check=True, capture_output=True)

    git("init", "-q")
    git("config", "user.email", "test@example.invalid")
    git("config", "user.name", "Fixture")
    git("config", "commit.gpgsign", "false")
    git("config", "core.autocrlf", "false")
