import unittest

from operational_counters import MAX_U64, comparable_delta

KEYS = ("attempts", "api_attempts", "paginated_api_attempts", "completed", "spawned", "failed")


def counts(*values):
    return {"generation": "a" * 32, **dict(zip(KEYS, values))}


class CounterTests(unittest.TestCase):
    def test_completion_may_precede_no_new_attempts(self):
        before = counts(10, 5, 2, 6, 5, 1)
        after = counts(10, 5, 2, 8, 7, 2)
        self.assertEqual(comparable_delta(before, after, KEYS), dict(zip(KEYS, (0, 0, 0, 2, 2, 1))))
        self.assertEqual(comparable_delta(after, after, KEYS), dict.fromkeys(KEYS, 0))

    def test_individually_valid_snapshots_can_have_impossible_deltas(self):
        before = counts(10, 5, 2, 6, 3, 1)
        for after in (counts(10, 6, 2, 6, 3, 1), counts(11, 5, 3, 6, 3, 1),
                      counts(10, 5, 2, 6, 4, 1), counts(10, 5, 2, 6, 3, 2),
                      counts(9, 5, 2, 6, 3, 1), {**before, "generation": "b" * 32}):
            with self.subTest(after=after):
                self.assertIsNone(comparable_delta(before, after, KEYS))

    def test_saturated_counter_cannot_prove_exact_change(self):
        before = counts(MAX_U64 - 1, 0, 0, 0, 0, 0)
        after = counts(MAX_U64, 0, 0, 0, 0, 0)
        self.assertIsNone(comparable_delta(before, after, KEYS))
        self.assertIsNone(comparable_delta(after, after, KEYS))


if __name__ == "__main__":
    unittest.main()
