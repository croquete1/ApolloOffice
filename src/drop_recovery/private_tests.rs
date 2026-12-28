use super::*;
use crate::{coordination::tests::two_installations, sh::private};

#[test]
fn retry_rejects_repeated_json_keys_and_raw_replacement_of_the_observation() {
    let (a, job) = prepared_drop();
    let raw = job.d.to_string();
    let duplicate = format!(r#"{{"h":"local",{}"#, &raw[1..]);
    for value in [duplicate, format!(" {raw}")] {
        let (prior, snap) = recovery_job(&a, job.id).unwrap();
        a.db.run("update jobs set d=? where id=?", pa![value.clone(), job.id]);
        assert_eq!(retry_snapshot(&a, &prior, &snap, false), Ok(false));
        assert_eq!(a.db.observe_retry(job.id).unwrap().version().0, value);
        if !value.starts_with(' ') {
            assert!(recovery_job(&a, job.id).is_err());
        }
        a.db.run("update jobs set d=? where id=?", pa![raw.clone(), job.id]);
    }
    assert_eq!(retry(&a, job.id, false), Ok(true));
}

#[test]
fn retry_rolls_back_conflicting_issue_appearing_at_commit() {
    let (a, job) = prepared_drop();
    a.db.run(
        "create trigger other_issue after update of st on jobs when old.st='drop'
        begin insert into jobs(repo,num,kind,title,url,st,t0,t1)
        values(new.repo,new.num,'fix','Other',new.url,'ready',new.t0,new.t1); end",
        vec![],
    );
    assert_ne!(retry(&a, job.id, false), Ok(true));
    assert_eq!(a.db.n("select count(*) from jobs where num=42", pa![]), 1);
    let unchanged = a.db.jg(job.id).unwrap();
    assert_eq!(unchanged.st, "drop");
    assert_eq!(unchanged.d, job.d);
    a.db.run("drop trigger other_issue", vec![]);
    assert_eq!(retry(&a, job.id, false), Ok(true));
}

fn prepared_drop() -> (Ax, Job) {
    let ((mut a, _), _) = two_installations();
    private::tests::configure(&mut a, "local", None);
    a.db.run(
        "update rp set ci='cargo test',auto_recover_drops=1 where full='croquete1/r'",
        vec![],
    );
    let grant = Grant::read(&a.db, "croquete1/r", None).unwrap();
    let id = a.db.jnew(
        &grant.full,
        42,
        "fix",
        "Retry",
        "https://github.com/croquete1/r/issues/42",
        "drop",
        "machine kept failing",
        json!({"h":"local"}),
        None,
        0.0,
    );
    let mut job = a.db.try_jg(id).unwrap().unwrap();
    let sha = "a".repeat(40);
    job.d = json!({
        "private_worker": private::reserve(&a, &job, &grant).unwrap(),
        "private_grant": grant.evidence(), "private_source":{"base":{"branch":"main","sha":sha},"topic":null},
        "h":"local", "base":sha, "br":"fix/42-retry","mn":"main",
        "staged_red":{"sha":sha}, "red_output":"old output","repro":{"old":true},
        "private_preview":"b".repeat(32),"proof":{"a_exit":1},"last_review":{"t":1},
        "author":"old","ms":["old"],"ci_evidence":{"candidate":sha}, "hint":"old hint",
        "source_updated_at":"2026-01-01T00:00:00Z"
    });
    a.db.jset(id, &[("d", job.d)]);
    let dropped = a.db.try_jg(id).unwrap().unwrap();
    (a, dropped)
}

#[test]
fn private_retry_retains_machine_but_requires_fresh_vet_and_checkout() {
    let (a, job) = prepared_drop();
    assert_eq!(retry(&a, job.id, false), Ok(true));
    let after = a.db.try_jg(job.id).unwrap().unwrap();
    assert_eq!(after.h(), "local");
    assert_eq!(after.d["private_worker"], job.d["private_worker"]);
    assert_eq!(after.st, "vet");
    for name in [
        "br",
        "base",
        "mn",
        "private_grant",
        "private_source",
        "private_preview",
        "staged_red",
        "red_output",
        "repro",
        "proof",
        "ci_evidence",
        "last_review",
        "author",
        "ms",
        "hint",
    ] {
        assert!(after.d.get(name).is_none(), "{name}");
    }
    assert_eq!(after.d["source_updated_at"], job.d["source_updated_at"]);
    assert_eq!(after.d["drop_history"][0]["reason"], job.why);
    private::verify_job(&a, &after).unwrap();
    assert!(
        private::binding(&a, &after).is_err(),
        "Vet must not authorize Docker commands"
    );
    a.db.try_ks("cpu:local", &json!(2)).unwrap();
    assert!(private::verify_job(&a, &after).is_err());
}

#[test]
fn private_retry_refuses_detached_and_uncertain_drops_without_writing() {
    for name in [
        "private_source",
        "private_grant",
        "private_worker",
        "br",
        "h",
        "mn",
        "base",
        "private_approval",
        "publication_actor",
        "local_rewrite_intent",
        "private_rewritten_head",
        "published_sha",
    ] {
        let (a, mut job) = prepared_drop();
        job.d[name] = json!(false);
        a.db.jset(job.id, &[("d", job.d.clone())]);
        assert_ne!(retry(&a, job.id, false), Ok(true), "{name}");
        let after = a.db.try_jg(job.id).unwrap().unwrap();
        assert_eq!(after.st, "drop");
        assert_eq!(after.d, job.d);
    }
}

#[test]
fn private_retry_rolls_back_silent_worker_replacement_and_owner_cancel_clear() {
    let (a, job) = prepared_drop();
    let key = format!("kill:{}", job.id);
    a.db.try_ks(&key, &json!(true)).unwrap();
    a.db.run(
        "create trigger move_worker after update of st on jobs when old.st='drop'
        begin update kv set v='2' where k='cpu:local'; end",
        vec![],
    );
    assert_ne!(retry(&a, job.id, false), Ok(true));
    assert_eq!(a.db.kg("cpu:local"), 1);
    assert_eq!(a.db.kg(&key), true);
    assert_eq!(a.db.jg(job.id).unwrap().d, job.d);
    a.db.run("drop trigger move_worker", vec![]);
    assert_eq!(retry(&a, job.id, false), Ok(true));
    assert!(a.db.kg(&key).is_null());
}
