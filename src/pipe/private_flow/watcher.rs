use super::*;

const OWNER: &str = "croquete1";
const BODY: &str = "Fixture reply";

fn pending(a: &Ax) -> Fixture {
    let mut f = Fixture::new(a);
    f.branch = "reply-fixture".into();
    git(&f.repo, &["checkout", "-qb", &f.branch]);
    git(
        &f.repo,
        &["commit", "-qm", "fixture change", "--allow-empty"],
    );
    let head = git(&f.repo, &["rev-parse", "HEAD"]);
    f.creates = 1;
    let c = a.db.0.lock().unwrap();
    c.execute(
        "insert into prs(repo,num,st,upd,d) values(?,?,'open','fixture',?)",
        rusqlite::params![REPO, NUMBER, json!({"watcher_head":head}).to_string()],
    )
    .unwrap();
    c.execute(
        "insert into watcher_outbox(id,repo,num,author,body,state,created,updated,source_head)
         values('reply',?,?,?,?,'pending',?,1,?)",
        rusqlite::params![REPO, NUMBER, OWNER, BODY, now(), head],
    )
    .unwrap();
    f
}

async fn deliver(a: &Ax, sent: bool) {
    let result = Box::pin(crate::wk::exercise_watcher_delivery(a, OWNER)).await;
    REMOTE_IO.with(|io| {
        let f = io.borrow();
        assert_eq!(f.comments.len(), usize::from(sent), "{result:?}");
        if sent {
            assert_eq!(f.comments[0], BODY);
        }
    });
    let row =
        a.db.one("select * from watcher_outbox where id='reply'", pa![])
            .unwrap();
    assert_eq!(
        row["state"],
        if sent { "sent" } else { "pending" },
        "{result:?}"
    );
    assert_eq!(row["body"], BODY);
    if sent {
        result.unwrap();
    }
}

#[tokio::test]
async fn dispatch_guard_rechecks_before_comment_and_does_not_resend() {
    let _lock = crate::test_support::lock_provider_command_env().await;
    for moved in [true, false] {
        let (a, _approval, _provider) = configured_app();
        REMOTE_IO
            .scope(RefCell::new(pending(&a)), async {
                if moved {
                    crate::coordination::tests::move_after_intent(&a);
                    deliver(&a, false).await;
                    crate::coordination::tests::assert_moved_without_writes(&a);
                    deliver(&a, false).await;
                    crate::coordination::tests::assert_moved_without_writes(&a);
                    return;
                }
                let grant = crate::repository::Grant::read(&a.db, REPO, None).unwrap();
                let row =
                    a.db.one("select * from watcher_outbox where id='reply'", pa![])
                        .unwrap();
                let mut different = row.clone();
                different["body"] = json!("another reply");
                let other = crate::coordination::Operation::reply(&grant, &different).unwrap();
                let effect = other.begin(&a).await.unwrap();
                assert!(effect.is_some());
                assert!(!a
                    .db
                    .claim_watcher_reply_for_snapshot(&row, OWNER, &grant, effect.as_ref())
                    .unwrap());
                crate::coordination::finish(&a, effect, false)
                    .await
                    .unwrap();
                a.db.0
                    .lock()
                    .unwrap()
                    .execute_batch(
                        "create trigger lose_claim after update of state on watcher_outbox
                 when new.state='uncertain' begin delete from coordination_state; end;",
                    )
                    .unwrap();
                deliver(&a, false).await;
                assert_eq!(
                    a.db.try_n("select count(*) from coordination_state", pa![])
                        .unwrap(),
                    1
                );
                a.db.0
                    .lock()
                    .unwrap()
                    .execute_batch("drop trigger lose_claim")
                    .unwrap();
                deliver(&a, true).await;
                deliver(&a, true).await;
            })
            .await;
    }
}
