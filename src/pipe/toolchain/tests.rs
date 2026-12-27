use super::super::{persist_worker_checkpoint, prepare_host_retry};
use crate::{app::Ax, coordination::tests::two_installations, db::Job, sh::private};
use serde_json::json;

fn fixture() -> (Ax, Job) {
    let ((mut a, grant), _) = two_installations();
    private::tests::configure(&mut a, "local", None);
    a.db.run("update rp set ci='true'", vec![]);
    let grant = crate::repository::Grant::read(&a.db, &grant.full, None).unwrap();
    let id = a.db.jnew(
        &grant.full,
        1,
        "fix",
        "test",
        "",
        "ready",
        "",
        json!({"h":"local"}),
        None,
        0.0,
    );
    let mut job = a.db.jg(id).unwrap();
    let mut data = job.d.clone();
    data["private_worker"] = json!(private::reserve(&a, &job, &grant).unwrap());
    persist_worker_checkpoint(&a, &mut job, data, None).unwrap();
    (a, job)
}

#[test]
fn fresh_private_host_retry_keeps_the_reserved_volume_without_claiming_a_checkout() {
    let (a, job) = fixture();
    let mut retry = job.clone();
    prepare_host_retry(&mut retry, 1, false, false, false);
    let observed = a.db.observe_retry(job.id).unwrap();
    a.db.defer_host_retry(&observed, &retry, 30_000, "retry")
        .unwrap();
    let saved = a.db.jg(job.id).unwrap();
    assert_eq!(saved.d["deferred_checkpoint"], "restart");
    assert_eq!(saved.d["private_worker"], job.d["private_worker"]);
    assert_eq!(saved.h(), "local");
    assert!(saved.d.get("rp").is_none());
    assert!(saved.d.get("rs").is_none());
    private::verify_job(&a, &saved).unwrap();
}

fn admit(a: &Ax, job: &Job, host: &str) -> bool {
    let reserved = std::cell::Cell::new(false);
    let admitted = super::super::record_ci_admission(a, &job.repo, host, "", job.id, &[], || {
        reserved.set(true)
    })
    .unwrap();
    assert_eq!(reserved.get(), admitted);
    admitted
}

#[test]
fn private_volume_affinity_does_not_exempt_a_fresh_job_from_admission() {
    let (a, job) = fixture();
    assert!(!admit(&a, &job, "other"));
    assert!(!admit(&a, &job, ""));
    a.db.jnew(
        &job.repo,
        2,
        "fix",
        "active",
        "",
        "repro",
        "",
        json!({}),
        None,
        0.0,
    );
    a.db.run("update rp set maxo=1", vec![]);
    assert!(!admit(&a, &job, "local"));
    a.db.run("update rp set maxo=3", vec![]);
    assert!(admit(&a, &job, "local"));
}

fn timed_out(tool: &str) -> crate::sh::Out {
    crate::sh::Out {
        c: 75,
        o: String::new(),
        e: format!("Private worker requires compatible Node and pnpm versions and verified project metadata ({tool} timed out)\n"),
    }
}

#[test]
fn only_unambiguous_supervisor_timeouts_can_request_retry() {
    for name in ["node", "npm", "pnpm", "yarn"] {
        let mut out = timed_out(name);
        assert_eq!(super::timeout(&out), Some(name));
        for code in [-1, 0, 1, 124, 137] {
            out.c = code;
            assert_eq!(super::timeout(&out), None);
        }
        let mut out = timed_out(name);
        out.o = "data".into();
        assert_eq!(super::timeout(&out), None);
        for noise in ["\n", " ", "different"] {
            let mut out = timed_out(name);
            out.e.push_str(noise);
            assert_eq!(super::timeout(&out), None);
        }
    }
    for name in ["", "metadata", "project metadata", "Node", "git", "npm\n"] {
        assert_eq!(super::timeout(&timed_out(name)), None);
    }
}

#[test]
fn private_preflight_retry_shares_the_machine_budget_and_never_resumes_work() {
    let (a, mut job) = fixture();
    assert!(super::Admission::observe(&a, &job).unwrap().is_none());
    for (i, delay) in [30_000, 60_000, 120_000, 240_000, 480_000]
        .into_iter()
        .enumerate()
    {
        assert!(admit(&a, &job, "local"));
        let admission = super::Admission::observe(&a, &job).unwrap().unwrap();
        let start = crate::db::now();
        assert!(
            matches!(admission.interrupted(&a, &timed_out("npm")), Some(crate::app::X::Back(s)) if s.is_empty())
        );
        job = a.db.jg(job.id).unwrap();
        assert_eq!(job.d["ir"], i + 1);
        assert_eq!(job.d["deferred_checkpoint"], "restart");
        private::verify_job(&a, &job).unwrap();
        let after =
            a.db.try_n(
                "select retry_after from job_schedule where job=?",
                crate::pa![job.id],
            )
            .unwrap();
        assert!((start + delay..=crate::db::now() + delay).contains(&after));
        assert!(matches!(
            super::super::record_ci_admission(&a, &job.repo, "local", "", job.id, &[], || panic!(
                "admission during cooldown"
            )),
            Err(rusqlite::Error::QueryReturnedNoRows)
        ));
        a.db.run("update job_schedule set retry_after=1", vec![]);
    }
    assert!(admit(&a, &job, "local"));
    assert!(super::Admission::observe(&a, &job).unwrap().is_none());
    for invalid in [
        json!(-1),
        json!(i64::MAX),
        json!(1.5),
        json!(null),
        json!("1"),
    ] {
        job.d["ir"] = invalid;
        assert!(super::Admission::observe(&a, &job).unwrap().is_none());
    }
    job.d["ir"] = json!(0);
    for key in [
        "rp",
        "rs",
        "private_source",
        "private_grant",
        "base",
        "br",
        "proof",
        "staged_red",
        "pr_ci_checkpoint",
        "fix_push_intent",
    ] {
        let mut old = job.clone();
        old.d[key] = json!(true);
        assert!(
            super::Admission::observe(&a, &old).unwrap().is_none(),
            "{key}"
        );
    }
}

