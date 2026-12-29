//! Interrupt after a real staged approval and a rolled-back confirmation.
//! The parent opens the original WAL with all remote I/O forbidden.
use super::*;
use crate::coordination::tests::{assert_offline, file_endpoint};
use std::mem::drop;
use std::process::Command;

const EXIT_AFTER_STAGE: i32 = 76;

fn verify_cost(a: &Ax, id: i64) {
    assert_eq!(
        a.db.try_n("select count(*) from cost where job=?", pa![id])
            .unwrap(),
        2
    );
    for role in ["guard", "vet"] {
        assert_eq!(
            a.db.try_n(
                "select count(*) from cost where job=? and w=? and state='settled'",
                pa![id, role.to_owned()]
            )
            .unwrap(),
            1
        );
    }
    assert_eq!(
        a.db.try_n("select count(*) from coordination_completed", pa![])
            .unwrap(),
        2
    );
}

#[tokio::test]
#[ignore = "spawned by pending_private_approval_recovers_offline_after_process_exit"]
async fn stop_after_stage() {
    let root = std::env::current_dir().unwrap();
    let nonce = std::env::var("APOLLO_VET_FIXTURE").unwrap();
    assert!(crate::coordination::identifier(&nonce, 32));
    assert_eq!(
        std::fs::read(root.join("fixture")).unwrap(),
        nonce.as_bytes()
    );
    assert_eq!(
        std::env::temp_dir().canonicalize().unwrap(),
        root.canonicalize().unwrap()
    );
    let _lock = crate::test_support::lock_provider_command_env().await;
    let (a, approval, provider) = with_provider(file_endpoint(&root.join("vet.db"), false));
    REMOTE_IO
        .scope(RefCell::new(Fixture::new(&a)), async {
            let id = admit(&a, &provider).await;
            a.db.0
                .lock()
                .unwrap()
                .execute_batch(
                    "create trigger veto before update of st on jobs
          when old.st='vet' and new.st='ready' begin select raise(ignore); end;",
                )
                .unwrap();
            let result = Box::pin(crate::wk::exercise_private_vet(&a, id)).await;
            assert!(matches!(result, Err(X::Defer(_))), "{result:?}");
            assert_eq!(provider.calls(), 2);
            assert_eq!(action_job(&a).st, "vet");
            verify_cost(&a, id);
            assert_eq!(
                a.db.try_n(
                    "select count(*) from vet_ready_intents where job=?",
                    pa![id]
                )
                .unwrap(),
                1
            );
            effects(0, 0);
        })
        .await;
    drop(provider);
    drop(approval);
    // Leave the connection open. No destructors or clean WAL checkpoint.
    std::process::exit(EXIT_AFTER_STAGE)
}

#[tokio::test]
async fn pending_private_approval_recovers_offline_after_process_exit() {
    let _lock = crate::test_support::lock_provider_command_env().await;
    let (root, cleanup) = crate::test_support::protected_directory();
    let nonce = format!("{:032x}", rand::random::<u128>());
    std::fs::write(root.join("fixture"), &nonce).unwrap();
    let (_, module) = module_path!().split_once("::").unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("{module}::stop_after_stage"),
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("APOLLO_VET_FIXTURE", &nonce)
        .env_remove("APOLLO_OFFICE_CLAUDE")
        // The abrupt exit intentionally skips the worker permit's destructor.
        // Its synthetic receipt must belong to the parent's cleanup guard.
        .env("TMPDIR", &root)
        .env("TMP", &root)
        .env("TEMP", &root)
        .current_dir(&root)
        .status()
        .unwrap();
    assert_eq!(child.code(), Some(EXIT_AFTER_STAGE));
    assert!(root.join("vet.db-wal").metadata().unwrap().len() > 32);

    let mut a = file_endpoint(&root.join("vet.db"), true);
    let approval = approvals(&mut a);
    let provider = Provider::new(&a);
    let mut io = Fixture::new(&a);
    io.offline = true;
    REMOTE_IO
        .scope(RefCell::new(io), async {
            let job = action_job(&a);
            let id = job.id;
            assert_eq!(job.st, "vet");
            verify_cost(&a, id);
            assert_eq!(
                a.db.try_n(
                    "select count(*) from vet_ready_intents where job=?",
                    pa![id]
                )
                .unwrap(),
                1
            );
            assert!(crate::wk::vet_schedulable(&a, id).unwrap());
            a.db.0
                .lock()
                .unwrap()
                .execute_batch("drop trigger veto")
                .unwrap();
            Box::pin(crate::wk::exercise_private_vet(&a, id))
                .await
                .unwrap();
            assert_ready(&a, id, &provider, 0);
            verify_cost(&a, id);
            assert_eq!(
                a.db.try_n("select count(*) from vet_ready_intents", pa![])
                    .unwrap(),
                0
            );
            assert_offline(&a);
        })
        .await;
    drop(provider);
    drop(approval);
    drop(a);
    let final_app = file_endpoint(&root.join("vet.db"), true);
    let job = action_job(&final_app);
    assert_eq!(job.st, "ready");
    assert!(!crate::wk::admit_vet(&final_app, job.id));
    verify_cost(&final_app, job.id);
    assert_offline(&final_app);
    drop(final_app);
    cleanup.cleanup().unwrap();
    assert!(!root.try_exists().unwrap());
}
