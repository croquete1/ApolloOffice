"""Run the seven Linux process gates with bounded independent concurrency."""
from concurrent.futures import ThreadPoolExecutor
import os
import secrets
import stat
from pathlib import Path
import subprocess
import sys
import tempfile
import time

# Two independent lanes; at most three fixture scenarios at once.
# The Steward suites keep two workers. Watcher and provider run their
# independent scenarios serially in the second lane to use idle capacity.
# Their standalone entrypoints retain the original two-worker default.
LANES = (
    (("steward_final_merge_acceptance.py", 240),
     ("steward_process_acceptance.py", 240),
     ("scheduler_process_acceptance.py", 240)),
    (("watcher_inbox_acceptance.py", 360),
     ("vet_approval_process_acceptance.py", 240),
     ("watcher_process_acceptance.py", 300),
     ("provider_process_acceptance.py", 240)),
)


def suite_workers(name):
    if name in {suite for suite, _ in LANES[0]}:
        return 2
    if name in {suite for suite, _ in LANES[1]}:
        return 1
    raise ValueError(f"unknown process acceptance suite: {name}")

# Preserve the non-root, empty environment, loopback-only fixture contract.
# Each suite additionally owns a PID namespace so timeout/cancellation cannot
# leave detached subprocess groups competing with later CI gates.
BOOTSTRAP = r'''
set -euo pipefail
ip link set lo up
if [[ "$5" == steward_process_acceptance.py ]]; then
  capacity="$6"
  cleanup() {
    if mountpoint -q "$capacity"; then umount "$capacity"; fi
  }
  trap cleanup EXIT
  mount -t tmpfs -o "size=8m,mode=0700,uid=$1,gid=$2,nosuid,nodev,noexec" tmpfs "$capacity"
  setpriv --reuid "$1" --regid "$2" --clear-groups -- env -i PATH=/usr/bin:/bin APOLLO_FIXTURE_CAPACITY_DIR="$capacity" APOLLO_CI_SCENARIO_WORKERS="$7" python3 "$3" "$4"
else
  exec setpriv --reuid "$1" --regid "$2" --clear-groups -- env -i PATH=/usr/bin:/bin APOLLO_CI_SCENARIO_WORKERS="$7" python3 "$3" "$4"
fi
'''


def command(root, binary, name, seconds, capacity):
    return ["sudo", "timeout", "--kill-after=10s", f"{seconds}s",
            "unshare", "--net", "--pid", "--fork", "--kill-child",
            "--mount", "--propagation", "private", "--mount-proc",
            "--", "bash", "-c", BOOTSTRAP, "_", str(os.getuid()),
            str(os.getgid()), str(root / name), str(binary), name, str(capacity),
            str(suite_workers(name))]


# Bound captured fixture output and prevent it from issuing workflow commands.
# Preserve the first 4 MiB of diagnostic bytes; an overflow invalidates success.
MAX_LOG_BYTES = 4 * 1024 * 1024


def capture_process_output(argv, log, *, limit=MAX_LOG_BYTES):
    if limit < 1:
        raise ValueError("log limit must be positive")
    remaining = limit
    overflow = False
    with subprocess.Popen(argv, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT) as process:
        with process.stdout as stream:
            while chunk := stream.read(64 * 1024):
                if len(chunk) > remaining:
                    overflow = True
                if remaining:
                    kept = chunk[:remaining]
                    log.write(kept)
                    remaining -= len(kept)
                # Keep draining to avoid blocking the bounded namespace launcher.
        code = process.wait()
    return code, overflow


def open_regular_log(path, mode):
    """Open only a regular Linux fixture log without waiting on a FIFO."""
    flags = {
        "rb": os.O_RDONLY,
        "wb": os.O_WRONLY | os.O_CREAT,
        "ab": os.O_WRONLY | os.O_CREAT | os.O_APPEND,
    }[mode]
    # Check the opened descriptor rather than trusting a prior path stat.
    # Do not truncate before verifying the file type.
    fd = os.open(path, flags | os.O_NONBLOCK | os.O_NOFOLLOW, 0o600)
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise OSError("fixture log is not a regular file")
        if mode == "wb":
            os.ftruncate(fd, 0)
        return os.fdopen(fd, mode)
    except BaseException:
        os.close(fd)
        raise


def receipt_matches(data, name):
    """Require the final, unique suite completion marker in bounded evidence."""
    marker = f"APOLLO_CI_PROCESS_COMPLETE {name}".encode("ascii")
    if len(data) > MAX_LOG_BYTES:
        return False
    lines = data.split(b"\n")
    return lines[-2:] == [marker, b""] and lines.count(marker) == 1


