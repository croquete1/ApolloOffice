use super::Db;
use crate::{
    coordination::tests::two_installations, pipe::findings::vet_candidates, repository::Grant,
};
use serde_json::json;

const UPDATED: &str = "2026-10-19T10:00:00Z";

fn fixture() -> (Db, Grant) {
    let ((a, g), _) = two_installations();
    a.db.run(
        "insert into prs(repo,num,st,upd,d) values(?,1,'merged',?,?)",
        crate::pa![
            g.full.clone(),
            UPDATED.to_owned(),
            json!({"comment_seen_at":"old"}).to_string()
        ],
    );
    (a.db.clone(), g)
}

fn admit(db: &Db, g: &Grant) -> rusqlite::Result<bool> {
    let request = json!({"title":"Follow-up","body":"Verified comment",
        "url": format!("https://github.com/{}/pull/1", g.full),"why":"maintainer"});
    db.queue_followup_and_ack(g, 1, UPDATED, &["i3".into(), "c17".into()], &request, true)
}

#[test]
fn private_followup_is_usable_only_with_its_original_evidence() {
    let (db, g) = fixture();
    assert!(admit(&db, &g).unwrap());
    assert!(admit(&db, &g).unwrap());
    assert_eq!(db.n("select count(*) from jobs", vec![]), 1);
    let id = db.n("select id from jobs", vec![]);
    let next = db.jnew(
        &g.full,
        0,
        "fix",
        "next",
        "",
        "vet",
        "",
        json!({}),
        None,
        0.,
    );
    let original = db.try_jg(id).unwrap().unwrap();
    let rows = vet_candidates(&db, &g, next).unwrap();
    assert_eq!(rows, vec![json!({"id":id,"d":original.d})]);
    for (field, changed) in [
        ("body", json!("replacement")),
        ("title", json!("other")),
        ("source_comments", json!(["i3"])),
        ("after", json!(4)),
        ("ext", json!({"src":"other"})),
        ("hunt", json!({})),
        ("api", json!(true)),
        ("actions", json!({})),
    ] {
        let mut d = original.d.clone();
        d[field] = changed;
        db.run(
            "update jobs set d=? where id=?",
            crate::pa![d.to_string(), id],
        );
        assert!(vet_candidates(&db, &g, next).is_err(), "{field}");
        db.run(
            "update jobs set d=? where id=?",
            crate::pa![original.d.to_string(), id],
        );
        assert_eq!(vet_candidates(&db, &g, next).unwrap(), rows);
    }
    db.run("delete from cm where id='croquete1/r:c17'", vec![]);
    assert!(vet_candidates(&db, &g, next).is_err());
    db.run("insert into cm(id,t) values('croquete1/r:c17',1)", vec![]);
    assert_eq!(vet_candidates(&db, &g, next).unwrap(), rows);
    db.run(
        "update rp set merge_activation=lower(hex(randomblob(16)))",
        vec![],
    );
    let renewed = Grant::read(&db, &g.full, None).unwrap();
    assert_ne!(renewed, g);
    assert!(vet_candidates(&db, &renewed, next).is_err());
    assert!(vet_candidates(&db, &g, next).is_err());
}

#[test]
fn private_followup_receipt_and_grant_are_atomic_with_every_ack() {
    for fault in [
        "before insert on private_followups begin select raise(ignore); end",
        "before insert on private_followups begin select raise(abort,'fixture'); end",
        "after insert on private_followups begin update private_followups set observed='2026-10-19T10:00:01Z'; end",
        "after insert on cm begin delete from private_followups; end",
        "after update of d on prs begin update private_followups set fingerprint=lower(hex(randomblob(32))); end",
        "after update of d on prs begin delete from cm where id='croquete1/r:i3'; end",
        "after insert on cm begin update rp set merge_activation=lower(hex(randomblob(16))); end",
        "after update of d on prs begin delete from repository_jobs; end",
    ] {
        let (db, g) = fixture();
        db.0.lock().unwrap().execute_batch(&format!("create trigger during_followup {fault};")).unwrap();
        assert!(admit(&db, &g).is_err(), "{fault}");
        for table in ["jobs", "cm", "repository_jobs", "private_followups"] {
            assert_eq!(db.n(&format!("select count(*) from {table}"), vec![]),0, "{fault}");
        }
        assert_eq!(db.n("select count(*) from prs where json_extract(d,'$.comment_seen_at')='old'", vec![]),1);
        assert!(g.current(&db, None));
        db.0.lock().unwrap().execute_batch("drop trigger during_followup").unwrap();
        assert!(admit(&db, &g).unwrap());
        assert_eq!(db.n("select count(*) from private_followups",vec![]),1);
        assert_eq!(db.n("select count(*) from cm",vec![]),2);
        db.0.lock().unwrap().execute_batch("delete from jobs").unwrap();
        assert_eq!(db.n("select count(*) from private_followups",vec![]),0);
    }
}

#[test]
fn private_followup_migration_never_certifies_an_old_job() {
    for (old, expected) in [
        (22_i64, super::SCHEMA_VERSION),
        (23, super::UNTRUSTED_SCHEMA_VERSION),
    ] {
        let (db, g) = fixture();
        assert!(admit(&db, &g).unwrap());
        let job = db
            .try_jg(db.n("select id from jobs", vec![]))
            .unwrap()
            .unwrap();
        super::followup::check(&db, &g, &job).unwrap();
        {
            let mut c = db.0.lock().unwrap();
            c.execute_batch("drop trigger private_followup_removed; drop table private_followups;")
                .unwrap();
            if old == 23 {
                c.execute("insert into hs(id,trust) values('locked','trusted')", [])
                    .unwrap();
            }
            c.pragma_update(None, "user_version", old).unwrap();
            super::init(&mut c).unwrap();
            super::init(&mut c).unwrap();
            let version: i64 = c
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            assert_eq!(version, expected);
        }
        assert_eq!(db.n("select count(*) from private_followups", vec![]), 0);
        assert_eq!(db.try_jg(job.id).unwrap().unwrap().d, job.d);
        assert_eq!(db.n("select count(*) from cm", vec![]), 2);
        assert!(super::followup::check(&db, &g, &job).is_err());
    }
}
