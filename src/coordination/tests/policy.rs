use super::*;

pub(super) fn owner_only() -> Value {
    json!([{"id":OWNER,"login":"croquete1","type":"User",
        "url":"https://api.github.com/users/croquete1","permissions":{"admin":true,"push":true}}])
}

#[tokio::test]
async fn control_requires_just_the_owner_before_either_installation_writes() {
    let owner = owner_only()[0].clone();
    let mut cases = vec![
        json!([owner, {"id":7,"login":"outside"}]),
        json!([owner, owner]),
        json!([]),
        Value::Null,
        json!({"users":[owner]}),
    ];
    for (field, invalid) in [
        ("/id", json!(7)),
        ("/login", json!("outside")),
        ("/url", json!("https://example.invalid")),
        ("/type", json!("Bot")),
        ("/permissions/admin", json!(1)),
        ("/permissions/push", Value::Null),
    ] {
        let mut changed = owner.clone();
        *changed.pointer_mut(field).unwrap() = invalid;
        cases.push(json!([changed]));
    }
    for invalid in cases {
        for instance in [A, B] {
            let (db, g) = install(Db::mem(), instance);
            let mut api = Fixture::default();
            let operation = Operation::pull(&g, 9, &["reply", "one"]).unwrap();
            api.state.lock().unwrap().collaborators = Some(invalid.clone());
            assert!(operation.reserve(&mut api, &db, instance).await.is_err());
            assert_eq!(api.state.lock().unwrap().writes, 0);
            assert_eq!(db.n("select count(*) from coordination_state", vec![]), 0);
            api.state.lock().unwrap().collaborators = None;
            operation.reserve(&mut api, &db, instance).await.unwrap();
            assert_eq!(api.state.lock().unwrap().applied, 2);
        }
    }
}

#[tokio::test]
async fn first_intent_checks_all_mutations_and_readbacks_within_the_original_budget() {
    let (db, g) = install(Db::mem(), A);
    let mut api = Fixture::default();
    let op = Operation::pull(&g, 8, &["reply", "first"]).unwrap();
    op.reserve(&mut api, &db, A).await.unwrap();
    let git = api.state.lock().unwrap();
    assert_eq!(git.requests, 32);
    assert_eq!(git.collaborator_reads, 5);
    assert_eq!((git.writes, git.attempted, git.applied), (4, 2, 2));
}

#[tokio::test]
async fn every_remote_change_and_the_last_readback_require_the_owner() {
    for stop in 1..=5 {
        let (db, g) = install(Db::mem(), A);
        let mut api = Fixture::default();
        api.state.lock().unwrap().revoke_on_read = Some(stop);
        let operation = Operation::pull(&g, 9, &["reply", "one"]).unwrap();
        assert!(matches!(
            operation.reserve(&mut api, &db, A).await,
            Err(Error::Revoked)
        ));
        let git = api.state.lock().unwrap();
        assert_eq!((git.collaborator_reads, git.writes), (stop, stop - 1));
        assert_eq!(git.applied, (stop - 1) / 2);
        let observed = ledger::load(&db.0.lock().unwrap(), &Task::pull(&g, 9).unwrap().0).unwrap();
        if stop == 1 {
            assert!(observed.is_none());
        } else {
            let row = observed.unwrap();
            assert_eq!(row.stage, Stage::Publishing);
            assert_eq!(
                row.record.phase,
                if stop <= 3 {
                    Phase::Owned
                } else {
                    Phase::Intent
                }
            );
        }
    }
}

#[tokio::test]
async fn first_intent_fault_rolls_back_confirmation_and_reopens_without_replaying_the_claim() {
    for (timing, change) in [
        ("before", "select raise(ignore)"),
        ("before", "select raise(abort,'storage')"),
        (
            "after",
            "update coordination_state set receipt='{}' where task=new.task",
        ),
        ("after", "update rp set on_=0"),
    ] {
        let (dir, _guard) = crate::test_support::protected_directory();
        let path = dir.join("state.db");
        let (db, g) = install(Db::open(&path).unwrap(), A);
        let mut api = Fixture::default();
        let task = Task::pull(&g, 9).unwrap();
        let operation = Operation::pull(&g, 9, &["reply", "one"]).unwrap();
        db.0.lock()
            .unwrap()
            .execute_batch(&format!(
                "create trigger fault {timing} update on coordination_state
             when case when json_valid(new.receipt) then
                 json_extract(new.receipt,'$.stage')='creating'
                 and json_extract(new.receipt,'$.record.phase')='intent'
             else 0 end
             begin {change}; end;"
            ))
            .unwrap();
        assert!(
            operation.reserve(&mut api, &db, A).await.is_err(),
            "{change}"
        );
        let prior = ledger::load(&db.0.lock().unwrap(), &task.0)
            .unwrap()
            .unwrap();
        assert_eq!(
            (prior.stage, prior.record.phase),
            (Stage::Publishing, Phase::Owned)
        );
        assert_eq!(api.state.lock().unwrap().writes, 2);
        drop(db);

        let db = Db::open(&path).unwrap();
        assert_eq!(
            ledger::load(&db.0.lock().unwrap(), &task.0).unwrap(),
            Some(prior.clone())
        );
        assert!(g.current(&db, None));
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger fault")
            .unwrap();
        let confirmed = operation.reserve(&mut api, &db, A).await.unwrap();
        assert_eq!(confirmed.entry.parent, prior.sha.unwrap());
        assert_eq!(confirmed.entry.stage, Stage::Confirmed);
        let git = api.state.lock().unwrap();
        assert_eq!((git.writes, git.applied, git.branches.len()), (4, 2, 1));
    }
}
