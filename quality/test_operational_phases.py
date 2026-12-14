import json
import sqlite3
import unittest

from operational_phases import DAY_MS, summarize


class PhaseTests(unittest.TestCase):
    def setUp(self):
        self.conn = sqlite3.connect(":memory:")
        self.addCleanup(self.conn.close)
        self.conn.executescript("""
            create table job_phase_log(id integer primary key, job integer not null,
                st text, t integer not null, origin text not null);
            create index job_phase_log_job on job_phase_log(job,id);
        """)

    def insert(self, rows):
        self.conn.executemany("insert into job_phase_log values(?,?,?,?,?)", rows)

    def test_closed_intervals_use_job_and_insertion_order(self):
        self.insert([(1, 1, "ready", 90, "insert"), (2, 2, "fix", 95, "insert"),
                     (3, 1, "fix", 100, "update"), (4, 1, "ci", 150, "update"),
                     (5, 2, "done", 150, "update"), (6, 1, "done", 200, "update"),
                     (7, 3, "fix", 160, "insert")])
        out = summarize(self.conn, 100, 200)
        self.assertEqual(out["closing_transitions"], 3)
        self.assertEqual(out["phases"]["ready"]["total_ms"], 10)
        self.assertEqual(out["phases"]["fix"], {"samples": 2, "min_ms": 50,
                                                 "max_ms": 55, "total_ms": 105})
        self.assertIsNone(out["phases"]["ci"]["total_ms"])

    def test_missing_rollback_unknown_terminal_and_zero(self):
        self.insert([(1, 1, "fix", 120, "update"), (2, 2, "ready", 180, "insert"),
                     (3, 2, "fix", 140, "update"), (4, 3, "private", 110, "insert"),
                     (5, 3, "fix", 150, "update"), (6, 4, "done", 100, "insert"),
                     (7, 4, "ready", 160, "update"), (8, 5, "fix", 170, "insert"),
                     (9, 5, "ci", 170, "update")])
        out = summarize(self.conn, 100, 200)
        self.assertEqual(out["closing_transitions"], 5)
        self.assertEqual(out["excluded"], {"missing_predecessor": 1,
            "invalid_predecessor": 1, "unknown_phase": 1, "terminal_predecessor": 1})
        self.assertEqual(out["phases"]["fix"]["total_ms"], 0)
        self.assertNotIn("private", json.dumps(out))

    def test_parked_state_is_measured_separately_from_execution(self):
        self.insert([(1, 1, "ready", 90, "insert"), (2, 1, "park", 120, "update"),
                     (3, 1, "drop", 180, "update")])
        out = summarize(self.conn, 100, 200)
        self.assertEqual(out["closing_transitions"], 2)
        self.assertEqual(out["phases"]["ready"]["total_ms"], 30)
        self.assertEqual(out["phases"]["park"]["total_ms"], 60)
        self.assertEqual(out["excluded"]["unknown_phase"], 0)

    def test_empty_invalid_window_and_missing_schema(self):
        self.assertIsNone(summarize(self.conn, 100, 200)["phases"]["fix"]["min_ms"])
        for start, end in ((0, 100), (100, 100), (1, DAY_MS + 2), (True, 100)):
            with self.assertRaises(ValueError):
                summarize(self.conn, start, end)
        self.conn.execute("drop table job_phase_log")
        with self.assertRaises(sqlite3.Error):
            summarize(self.conn, 100, 200)


if __name__ == "__main__":
    unittest.main()
