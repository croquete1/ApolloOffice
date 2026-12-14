"""Gate authenticated HTTP writes on an explicitly selected local peer."""
from dataclasses import dataclass, field
import re
import sys

from operational_peer import await_fingerprint_peer, selected_instance


@dataclass(frozen=True)
class PeerReference:
    pid: int
    digest: str
    version: str
    source_commit: str
    instance: tuple = field(init=False, repr=False)

    def __post_init__(self):
        if (sys.platform != "linux" or type(self.pid) is not int or not 1 <= self.pid <= 2**31 - 1
                or not isinstance(self.digest, str) or not re.fullmatch(r"[0-9a-f]{64}", self.digest)
                or not isinstance(self.version, str) or not re.fullmatch(r"[0-9]{1,6}\.[0-9]{1,6}\.[0-9]{1,6}", self.version)
                or not isinstance(self.source_commit, str) or not re.fullmatch(r"[0-9a-f]{40}", self.source_commit)):
            raise ValueError("invalid peer reference")
        object.__setattr__(self, "instance", selected_instance(self.pid))


def resolve_peer(pid, metadata, key, asset, version, commit):
    from operational_release_identity import trusted_reference
    digest, claim = trusted_reference(metadata, key, asset, version, commit)
    return PeerReference(pid, digest, version, claim)


def authorize(connection, peer, deadline, check):
    # Never allow http.client to implicitly reconnect after observing a socket.
    connection.auto_open = 0
    sock = connection.sock
    if sock is None:
        raise OSError("connection unavailable")
    check()
    if peer is not None:
        await_fingerprint_peer(peer.pid, sock, peer.digest, deadline, peer.instance)
    check()
    if connection.sock is not sock:
        raise OSError("connection changed before request")
    return "accepted_socket_before_request" if peer is not None else "unverified"
