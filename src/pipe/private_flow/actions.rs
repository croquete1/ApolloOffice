//! Run the actual Actions poll, admission, Guard and Vet with a scoped
//! GitHub transport and the standalone provider process.
use super::*;

mod dispatch;
mod restart;

impl Fixture {
    pub(super) fn failed_action(&self) -> Value {
        let changed = self
            .newer_attempt_after
            .as_ref()
            .is_some_and(AfterCall::reached);
        json!({"id":41,"run_attempt":if changed {2} else {1},"workflow_id":37,
            "event":"push","status":"completed","conclusion":"failure","head_branch":"main",
            "head_sha":self.base,"head_commit":{"id":self.base},"actor":self.actor(),
            "triggering_actor":self.actor(),"repository":self.repository(),
            "head_repository":self.repository(),"url":format!("https://api.github.com/repos/{REPO}/actions/runs/41"),
            "pull_requests":[]})
    }
}

fn action_job(a: &Ax) -> Job {
    assert_eq!(
        a.db.try_n("select count(*) from actions_failures", pa![])
            .unwrap(),
        1
    );
    let id =
        a.db.try_n(
            "select job from actions_failures where run=41 and attempt=1",
            pa![],
        )
        .unwrap();
    let j = a.db.try_jg(id).unwrap().unwrap();
    assert_eq!(j.d["actions"]["attempt"], 1);
    assert_eq!(j.repo, REPO);
    assert_eq!(j.num, 0);
    j
}

async fn admit(a: &Ax, provider: &Provider) -> i64 {
    let before = provider.calls();
    crate::actions::once(a).await.unwrap();
    let job = action_job(a);
    assert_eq!(job.st, "vet");
    assert_eq!(provider.calls(), before);
    let base = REMOTE_IO.with(|io| io.borrow().base.clone());
    provider.expected(&format!("from: GitHub Actions\nGitHub Actions workflow 37 failed on {base}\n\nRun 41, attempt 1 failed on the default branch at commit {base}. Reproduce the failure using the configured repository checks."));
    provider.answer("guard.json", &json!({"r":{"inj":false}}));
    provider.answer(
        "vet.json",
        &json!({"ok":true,"why":"verified","cx":"simple","hint":"fresh"}),
    );
    job.id
}

fn assert_ready(a: &Ax, id: i64, provider: &Provider, calls: u64) -> Job {
    let j = action_job(a);
    assert_eq!(j.id, id);
    assert_eq!(j.st, "ready", "{}", j.why);
    assert_eq!(j.d["hint"], "fresh");
    assert!(j.d.get("private_vet_receipt").is_none());
    assert_eq!(provider.calls(), calls);
    assert!(!crate::wk::admit_vet(a, id));
    effects(0, 0);
    j
}

pub(super) async fn checkout(a: &Ax, provider: &Provider) {
    let before = provider.calls();
    let finding =
        a.db.try_n(
            "select id from jobs where st='vet' and json_type(d,'$.hunt_origin')='object'",
            pa![],
        )
        .unwrap();
    let expected=format!("id=\"find{finding}\">\nOffice find {finding}: File mismatch\nwhere: value\nUnexpected value Where: value Proof: Comparison failed");
    std::fs::write(provider.root.join("finding"), expected).unwrap();
    provider.answer(
        "twin.json",
        &json!({"dup":false,"pr":0,"find":0,"why":"different failure"}),
    );
    provider.answer(
        "repro.json",
        &json!({"ok":false,"how":"checks passed in fixture"}),
    );
    let id = admit(a, provider).await;
    Box::pin(crate::wk::exercise_private_vet(a, id))
        .await
        .unwrap();
    let ready = assert_ready(a, id, provider, before + 3);
    assert!(ready.d.get("private_worker").is_none());
    Box::pin(go(a, id, "local")).await;
    let finished = action_job(a);
    assert_eq!(finished.st, "drop", "{}", finished.why);
    assert_eq!(finished.why, "not reproducible");
    assert_eq!(
        finished.d["private_source"]["base"]["sha"],
        finished.d["actions"]["sha"]
    );
    assert_eq!(finished.d["base"], finished.d["actions"]["sha"]);
    assert_eq!(finished.h(), "local");
    let grant = crate::repository::Grant::read(&a.db, REPO, Some(id)).unwrap();
    assert_eq!(finished.d["private_grant"], grant.evidence());
    assert_eq!(
        finished.d["private_worker"],
        crate::sh::private::reserve(a, &finished, &grant).unwrap()
    );
    // The durable scope must still identify the checkout, but terminal
    // jobs have no authorization to run further commands there.
    assert!(crate::sh::private::verify_job(a, &finished).is_err());
    assert_eq!(provider.calls(), before + 5);
    Box::pin(go(a, id, "local")).await;
    assert_eq!(provider.calls(), before + 5);
    assert_eq!(action_job(a).id, id);
    effects(0, 0);
    eprintln!("Private Actions confirmed poll, Guard, Vet, duplicate check, Docker checkout and two unsuccessful reproduction attempts");
}

