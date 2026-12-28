"""Own this fixture's orphaned helpers, including processes in new sessions."""

import ctypes
import os
import select
import signal
import subprocess
import sys


def supervise():
    # PR_SET_CHILD_SUBREAPER is local to this process. Never wait for children
    # of the other fixture, the test runner or any unrelated command.
    pr_set_child_subreaper = 36
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(pr_set_child_subreaper, 1, 0, 0, 0) != 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))

    # Only the supervisor inherits the control socket. EOF also stops the
    # daemon when the test runner goes away without calling Drop.
    control = sys.stdin.fileno()
    ready = select.poll()
    ready.register(control, select.POLLIN)
    requested = False
    with subprocess.Popen(sys.argv[1:], stdin=subprocess.DEVNULL) as daemon:
        while daemon.poll() is None:
            if ready.poll(50):
                requested = os.read(control, 1) == b"" and daemon.poll() is None
                daemon.kill()
                break
        killed = daemon.wait() == -signal.SIGKILL and requested

    # Restart must verify abrupt death before it releases the pending push.
    # Acknowledging after wait() on all descendants would deadlock that gate.
    try:
        os.write(control, b"K" if killed else b"X")
    except BrokenPipeError:
        pass
    while True:
        try:
            os.wait()
        except ChildProcessError:
            return 0 if killed else 1


if __name__ == "__main__":
    sys.exit(supervise())
