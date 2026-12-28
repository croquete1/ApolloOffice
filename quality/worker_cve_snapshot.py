"""Read the selected public CVE records from one immutable GitHub archive.

Never unpack the repository. Bound the directory before ZipFile builds its
in-memory index. Only decompress the publication timestamp and requested IDs.
"""
from datetime import datetime, timedelta, timezone
import hashlib
import re
import stat
import struct
from zipfile import ZIP_DEFLATED, ZIP_STORED, ZipFile

from worker_evidence import decode, require


CVE_ID = re.compile(r"CVE-[0-9]{4}-[0-9]{4,12}")
RECORD_LIMIT = 8 * 1024**2
BULK_LIMIT = 2 * 1024**3
DIRECTORY_LIMIT = 160 * 1024**2
MAX_ENTRIES = 1_000_000
EXPANDED_LIMIT = 8 * 1024**3
SELECTED_LIMIT = 128 * 1024**2
MAX_AGE = timedelta(hours=1)
GIT_API = "https://api.github.com/repos/CVEProject/cvelistV5/git"
REF = GIT_API + "/ref/heads/main"
OID_LENGTH = 40
END = struct.Struct("<4sHHHHIIH")
END64 = struct.Struct("<4sQHHIIQQQQ")
LOCATOR = struct.Struct("<4sIQI")


def record_path(cve):
    require(bool(CVE_ID.fullmatch(cve)), "invalid CVE ID")
    _, year, number = cve.split("-")
    return f"cves/{year}/{number[:-3]}xxx/{cve}.json"


def commit_id(value):
    require(isinstance(value, str) and re.fullmatch(r"[a-f0-9]{40}", value)
            and value != "0" * OID_LENGTH, "invalid CVE commit")
    return value


def reference(raw):
    ref = decode(raw)
    obj = ref["object"]
    commit = commit_id(obj["sha"])
    require(ref["ref"] == "refs/heads/main" and ref["url"] == GIT_API + "/refs/heads/main"
            and obj["type"] == "commit" and obj["url"] == GIT_API + "/commits/" + commit,
            "unexpected CVE repository reference")
    return commit


def url(commit):
    return "https://codeload.github.com/CVEProject/cvelistV5/zip/" + commit_id(commit)


def directory(stream, size, commit):
    # A Git commit archive has the full object ID in its ZIP comment. GitHub
    # uses ZIP64 for the entry count even while byte offsets fit in 32 bits.
    end = size - END.size - OID_LENGTH
    require(end > 0, "missing CVE zip directory")
    stream.seek(end)
    sig, disk, start, here, count, length, offset, comment = END.unpack(stream.read(END.size))
    require(sig == b"PK\x05\x06" and disk == start == 0 and here == count
            and comment == OID_LENGTH and stream.read(OID_LENGTH + 1) == commit.encode("ascii"),
            "invalid CVE archive identity")
    if count == 0xffff:
        end -= LOCATOR.size + END64.size
        require(end >= 0, "missing CVE zip64 directory")
        stream.seek(end)
        data = END64.unpack(stream.read(END64.size))
        locator = LOCATOR.unpack(stream.read(LOCATOR.size))
        require(locator == (b"PK\x06\x07", 0, end, 1)
                and data[:2] == (b"PK\x06\x06", END64.size - 12) and data[4:6] == (0, 0)
                and data[6] == data[7] >= count and data[8:] == (length, offset),
                "invalid CVE zip64 directory")
        count = data[7]
    require(0 < count <= MAX_ENTRIES and count * 46 <= length <= DIRECTORY_LIMIT
            and 0 < offset == end - length, "invalid CVE directory bounds")
    return count, offset


def publication(stamp, now):
    require(isinstance(stamp, str) and re.fullmatch(
        r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,6})?Z", stamp
    ), "invalid CVE publication timestamp")
    updated = datetime.fromisoformat(stamp[:-1] + "+00:00")
    require(now - MAX_AGE <= updated <= now, "stale or future CVE publication")
    return stamp


def validate(proof, now):
    require(isinstance(proof, dict)
            and set(proof) == {"commit", "archive_sha256", "bytes", "fetch_time"}
            and type(proof["bytes"]) is int and 0 < proof["bytes"] <= BULK_LIMIT
            and isinstance(proof["archive_sha256"], str)
            and re.fullmatch(r"[0-9a-f]{64}", proof["archive_sha256"]), "invalid CVE evidence")
    commit_id(proof["commit"])
    publication(proof["fetch_time"], now)


def contents(source, name):
    require(name in source.NameToInfo, "missing selected CVE record")
    entry = source.getinfo(name)
    require(0 < entry.file_size <= RECORD_LIMIT and entry.compress_size <= 2 * RECORD_LIMIT,
            "invalid selected CVE size")
    with source.open(entry) as record:
        data = record.read(entry.file_size + 1)
    require(len(data) == entry.file_size, "incomplete selected CVE record")
    return data


def catalog(source, prefix, count, offset):
    entries = source.infolist()
    require(len(entries) == len(source.NameToInfo) == count
            and entries[0].filename == prefix and entries[0].header_offset == 0
            and source.start_dir == offset, "inconsistent CVE archive directory")
    expanded = 0
    for entry in entries:
        name = entry.filename
        expanded += entry.file_size
        require(expanded <= EXPANDED_LIMIT and len(name) <= 512 and name == entry.orig_filename
                and name.startswith(prefix) and "\\" not in name
                and not any(part in ("", ".", "..") for part in name.rstrip("/").split("/"))
                and not entry.flag_bits & 1 and entry.compress_type in (ZIP_STORED, ZIP_DEFLATED)
                and stat.S_IFMT(entry.external_attr >> 16) in (0, stat.S_IFREG, stat.S_IFDIR)
                and 0 <= entry.header_offset < offset, "unsupported CVE archive member")


def select(stream, commit, size, digest, identifiers):
    require(0 < size <= BULK_LIMIT and stream.seek(0, 2) == size, "CVE archive size changed")
    count, offset = directory(stream, size, commit_id(commit))
    prefix = f"cvelistV5-{commit}/"
    with ZipFile(stream) as source:
        catalog(source, prefix, count, offset)
        delta = decode(contents(source, prefix + "cves/delta.json"))
        require(delta["error"] == [] and isinstance(delta["new"], list)
                and isinstance(delta["updated"], list)
                and type(delta["numberOfChanges"]) is int
                and delta["numberOfChanges"] == len(delta["new"]) + len(delta["updated"]),
                "incomplete CVE publication")
        proof = {"commit": commit, "archive_sha256": digest, "bytes": size,
                 "fetch_time": delta["fetchTime"]}
        validate(proof, datetime.now(timezone.utc))
        selected = {}
        remaining = SELECTED_LIMIT
        for cve in sorted(identifiers):
            payload = contents(source, prefix + record_path(cve))
            require(cve not in selected and len(payload) <= remaining, "CVE selection limit")
            remaining -= len(payload)
            selected[cve] = payload
    stream.seek(0)
    require(hashlib.file_digest(stream, "sha256").hexdigest() == digest, "CVE archive changed")
    return proof, selected
