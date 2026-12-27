use super::*;

async fn observe(a: &Ax, g: &Grant, runs: &[i64]) {
    let ticket = ledger::reserve(&a.db, g, now()).unwrap().unwrap();
    let mut api = approved_api(g, runs, None);
    sync(a, g, &ticket, &mut api).await.unwrap();
    api.complete();
}

fn jobs(a: &Ax) -> i64 {
    a.db.try_n("select count(*) from jobs", vec![]).unwrap()
}

fn claimed(a: &Ax) -> i64 {
    a.db.try_n("select count(*) from coordination_state", vec![])
        .unwrap()
}

#[tokio::test]
async fn admission_keeps_the_exact_observation_and_confirmed_claim_through_external_io() {
    let mut accepted = Vec::new();
    for sql in [
        "delete from coordination_state",
        "update coordination_state set receipt=json_set(receipt,'$.sha','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa')",
        "update actions_cursor set batch='bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';
         update actions_failures set batch='bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'",
        "update actions_cursor set not_before=not_before+100",
        "update actions_failures set checked=checked+1",
    ] {
        let ((a, g), _) = crate::coordination::tests::two_installations();
        observe(&a, &g, &[41]).await;
        let mut calls = 0;
        let result=promote(&a, &g, || {
            calls+=1;
            assert_eq!(claimed(&a), 1);
            a.db.0.lock().unwrap().execute_batch(sql).unwrap();
            std::future::ready(Ok(approved_api(&g, &[], Some(41))))
        }).await;
        assert_eq!(calls, 1);
        if result.is_ok() || jobs(&a)!=0 {
            accepted.push(sql);
        }
    }
    assert!(
        accepted.is_empty(),
        "queued after concurrent change: {accepted:?}"
    );
}

#[tokio::test]
async fn no_failure_details_are_requested_after_a_concurrent_pause_or_lost_claim() {
    for sql in [
        "delete from coordination_state",
        "update actions_failures set checked=checked+1",
        "insert into actions_quota(slot,resume) values(1,4102444800000)",
    ] {
        let ((a, g), _) = crate::coordination::tests::two_installations();
        observe(&a, &g, &[41]).await;
        let mut credentials = 0;
        let result = promote(&a, &g, || {
            credentials += 1;
            assert_eq!(claimed(&a), 1);
            a.db.0.lock().unwrap().execute_batch(sql).unwrap();
            // This transport panics on any request, including GET /user.
            std::future::ready(Ok(Fixture::default()))
        })
        .await;
        assert!(result.is_err(), "{sql}");
        assert_eq!(credentials, 1);
        assert_eq!(jobs(&a), 0);
    }
}

#[tokio::test]
async fn admission_rechecks_the_claim_and_failure_after_inserting_a_job() {
    let mut accepted = Vec::new();
    for change in [
        "delete from coordination_state",
        "update actions_failures set batch='bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'",
        "update actions_failures set checked=checked+1",
        "update actions_failures set activation=''",
        "insert into actions_quota(slot,resume) values(1,4102444800000)",
    ] {
        let ((a, g), _) = crate::coordination::tests::two_installations();
        observe(&a, &g, &[41]).await;
        a.db.0
            .lock()
            .unwrap()
            .execute_batch(&format!(
            "create trigger corrupt after update of job on actions_failures begin {change}; end"
        ))
            .unwrap();
        let mut calls = 0;
        let result = promote(&a, &g, || {
            calls += 1;
            std::future::ready(Ok(approved_api(&g, &[], Some(41))))
        })
        .await;
        assert_eq!(calls, 1);
        if result.is_ok() || jobs(&a) != 0 {
            accepted.push(change);
            continue;
        }
        assert_eq!(claimed(&a), 1);
        assert_eq!(
            a.db.try_n(
                "select count(*) from actions_failures where job is null",
                vec![]
            )
            .unwrap(),
            1
        );
        a.db.run("drop trigger corrupt", vec![]);
        a.db.run("update actions_cursor set not_before=0", vec![]);
        observe(&a, &g, &[41]).await;
        promote(&a, &g, || {
            std::future::ready(Ok(approved_api(&g, &[], Some(41))))
        })
        .await
        .unwrap();
        assert_eq!(jobs(&a), 1);
    }
    assert!(accepted.is_empty(), "missing rollback: {accepted:?}");
}

#[tokio::test]
async fn admission_never_rotates_an_unattempted_failure_behind_a_blocked_peer() {
    let ((a, g), _) = crate::coordination::tests::two_installations();
    observe(&a, &g, &[41, 42]).await;
    let mut calls = 0;
    let outcome = promote(&a, &g, || {
        calls += 1;
        std::future::ready(Err::<Fixture, _>(Error::Unavailable))
    })
    .await;
    assert_eq!(outcome, Err(Error::Unavailable));
    assert_eq!(calls, 1);
    assert_eq!(jobs(&a), 0);
    assert_eq!(claimed(&a), 1);
    let checked = |run: i64| {
        a.db.try_n(
            "select checked from actions_failures where run=?",
            vec![Box::new(run)],
        )
        .unwrap()
    };
    assert!(checked(41) > 0);
    assert_eq!(checked(42), 0);
    a.db.run("update actions_cursor set not_before=0", vec![]);
    observe(&a, &g, &[41, 42]).await;
    let mut calls = 0;
    let outcome = promote(&a, &g, || {
        calls += 1;
        std::future::ready(if calls == 1 {
            Ok(approved_api(&g, &[], Some(42)))
        } else {
            Err(Error::Unavailable)
        })
    })
    .await;
    assert_eq!(outcome, Err(Error::Unavailable));
    assert_eq!(calls, 2);
    assert_eq!(jobs(&a), 1);
    assert_eq!(
        a.db.try_n(
            "select run from actions_failures where job is not null",
            vec![]
        )
        .unwrap(),
        42
    );
}

#[tokio::test]
async fn admission_rolls_back_an_invalidated_cursor_before_any_remote_claim() {
    let ((a, g), _) = crate::coordination::tests::two_installations();
    observe(&a, &g, &[41]).await;
    a.db.run("create trigger corrupt after update of checked on actions_failures begin update actions_cursor set ticket='new'; end",vec![]);
    let mut calls = 0;
    let outcome = promote(&a, &g, || {
        calls += 1;
        std::future::ready(Ok(approved_api(&g, &[], Some(41))))
    })
    .await;
    assert!(outcome.is_err());
    assert_eq!((calls, claimed(&a), jobs(&a)), (0, 0, 0));
    assert_eq!(
        a.db.try_n("select checked from actions_failures", vec![])
            .unwrap(),
        0
    );
    a.db.run("drop trigger corrupt", vec![]);
    promote(&a, &g, || {
        std::future::ready(Ok(approved_api(&g, &[], Some(41))))
    })
    .await
    .unwrap();
    assert_eq!(jobs(&a), 1);
}
