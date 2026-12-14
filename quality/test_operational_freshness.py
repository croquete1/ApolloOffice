import unittest

from operational_freshness import MAX_EPOCH_MS, SourceClock


def row(source, observed, status="ok"):
    return {"status": status, "source_time_ms": source, "observed_epoch_ms": observed}


class SourceClockTests(unittest.TestCase):
    def test_age_and_progress_are_distinct(self):
        clock = SourceClock(10)
        for item in (row(100000, 100010), row(100000, 121000),
                     row(99000, 130000), row(140000, 140000)):
            clock.observe(item)
        self.assertEqual(clock.report(4), {
            "source_timestamp_samples": 4, "unknown_source_timestamp_samples": 0,
            "adjacent_comparable_pairs": 3, "repeated_source_timestamp_pairs": 1,
            "regressed_source_timestamp_pairs": 1, "future_source_timestamp_samples": 0,
            "age_samples": 4, "min_age_ms": 0, "max_age_ms": 31000,
            "age_threshold_ms": 20000, "age_over_threshold_samples": 2})

    def test_unknown_future_and_failure_break_comparison(self):
        clock = SourceClock(10)
        for item in (row(100, 99), row(99, 100, "unavailable"),
                     row(80, None), row(True, 100), row(70, 70),
                     row(MAX_EPOCH_MS + 1, 100)):
            clock.observe(item)
        result = clock.report(5)
        self.assertEqual(result["source_timestamp_samples"], 3)
        self.assertEqual(result["unknown_source_timestamp_samples"], 2)
        self.assertEqual(result["adjacent_comparable_pairs"], 0)
        self.assertEqual(result["future_source_timestamp_samples"], 1)
        self.assertEqual(result["age_samples"], 1)
        self.assertEqual(result["min_age_ms"], 0)

    def test_legacy_and_threshold_boundary(self):
        clock = SourceClock(10)
        clock.observe({"status": "ok"})
        self.assertIsNone(clock.report(1)["max_age_ms"])
        clock.observe(row(100, 20100))
        clock.observe(row(101, 20102))
        self.assertEqual(clock.report(3)["age_over_threshold_samples"], 1)


if __name__ == "__main__":
    unittest.main()
