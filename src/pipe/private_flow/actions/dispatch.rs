use super::*;

fn no_provider_cost(a: &Ax, id: i64, provider: &Provider) {
    assert_eq!(provider.calls(), 0);
    assert_eq!(a.db.try_n("select count(*) from cost", pa![]).unwrap(), 0);
    let j = action_job(a);
    assert_eq!(j.id, id);
    assert_eq!(j.st, "vet");
    assert!(j.d.get("dispatch_changed").is_none());
    effects(0, 0);
}

#[tokio::test]
async fn dispatch_guard_rechecks_remote_intent_before_guard() {
    let _lock = crate::test_support::lock_provider_command_env().await;
    let (a, _approval, provider) = configured_app();
    REMOTE_IO
        .scope(RefCell::new(Fixture::new(&a)), async {
            let id = admit(&a, &provider).await;
            crate::coordination::tests::move_after_intent(&a);
            let result = Box::pin(crate::wk::exercise_private_vet(&a, id)).await;
            crate::coordination::tests::assert_moved_without_writes(&a);
            no_provider_cost(&a, id, &provider);
            assert!(matches!(result, Err(X::Defer(_))), "{result:?}");
        })
        .await;
}

#[tokio::test]
async fn dispatch_guard_rolls_back_cost_and_source_together_before_guard() {
    let _lock = crate::test_support::lock_provider_command_env().await;
    let (a, _approval, provider) = configured_app();
    REMOTE_IO
        .scope(RefCell::new(Fixture::new(&a)), async {
            let id = admit(&a, &provider).await;
            for fault in [
                "delete from coordination_state",
                "delete from actions_failures where job=new.job",
                "delete from repository_jobs where job=new.job",
                "insert or replace into kv(k,v) values('kill:'||new.job,'true')",
                "update jobs set d=json_set(d,'$.dispatch_changed',1) where id=new.job",
                "update jobs set t1=t1+1 where id=new.job",
                "update jobs set st='ready' where id=new.job",
                "update rp set ci='updated' where full=new.repo",
                "delete from private_installation",
            ] {
                let trigger = format!(
                    "create trigger lost_dispatch after insert on cost begin {fault}; end;"
                );
                a.db.0.lock().unwrap().execute_batch(&trigger).unwrap();
                let start = now();
                let result = Box::pin(crate::wk::exercise_private_vet(&a, id)).await;
                assert_eq!(provider.calls(), 0, "{fault} {result:?}");
                assert!(matches!(result, Err(X::Defer(_))), "{fault} {result:?}");
                no_provider_cost(&a, id, &provider);
                a.db.0
                    .lock()
                    .unwrap()
                    .execute_batch("drop trigger lost_dispatch")
                    .unwrap();
                confirm_private_pause(&a, id, start);
            }
            Box::pin(crate::wk::exercise_private_vet(&a, id))
                .await
                .unwrap();
            assert_ready(&a, id, &provider, 2);
        })
        .await;
}