def replay_log(log_path, *, expected_name=None):
    # A fresh token is generated only after the fixture terminates, so its
    # output cannot know the token needed to re-enable workflow commands.
    token = secrets.token_hex(32)
    print(f"::stop-commands::{token}", flush=True)
    try:
        # Failed suites may include the bounded launcher/overflow diagnostic.
        # Validate successful receipts against exactly the bytes replayed,
        # rather than relying on an earlier read of the same path.
        limit = MAX_LOG_BYTES if expected_name is not None else MAX_LOG_BYTES + 2048
        with open_regular_log(log_path, "rb") as log:
            data = log.read(limit + 1)
        overflow = len(data) > limit
        print(data[:limit].decode("utf-8", errors="replace"), end="")
        if overflow:
            print("\n[CI replay log limit exceeded]")
        return not overflow and (expected_name is None or receipt_matches(data, expected_name))
    finally:
        print(f"\n::{token}::", flush=True)


def completed_receipt(log_path, name):
    with open_regular_log(log_path, "rb") as log:
        return receipt_matches(log.read(MAX_LOG_BYTES + 1), name)


def run_case(root, binary, log_dir, name, seconds):
    started = time.monotonic()
    log_path = log_dir / (name + ".log")
    capacity = log_dir / (name + ".capacity")
    if name == "steward_process_acceptance.py":
        capacity.mkdir(mode=0o700)
    print(f"CI starting {name} (timeout={seconds}s, workers={suite_workers(name)})", flush=True)
    with open_regular_log(log_path, "wb") as log:
        code, overflow = capture_process_output(
            command(root, binary, name, seconds, capacity), log)
        if overflow:
            log.write(b"\n[CI log limit exceeded; fixture evidence is incomplete]\n")
            if code == 0:
                code = 1
    if code == 0 and not completed_receipt(log_path, name):
        with open_regular_log(log_path, "ab") as log:
            log.write(b"\n[CI terminal suite receipt missing, ambiguous or incomplete]\n")
        code = 1
    return name, code, time.monotonic() - started, log_path


def run_all(root, binary, log_dir, *, execute=run_case):
    def run_lane(lane):
        results = []
        for name, seconds in lane:
            # An earlier failure must not silently skip another required gate.
            case_started = time.monotonic()
            try:
                results.append(execute(root, binary, log_dir, name, seconds))
            except Exception as error:
                log_path = log_dir / (name + ".log")
                try:
                    with open_regular_log(log_path, "ab") as log:
                        # Keep even launcher diagnostics bounded.
                        message = f"fixture launcher failed: {str(error)[:1024]}\n"
                        log.write(message.encode("utf-8", errors="replace"))
                except OSError:
                    # An unavailable diagnostic sink cannot skip later suites.
                    # Replay will independently reject unavailable evidence.
                    pass
                results.append((name, -1, time.monotonic() - case_started, log_path))
        return results

    started = time.monotonic()
    with ThreadPoolExecutor(max_workers=2) as pool:
        lanes = list(pool.map(run_lane, LANES))
    execution_finished = time.monotonic()
    results = [result for lane in lanes for result in lane]
    expected = [name for lane in LANES for name, _ in lane]
    if [result[0] for result in results] != expected or len(set(expected)) != 7:
        raise RuntimeError("incomplete or duplicate process acceptance inventory")
    passed = 0
    for name, code, elapsed, log_path in results:
        # Emit each suite's output as one contiguous block, not interleaved.
        print(f"::group::{name} (exit={code}, elapsed={elapsed:.3f}s)", flush=True)
        evidence_ok = True
        try:
            evidence_ok = replay_log(log_path, expected_name=name if code == 0 else None)
        except OSError:
            evidence_ok = False
        finally:
            print("::endgroup::", flush=True)
        if not evidence_ok:
            print(f"::error::{name} log evidence unavailable or invalid", flush=True)
        if code:
            print(f"::error::{name} failed (exit={code})", flush=True)
        if code == 0 and evidence_ok:
            passed += 1
    finished = time.monotonic()
    print(f"CI process acceptance: {passed}/7 passed; "
          f"wall={finished - started:.3f}s; sum={sum(row[2] for row in results):.3f}s; "
          f"execution_wall={execution_finished - started:.3f}s; "
          f"replay_wall={finished - execution_finished:.3f}s",
          flush=True)
    return int(passed != 7)


def main():
    if len(sys.argv) != 2 or sys.platform != "linux" or os.geteuid() == 0:
        raise SystemExit("usage: non-root Linux ci_process_acceptance.py /path/to/apollo-office")
    root = Path(__file__).resolve().parent
    binary = Path(sys.argv[1]).resolve(strict=True)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise SystemExit("release executable missing")
    with tempfile.TemporaryDirectory(prefix="apollo-ci-process-") as directory:
        return run_all(root, binary, Path(directory))


if __name__ == "__main__":
    raise SystemExit(main())