#[tokio::test]
async fn reactivation_cannot_authorize_work_from_the_previous_poll() {
    let _lock = crate::test_support::lock_provider_command_env().await;
    let (a, _approval, provider) = configured_app();
    REMOTE_IO
        .scope(RefCell::new(Fixture::new(&a)), async {
            let id = admit(&a, &provider).await;
            let before = crate::repository::Grant::read(&a.db, REPO, Some(id)).unwrap();
            a.db.0
                .lock()
                .unwrap()
                .execute_batch(
                    "update rp set on_=0;
             update repository_bindings set approved=1;
             update rp set on_=1;",
                )
                .unwrap();
            let after = crate::repository::Grant::read(&a.db, REPO, Some(id)).unwrap();
            assert_ne!(before.generation(), after.generation());
            assert!(!crate::wk::admit_vet(&a, id));
            let old = action_job(&a);
            assert!(after.verify_job(&a.db, &old).await.is_err());
            assert_eq!(provider.calls(), 0);
            assert_eq!(action_job(&a).st, "vet");
            crate::actions::recorded_job(&a.db, &after, &action_job(&a)).unwrap();
            effects(0, 0);
        })
        .await;
}

#[tokio::test]
async fn newer_attempt_revokes_the_pending_decision() {
    let _lock = crate::test_support::lock_provider_command_env().await;
    let (a, _approval, provider) = configured_app();
    REMOTE_IO
        .scope(RefCell::new(Fixture::new(&a)), async {
            let id = admit(&a, &provider).await;
            crate::actions::once(&a).await.unwrap();
            assert_eq!(action_job(&a).id, id);
            for (additional, reject) in [(0, false), (1, true), (2, true), (1, false), (2, false)] {
                provider.answer(
                    "guard.json",
                    &json!({"r":{"inj":reject&&additional==1,"why":"fixture"}}),
                );
                provider.answer(
                    "vet.json",
                    &json!({"ok":!reject,"why":"fixture","cx":"simple","hint":"fresh"}),
                );
                let at = provider.calls() + additional;
                REMOTE_IO.with(|io| io.borrow_mut().newer_attempt_after = Some(provider.after(at)));
                let started = now();
                let result = Box::pin(crate::wk::exercise_private_vet(&a, id)).await;
                assert_eq!(provider.calls(), at, "delta {additional}, {result:?}");
                assert_eq!(action_job(&a).st, "vet", "delta {additional}, {result:?}");
                assert!(matches!(result, Err(X::Defer(_))), "{result:?}");
                effects(0, 0);
                confirm_private_pause(&a, id, started);
            }
            REMOTE_IO.with(|io| io.borrow_mut().newer_attempt_after = None);
            let at = provider.calls() + 2;
            Box::pin(crate::wk::exercise_private_vet(&a, id))
                .await
                .unwrap();
            assert_ready(&a, id, &provider, at);
        })
        .await;
}

#[tokio::test]
async fn confirmation_needs_the_failure_receipt_even_on_resume() {
    let _lock = crate::test_support::lock_provider_command_env().await;
    let (a, _approval, provider) = configured_app();
    REMOTE_IO
        .scope(RefCell::new(Fixture::new(&a)), async {
            let id = admit(&a, &provider).await;
            for fault in [
                "delete from actions_failures where job=new.id",
                "update actions_failures set activation='' where job=new.id",
                "delete from coordination_completed",
                "update coordination_state set receipt='{}'",
                "delete from private_installation",
                "update rp set ci='updated' where full=new.repo",
            ] {
                let trigger = format!(
                    "create trigger lose_source after update of st on jobs
                     when old.st='vet' and new.st='ready' begin {fault}; end;"
                );
                a.db.0.lock().unwrap().execute_batch(&trigger).unwrap();
                let result = Box::pin(crate::wk::exercise_private_vet(&a, id)).await;
                assert_eq!(provider.calls(), 2, "{fault} {result:?}");
                assert_eq!(
                    a.db.try_jg(id).unwrap().unwrap().st,
                    "vet",
                    "{fault} {result:?}"
                );
                assert!(matches!(result, Err(X::Defer(_))), "{fault} {result:?}");
                assert_eq!(action_job(&a).id, id);
                assert_eq!(
                    a.db.try_n(
                        "select count(*) from vet_ready_intents where job=?",
                        pa![id]
                    )
                    .unwrap(),
                    1
                );
                effects(0, 0);
                a.db.0
                    .lock()
                    .unwrap()
                    .execute_batch("drop trigger lose_source")
                    .unwrap();
            }
            let raw: String =
                a.db.0
                    .lock()
                    .unwrap()
                    .query_row(
                        "select data from vet_ready_intents where job=?",
                        [id],
                        |r| r.get(0),
                    )
                    .unwrap();
            let data = crate::codex_usage::unique_json(&raw).unwrap();
            let mut missing = data.clone();
            missing
                .as_object_mut()
                .unwrap()
                .remove("private_vet_receipt")
                .unwrap();
            let mut changed = data;
            changed["hint"] = json!("replaced");
            for invalid in [
                changed.to_string(),
                missing.to_string(),
                format!("{{\"hint\":\"other\",{}", &raw[1..]),
            ] {
                let write = |from: &str, to: &str| {
                    assert_eq!(
                        a.db.0
                            .lock()
                            .unwrap()
                            .execute(
                                "update vet_ready_intents set data=? where job=? and data=?",
                                rusqlite::params![to, id, from]
                            )
                            .unwrap(),
                        1
                    );
                };
                write(&raw, &invalid);
                assert!(crate::wk::vet_schedulable(&a, id).is_err());
                let result = Box::pin(crate::wk::exercise_private_vet(&a, id)).await;
                assert_eq!(provider.calls(), 2, "{result:?}");
                assert_eq!(action_job(&a).st, "vet");
                assert!(matches!(result, Err(X::Defer(_))), "{result:?}");
                effects(0, 0);
                write(&invalid, &raw);
                assert!(crate::wk::vet_schedulable(&a, id).unwrap());
            }
            Box::pin(crate::wk::exercise_private_vet(&a, id))
                .await
                .unwrap();
            assert_ready(&a, id, &provider, 2);
        })
        .await;
}
