"""Summarize declared peer evidence, not authenticate an offline JSONL file."""
import re


def reference(commit, digest):
    if (not isinstance(commit, str) or not re.fullmatch(r"[0-9a-f]{40}", commit)
            or not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest)):
        raise ValueError("invalid configured peer reference")
    return commit, digest


class PeerEvidence:
    def __init__(self, expected_commit=None, expected_digest=None):
        self.expected = (None if expected_commit is None and expected_digest is None
                         else reference(expected_commit, expected_digest))
        self.configured = None
        self.seen = False
        self.accepted = self.unverified = self.unknown = 0

    def observe(self, item, sequenced):
        fields = ("configured_source_commit", "configured_binary_sha256")
        configured = reference(*(item.get(key) for key in fields)) if any(key in item for key in fields) else None
        has_evidence = "peer_evidence" in item
        if (configured is not None or has_evidence) and not sequenced:
            raise ValueError("peer evidence requires a sequenced session")
        if self.seen and self.configured != configured:
            raise ValueError("configured peer reference changed")
        if self.expected is not None and configured != self.expected:
            raise ValueError("configured peer reference differs from independent expectation")
        self.configured, self.seen = configured, True
        if item["status"] != "ok":
            if has_evidence:
                raise ValueError("peer evidence on unsuccessful sample")
            return
        evidence = item.get("peer_evidence")
        if configured is not None:
            if evidence != "accepted_socket_before_request":
                raise ValueError("configured peer lacks successful socket observation")
            self.accepted += 1
        elif evidence == "unverified":
            if self.unknown:
                raise ValueError("mixed successful peer evidence formats")
            self.unverified += 1
        elif not has_evidence:
            if self.unverified:
                raise ValueError("mixed successful peer evidence formats")
            self.unknown += 1
        else:
            raise ValueError("invalid peer evidence without configured reference")

    def report(self):
        return {
            "configured_reference_present": self.configured is not None if self.seen else None,
            "configured_reference_matches_expected": (self.configured == self.expected
                if self.seen and self.expected is not None else None),
            "accepted_socket_before_request_samples": self.accepted,
            "explicit_unverified_successful_samples": self.unverified,
            "legacy_unknown_successful_samples": self.unknown,
            "offline_authenticity_verified": False,
        }
