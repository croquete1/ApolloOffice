"""Independent, strict parser for a paired Apollo Office release."""
import re

WINDOWS = "apollo-office-windows-x64.exe"
LINUX = "apollo-office-linux-x64"
ASSETS = frozenset((WINDOWS, LINUX))
FIELDS = frozenset(("v", "source_commit", "format", "repository", "files", "sizes"))
MAX_SIZE = 128 * 1024 * 1024


def digest(value):
    return type(value) is str and re.fullmatch(r"[a-f0-9]{64}", value) is not None


def identity(version, commit):
    if (type(version) is not str or not re.fullmatch(r"(?:0|[1-9]\d{0,5})(?:\.(?:0|[1-9]\d{0,5})){2}", version, re.ASCII)
            or type(commit) is not str or not re.fullmatch(r"[0-9a-f]{40}", commit) or commit == "0" * 40):
        raise ValueError("invalid private release identity")


def validate(manifest, version, commit):
    identity(version, commit)
    if (type(manifest) is not dict or set(manifest) != FIELDS
            or manifest["format"] != "apollo-office.private/v1"
            or manifest["repository"] != "croquete1/ApolloOffice"
            or manifest["v"] != version or manifest["source_commit"] != commit):
        raise ValueError("wrong private release identity")
    for field in ("files", "sizes"):
        values = manifest[field]
        if type(values) is not dict or set(values) != ASSETS:
            raise ValueError("incomplete private release inventory")
    for name in ASSETS:
        size = manifest["sizes"][name]
        if type(size) is not int or not 1 <= size <= MAX_SIZE or not digest(manifest["files"][name]):
            raise ValueError("invalid private release asset")
