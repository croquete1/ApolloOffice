"""Clean only the disposable worker resources owned by one hosted CI run."""
import os
import re
import subprocess
import sys
import time


LEGACY_IMAGE = "apollo-office-build:0000000000"


def inventory_commands():
    return {
        "containers": ("ps", "-a", "--format", "{{.Names}}"),
        "volumes": ("volume", "ls", "--format", "{{.Name}}"),
        "images": ("image", "ls", "--format", "{{.Repository}}:{{.Tag}}"),
    }


def owned(kind, name, resource):
    untrusted = re.escape(name) + r"-u-[0-9a-f]{12}"
    fixture = name + "-build-failure"
    if kind == "containers":
        return resource in (name, fixture) or bool(re.fullmatch(untrusted, resource))
    if kind == "volumes":
        suffixes = ("-work", "-cargo", "-npm-downloads")
        return (resource in {base + suffix for base in (name, fixture) for suffix in suffixes}
                or bool(re.fullmatch(untrusted + r"-(work|cargo|npm)", resource)))
    return resource == LEGACY_IMAGE or resource in {
        f"apollo-office-ci-failure:{name}-{label}"
        for label in ("404", "200", "618-618", "618-200", "618-valid")
    }


def cleanup(name, authorized, runner=subprocess.run, clock=time.monotonic):
    if authorized != "1" or not re.fullmatch(r"apollo-ci-[0-9]+-[0-9]+", name):
        raise ValueError("Requires an authorized disposable CI worker")

    # Bound the entire removal pass, not just individual Docker calls. Give
    # final inventory a separate budget so a slow mutation cannot hide leaks.
    deadline = clock() + 120

    def call(*args, check=True):
        remaining = deadline - clock()
        if remaining <= 0:
            raise subprocess.TimeoutExpired(["docker", *args], 0)
        return runner(["docker", *args], capture_output=True, text=True,
                      timeout=min(30, remaining), check=check)

    def inventory(kind, args):
        result = call(*args)
        return sorted({line.strip() for line in result.stdout.splitlines()
                       if owned(kind, name, line.strip())})

    commands = inventory_commands()
    errors = []
    # Containers must be removed before the volumes they mount. Do not prune
    # the daemon or remove production images, unrelated runs or other tags.
    for kind, args in commands.items():
        try:
            resources = inventory(kind, args)
        except (OSError, subprocess.SubprocessError):
            errors.append(f"{kind} inventory unavailable")
            continue
        for resource in resources:
            if kind == "containers":
                try:
                    call("unpause", resource, check=False)
                except (OSError, subprocess.SubprocessError):
                    # Even if unpause timed out, force removal may succeed.
                    pass
            try:
                if kind == "containers":
                    call("rm", "-f", resource, check=False)
                elif kind == "volumes":
                    call("volume", "rm", resource, check=False)
                else:
                    call("image", "rm", resource, check=False)
            except (OSError, subprocess.SubprocessError):
                # Final readback distinguishes a failed operation from an
                # object that disappeared concurrently.
                continue
    deadline = clock() + 90
    for kind, args in commands.items():
        try:
            remaining = inventory(kind, args)
            if remaining:
                errors.append(f"{kind} still present: {', '.join(remaining)}")
        except (OSError, subprocess.SubprocessError):
            errors.append(f"{kind} final inventory unavailable")
    if errors:
        raise RuntimeError("; ".join(errors))


def main():
    try:
        cleanup(os.environ.get("APOLLO_OFFICE_CONTAINER", ""),
                os.environ.get("APOLLO_OFFICE_REAL_DOCKER", ""))
    except (ValueError, RuntimeError) as error:
        print(f"CI Docker cleanup failed: {error}", file=sys.stderr)
        return 1
    print("CI Docker cleanup: no owned resources remain")
    return 0


if __name__ == "__main__":
    sys.exit(main())
