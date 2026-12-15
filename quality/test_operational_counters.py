import unittest

from operational_counters import MAX_U64, coherent_counters, comparable_delta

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
        before = counts(10, 5, 2, 6, 3, 3)
        for after in (counts(10, 6, 2, 6, 3, 3), counts(11, 5, 3, 6, 3, 3),
                      counts(10, 5, 2, 6, 4, 3), counts(10, 5, 2, 6, 3, 4),
                      counts(9, 5, 2, 6, 3, 3), {**before, "generation": "b" * 32}):
            with self.subTest(after=after):
                self.assertIsNone(comparable_delta(before, after, KEYS))

    def test_unspawned_completion_requires_failure_in_snapshot_and_interval(self):
        before = counts(10, 5, 2, 6, 5, 3)
        impossible = counts(10, 5, 2, 8, 5, 3)
        self.assertTrue(coherent_counters(before))
        self.assertTrue(coherent_counters(impossible))
        self.assertIsNone(comparable_delta(before, impossible, KEYS))
        self.assertFalse(coherent_counters(counts(10, 5, 2, 8, 5, 2)))
        failed_to_spawn = counts(10, 5, 2, 8, 5, 5)
        self.assertEqual(comparable_delta(before, failed_to_spawn, KEYS),
                         dict(zip(KEYS, (0, 0, 0, 2, 0, 2))))
        self.assertTrue(coherent_counters(failed_to_spawn))

    def test_saturated_counter_cannot_prove_exact_change(self):
        before = counts(MAX_U64 - 1, 0, 0, 0, 0, 0)
        after = counts(MAX_U64, 0, 0, 0, 0, 0)
        self.assertIsNone(comparable_delta(before, after, KEYS))
        self.assertIsNone(comparable_delta(after, after, KEYS))


if __name__ == "__main__":
    unittest.main()
