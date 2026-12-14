import json
import unittest

from operational_peer_evidence import PeerEvidence


REF = {"configured_source_commit": "a" * 40, "configured_binary_sha256": "b" * 64}
OK = {"status": "ok", "peer_evidence": "accepted_socket_before_request", **REF}
FAIL = {"status": "unavailable", **REF}


class PeerEvidenceTests(unittest.TestCase):
    def test_reference_consistent_across_success_and_failure(self):
        evidence = PeerEvidence("a" * 40, "b" * 64)
        for row in (FAIL, OK, FAIL, OK):
            evidence.observe(row, True)
        result = evidence.report()
        self.assertEqual(result["accepted_socket_before_request_samples"], 2)
        self.assertTrue(result["configured_reference_matches_expected"])
        self.assertFalse(result["offline_authenticity_verified"])
        self.assertNotIn("a" * 40, json.dumps(result))
        self.assertNotIn("b" * 64, json.dumps(result))

    def test_unverified_and_legacy_distinct(self):
        for row, key in (({"status": "ok", "peer_evidence": "unverified"}, "explicit_unverified_successful_samples"),
                         ({"status": "ok"}, "legacy_unknown_successful_samples")):
            evidence = PeerEvidence()
            evidence.observe({"status": "unavailable"}, True)
            evidence.observe(row, True)
            self.assertEqual(evidence.report()[key], 1)
            self.assertFalse(evidence.report()["configured_reference_present"])
            self.assertIsNone(evidence.report()["configured_reference_matches_expected"])

    def test_empty_and_failure_only_are_not_success(self):
        evidence = PeerEvidence("a" * 40, "b" * 64)
        self.assertIsNone(evidence.report()["configured_reference_present"])
        self.assertIsNone(evidence.report()["configured_reference_matches_expected"])
        evidence.observe(FAIL, True)
        self.assertEqual(evidence.report()["accepted_socket_before_request_samples"], 0)
        self.assertTrue(evidence.report()["configured_reference_matches_expected"])

    def test_reject_partial_invalid_or_fabricated_evidence(self):
        for row in ({"status": "ok", "configured_source_commit": "a" * 40},
                    {**OK, "configured_binary_sha256": True}, {**OK, "peer_evidence": None},
                    {**FAIL, "peer_evidence": "accepted_socket_before_request"},
                    {"status": "ok", "peer_evidence": "accepted_socket_before_request"},
                    {**OK, "peer_evidence": "unverified"}):
            with self.subTest(row=row), self.assertRaises(ValueError):
                PeerEvidence().observe(row, True)
        with self.assertRaises(ValueError):
            PeerEvidence().observe(OK, False)

    def test_reject_reference_changes_and_mixed_modes(self):
        for first, second in ((OK, {**OK, "configured_source_commit": "c" * 40}),
                              (OK, {"status": "unavailable"}),
                              ({"status": "ok"}, {"status": "ok", "peer_evidence": "unverified"})):
            evidence = PeerEvidence()
            evidence.observe(first, True)
            with self.assertRaises(ValueError):
                evidence.observe(second, True)

    def test_independent_expectation_is_mandatory_when_configured(self):
        with self.assertRaises(ValueError):
            PeerEvidence("a" * 40)
        for row in (OK, {"status": "ok"}, FAIL):
            with self.subTest(row=row), self.assertRaises(ValueError):
                PeerEvidence("c" * 40, "b" * 64).observe(row, True)


if __name__ == "__main__":
    unittest.main()