#[test]
fn private_timeout_rejects_stale_admission_and_rolls_back_silent_changes() {
    let (a, job) = fixture();
    assert!(admit(&a, &job, "local"));
    let admission = super::Admission::observe(&a, &job).unwrap().unwrap();
    for mode in ["ignore", "abort, 'schedule write failed'"] {
        a.db.0.lock().unwrap().execute_batch(&format!(
            "create trigger ignore_retry before update of retry_after on job_schedule begin select raise({mode}); end;"
        )).unwrap();
        assert!(admission.defer(&a, 90_000, "timeout").is_err());
        assert_eq!(a.db.jg(job.id).unwrap(), job);
        assert_eq!(
            a.db.try_n(
                "select retry_after from job_schedule where job=?",
                crate::pa![job.id]
            )
            .unwrap(),
            0
        );
        a.db.run("drop trigger ignore_retry", vec![]);
    }
    for change in [
        "update jobs set d=json_set(d,'$.ir',99) where id=new.job",
        "update job_schedule set admitted_at=0 where job=new.job",
        "update job_schedule set manual_priority=2 where job=new.job",
        "update job_schedule set retry_after=0 where job=new.job",
        "update hs set on_=0 where id='local'",
        "insert into kv(k,v) values('kill:'||new.job,'true')",
        "update rp set on_=0",
    ] {
        a.db.0.lock().unwrap().execute_batch(&format!(
            "create trigger corrupt_schedule after update of retry_after on job_schedule begin {change}; end;"
        )).unwrap();
        assert!(admission.defer(&a, 90_000, "timeout").is_err(), "{change}");
        assert_eq!(a.db.jg(job.id).unwrap(), job);
        assert_eq!(
            a.db.try_n(
                "select retry_after from job_schedule where job=?",
                crate::pa![job.id]
            )
            .unwrap(),
            0
        );
        private::verify_job(&a, &job).unwrap();
        a.db.run("drop trigger corrupt_schedule", vec![]);
    }
    a.db.run("update job_schedule set manual_priority=3", vec![]);
    assert!(admission.defer(&a, 90_000, "timeout").is_err());
    let latest = super::Admission::observe(&a, &job).unwrap().unwrap();
    latest.defer(&a, 100_000, "confirmed").unwrap();
    assert!(latest.defer(&a, 200_000, "replay").is_err());
    assert_eq!(a.db.jg(job.id).unwrap().d["ir"], 1);
    assert_eq!(a.db.try_n("select retry_after from job_schedule where manual_priority=3 and retry_reason='confirmed'", vec![]).unwrap(), 100_000);
}

#[test]
fn refused_schedule_cannot_immediately_reenter_the_same_job_or_replace_a_newer_one() {
    for concurrent in [false, true] {
        let (a, job) = fixture();
        assert!(admit(&a, &job, "local"));
        let admission = super::Admission::observe(&a, &job).unwrap().unwrap();
        a.db.0
            .lock()
            .unwrap()
            .execute_batch(
                "create trigger ignore_retry before update of retry_after on job_schedule
            when new.retry_after>0 begin select raise(ignore); end;",
            )
            .unwrap();
        if concurrent {
            a.db.run("update job_schedule set manual_priority=3", vec![]);
        }
        let result = admission.interrupted(&a, &timed_out("yarn"));
        assert!(matches!(result, Some(crate::app::X::Back(s)) if s.is_empty()));
        let current = a.db.jg(job.id).unwrap();
        if concurrent {
            assert_eq!(current, job);
            assert_eq!(
                a.db.try_n(
                    "select manual_priority from job_schedule where job=?",
                    crate::pa![job.id]
                )
                .unwrap(),
                3
            );
        } else {
            assert_eq!(current.st, "drop");
            assert_eq!(
                current.why,
                "Private preflight timed out checking yarn. Retry could not be recorded"
            );
            assert_eq!(current.d, job.d);
            assert!(matches!(
                super::super::record_ci_admission(
                    &a,
                    &job.repo,
                    "local",
                    "",
                    job.id,
                    &[],
                    || panic!("unconfirmed retry was admitted")
                ),
                Err(rusqlite::Error::QueryReturnedNoRows)
            ));
        }
    }
}
