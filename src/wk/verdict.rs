//! A completed provider call with an unusable verdict is neither an approval
//! nor a rejection. Keep the queue item and rate-limit further paid attempts.
use super::{
    guard_unreadable, vet_job_matches_observation, vet_store_deferred, Ax, VetJobObservation, X,
};
use crate::db::now;
use rusqlite::{Error, OptionalExtension, Result, TransactionBehavior};

const INVALID_VERDICT_PAUSE_MS: i64 = 15 * 60 * 1000;
const REASON: &str = "Vet: incomplete or invalid verdict";
const SUSPENDED: &str = "Vet: private decision deferred";

fn postpone(a: &Ax, observed: &VetJobObservation, at: i64) -> Result<()> {
    postpone_for(a, observed, at, REASON)
}

pub(super) fn deferred(a: &Ax, observed: &VetJobObservation) -> super::R<()> {
    postpone_for(a, observed, now(), SUSPENDED)
        .map_err(|error| vet_store_deferred("Private Vet pause could not be confirmed", error))
}

fn postpone_for(a: &Ax, observed: &VetJobObservation, at: i64, reason: &str) -> Result<()> {
    let id = observed.job.id;
    let until = at
        .checked_add(INVALID_VERDICT_PAUSE_MS)
        .ok_or(Error::InvalidQuery)?;
    let mut c = a.db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let has_intent = || {
        tx.query_row(
            "select exists(select 1 from vet_ready_intents where job=?)",
            [id],
            |r| r.get::<_, bool>(0),
        )
    };
    // A confirmed local decision can be resumed immediately without I/O.
    if reason == SUSPENDED && has_intent()? {
        return Ok(());
    }
    let current =
        || -> Result<bool> { Ok(vet_job_matches_observation(&tx, observed)? && !has_intent()?) };
    if !current()? {
        return Err(Error::InvalidQuery);
    }
    let schedule = || {
        tx.query_row(
            "select manual_priority,admitted_at,retry_after,retry_reason from job_schedule where job=?",
            [id], |row| Ok((row.get::<_,Option<i64>>(0)?,row.get::<_,i64>(1)?,
                row.get::<_,i64>(2)?,row.get::<_,String>(3)?)),
        ).optional()
    };
    let (priority, admitted, deadline, previous) = schedule()?.unwrap_or_default();
    if deadline >= until || (reason == SUSPENDED && deadline > at && previous == REASON) {
        return Ok(());
    }
    if tx.execute(
        "insert into job_schedule(job,retry_after,retry_reason) values(?,?,?)
         on conflict(job) do update set retry_after=excluded.retry_after,retry_reason=excluded.retry_reason",
        rusqlite::params![id,until,reason],
    )? != 1 || schedule()? != Some((priority,admitted,until,reason.into())) || !current()? {
        return Err(Error::InvalidQuery);
    }
    tx.commit()
}

pub(super) fn invalid(a: &Ax, observed: &VetJobObservation) -> X {
    match postpone(a, observed, now()) {
        Ok(()) => X::Defer(format!("{REASON}. Retrying after the recorded pause")),
        Err(error) => vet_store_deferred("Vet response pause could not be confirmed", error),
    }
}

pub(super) fn guard_error(a: &Ax, observed: &VetJobObservation, error: X) -> X {
    if guard_unreadable(&error) {
        invalid(a, observed)
    } else {
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wk::{admit_vet, observe_vet_job};

    #[test]
    fn vet_invalid_verdict_preserves_work_and_unrelated_schedule_fields() {
        let ((a, g), _) = crate::coordination::tests::two_installations();
        let db = &a.db;
        let id = db.jnew(
            &g.full,
            1,
            "fix",
            "fixture",
            "url",
            "vet",
            "",
            serde_json::json!({}),
            None,
            0.,
        );
        let original = observe_vet_job(&a, id).unwrap().unwrap();
        assert!(admit_vet(&a, id));
        assert!(a.vtk.lock().unwrap().remove(&id));
        let at = now();
        for fault in [
            "before insert on job_schedule begin select raise(ignore); end",
            "before insert on job_schedule begin select raise(abort,'fixture'); end",
            "after insert on job_schedule begin update job_schedule set retry_after=0; end",
            "after insert on job_schedule begin update jobs set title='replacement'; end",
        ] {
            db.0.lock()
                .unwrap()
                .execute_batch(&format!("create trigger invalid_delay {fault};"))
                .unwrap();
            assert!(postpone(&a, &original, at).is_err());
            assert_eq!(db.n("select count(*) from job_schedule", vec![]), 0);
            assert_eq!(db.jg(id).unwrap().title, "fixture");
            db.0.lock()
                .unwrap()
                .execute_batch("drop trigger invalid_delay")
                .unwrap();
        }
        db.run(
            "insert into job_schedule(job,manual_priority,admitted_at) values(?,2,10)",
            crate::pa![id],
        );
        db.0.lock().unwrap().execute_batch("create trigger alter_delay after update on job_schedule begin update job_schedule set manual_priority=null; end").unwrap();
        assert!(postpone(&a, &original, at).is_err());
        assert_eq!(db.n("select manual_priority from job_schedule", vec![]), 2);
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger alter_delay")
            .unwrap();
        postpone(&a, &original, at).unwrap();
        assert!(!admit_vet(&a, id));
        assert_eq!(db.n("select count(*) from job_schedule where manual_priority=2 and admitted_at=10 and retry_after=? and retry_reason=?",
            crate::pa![at+INVALID_VERDICT_PAUSE_MS,REASON.to_owned()]),1);
        assert_eq!(db.jg(id).unwrap().st, "vet");
        db.run(
            "update job_schedule set retry_after=?,retry_reason='later'",
            crate::pa![at + 2 * INVALID_VERDICT_PAUSE_MS],
        );
        postpone(&a, &original, at).unwrap();
        assert_eq!(
            db.n(
                "select count(*) from job_schedule where retry_reason='later'",
                vec![]
            ),
            1
        );
        db.run("update job_schedule set retry_after=0", vec![]);
        db.run("update jobs set title='new request'", vec![]);
        assert!(postpone(&a, &original, at).is_err());
        assert!(admit_vet(&a, id));
    }
}
