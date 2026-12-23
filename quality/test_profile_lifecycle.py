from contextlib import closing
from pathlib import Path
import sqlite3
import tempfile
import unittest

from profile_lifecycle import profile


class LifecycleProfileTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "office.db"
        with closing(sqlite3.connect(self.path)) as db, db:
            db.executescript("""
                create table jobs(id,repo,num,kind,st,pr);
                insert into jobs values(1,'o/r',1,'fix','done',100);
                create table job_phase_log(id integer primary key,job,st,t,origin);
                create table ev(j,w,m,t);
                insert into ev values(1,'repro','[local] takes o/r#1',215),
                                     (1,'repro','[local] takes o/r#1',905),
                                     (2,'repro','[local] takes o/r#1',225);
            """)
            states = "vet ready repro fix ci review gate approve submit gate submit gate submit done"
            for index, state in enumerate(states.split()):
                db.execute("insert into job_phase_log(job,st,t,origin) values(1,?,?,?)",
                           (state, (index + 1) * 100, "update" if index else "insert"))

    def test_split_ready_and_preserve_every_recovery_attempt(self):
        before = self.path.read_bytes()
        result = profile(self.path)
        self.assertEqual(result["queue_wait"], 15)
        self.assertEqual(result["pickup_to_repro"], 85)
        self.assertEqual(result["approval_wait"], 5)
        self.assertEqual(result["pickup_to_gate"], 95)
        self.assertEqual(result["submit_dispatch"], 100)
        self.assertEqual(result["publication_attempts"], [100, 100])
        self.assertEqual(result["publication_gates"], [100, 100])
        self.assertEqual(result["vet_to_done"], 1300)
        self.assertEqual(self.path.read_bytes(), before)

    def test_reject_incomplete_or_ambiguous_evidence(self):
        for fault in (
            "delete from ev where t=215",
            "delete from ev where t=905",
            "insert into ev values(1,'repro','[local] takes o/r#1',906)",
            "insert into ev values(1,'repro','[local] takes o/r#1',216)",
            "update job_phase_log set t=50 where id=5",
            "update job_phase_log set t=1e40 where id=14",
            "update job_phase_log set origin='update' where id=1",
            "delete from job_phase_log where id=12",
            "update jobs set st='submit'",
            "insert into jobs select * from jobs",
        ):
            with self.subTest(fault=fault):
                original = self.path.read_bytes()
                with closing(sqlite3.connect(self.path)) as db, db:
                    db.execute(fault)
                with self.assertRaises(ValueError):
                    profile(self.path)
                self.path.write_bytes(original)
