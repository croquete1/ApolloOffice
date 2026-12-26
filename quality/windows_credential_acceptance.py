"""Verify one synthetic local WinCred entry during the isolated signed drill."""

import base64
import ctypes
from ctypes import wintypes
import os
import subprocess

GENERIC = 1
LOCAL_MACHINE = 2
NOT_FOUND = 1168


class Credential(ctypes.Structure):
    _fields_ = [
        ("flags", wintypes.DWORD),
        ("kind", wintypes.DWORD),
        ("target", wintypes.LPWSTR),
        ("comment", wintypes.LPWSTR),
        ("written", wintypes.FILETIME),
        ("size", wintypes.DWORD),
        ("blob", ctypes.c_void_p),
        ("persist", wintypes.DWORD),
        ("count", wintypes.DWORD),
        ("attributes", ctypes.c_void_p),
        ("alias", wintypes.LPWSTR),
        ("user", wintypes.LPWSTR),
    ]


def exercise(binary, root, env):
    # No enumeration. Only a fresh random target and a non-functional test key.
    instance = os.urandom(16).hex()
    target = f"ApolloOffice/vault/{instance}"
    sample = base64.b64encode(os.urandom(32))
    expected = sample.decode("ascii").encode("utf-16-le")
    api = ctypes.WinDLL("advapi32", use_last_error=True)
    pointer = ctypes.POINTER(Credential)
    api.CredReadW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.POINTER(pointer)]
    api.CredReadW.restype = wintypes.BOOL
    api.CredFree.argtypes = [ctypes.c_void_p]
    api.CredFree.restype = None
    api.CredDeleteW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD]
    api.CredDeleteW.restype = wintypes.BOOL

    def present():
        row = pointer()
        if not api.CredReadW(target, GENERIC, 0, ctypes.byref(row)):
            if ctypes.get_last_error() == NOT_FOUND:
                return False
            raise RuntimeError("local credential store unavailable")
        try:
            item = row.contents
            if (item.user != instance or item.target != target or item.kind != GENERIC
                    or item.size != len(expected) or not item.blob
                    or ctypes.string_at(item.blob, item.size) != expected):
                raise RuntimeError("unexpected credential, no deletion authorized")
            return True
        finally:
            api.CredFree(row)

    def provision(value, success):
        proc = subprocess.run(
            [binary, "--data", root / "data", "provision-secret", "vault", "--stdin"],
            env={**env, "APOLLO_OFFICE_PRIVATE_INSTALLATION": instance},
            cwd=root, input=value + b"\r\n", capture_output=True, timeout=30,
        )
        if (proc.returncode == 0) != success or value in proc.stdout + proc.stderr:
            raise RuntimeError("unexpected provisioning response")

    if present():
        raise RuntimeError("target in use")
    try:
        provision(b"invalid-credential-format", False)
        if present():
            raise RuntimeError("invalid input created a credential")
        provision(sample, True)
        provision(base64.b64encode(os.urandom(32)), False)
        if not present():
            raise RuntimeError("no credential after successful provisioning")
        row = pointer()
        if not api.CredReadW(target, GENERIC, 0, ctypes.byref(row)):
            raise RuntimeError("credential readback unavailable")
        try:
            if row.contents.persist != LOCAL_MACHINE:
                raise RuntimeError("credential may roam")
        finally:
            api.CredFree(row)
    finally:
        if present() and (not api.CredDeleteW(target, GENERIC, 0) or present()):
            raise RuntimeError("temporary credential cleanup failed")
    print("WinCred local persistence, wrong format, replacement denial and cleanup passed", flush=True)
