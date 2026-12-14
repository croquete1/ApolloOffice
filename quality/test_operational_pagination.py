import json
import unittest

from operational_pagination import PaginationObservations, page_delta, project_pagination


def cli(generation="a" * 32):
    return {"generation": generation, "paginated_api_attempts": 20,
            "spawned": 20, "completed": 20, "failed": 2}


def pages(streams=2, documents=5, rejected=1):
    return {"parsed_streams": streams, "parsed_page_documents": documents,
            "rejected_streams": rejected}


class PaginationTests(unittest.TestCase):
    def test_projection_and_legacy(self):
        self.assertEqual(project_pagination({**pages(), "private": "token"}, cli()), pages())
        self.assertIsNone(project_pagination(None, cli()))
        self.assertIsNone(project_pagination(pages(), None))
        self.assertEqual(project_pagination(pages(0, 0, 0), cli()), pages(0, 0, 0))

    def test_invalid_snapshots(self):
        for value in (pages(2, 1), pages(0, 1), pages(18, 19, 1), pages(2, 5, True),
                      pages(2, 2**64), {"parsed_streams": 1}, pages(-1, 0)):
            with self.subTest(value=value):
                self.assertIsNone(project_pagination(value, cli()))

    def test_no_delta_for_reset_saturation_or_impossible_increments(self):
        before = ("a", pages())
        for after in (("b", pages(3, 7)), ("a", pages(1, 7)), ("a", pages(3, 5)),
                      ("a", pages(2, 6)), ("a", pages(3, 2**64 - 1))):
            with self.subTest(after=after):
                self.assertIsNone(page_delta(before, after))
        self.assertEqual(page_delta(before, ("a", pages(3, 8, 2))), pages(1, 3, 1))

    def test_observation_does_not_bridge_missing_rows(self):
        tracker = PaginationObservations()
        for value, authority in ((pages(), cli()), (pages(3, 8, 2), cli()), (None, None),
                                 (pages(8, 15, 2), cli()), (pages(9, 17, 2), cli("b" * 32)),
                                 (pages(10, 20, 2), cli("b" * 32))):
            tracker.observe(value, authority)
        result = tracker.report(5)
        self.assertEqual(result["valid_samples"], 5)
        self.assertEqual(result["comparable_intervals"], 2)
        self.assertEqual(result["discontinuities"], 1)
        self.assertEqual(result["observed_delta"], pages(2, 6, 1))
        self.assertFalse(result["counts_http_requests"])
        self.assertNotIn("a" * 32, json.dumps(result))

    def test_absence_is_not_zero_requests(self):
        tracker = PaginationObservations()
        tracker.observe(None, cli())
        self.assertIsNone(tracker.report(1)["observed_delta"])
        self.assertEqual(tracker.report(1)["unknown_successful_samples"], 1)


if __name__ == "__main__":
    unittest.main()
