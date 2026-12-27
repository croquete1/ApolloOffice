use super::*;
use crate::coordination::{tests::requests, Operation};
use crate::repository::{Grant, ReplyOrigin};
use crate::wk::confirm_watcher_delivery as confirm;

const FULL: &str = "repos/croquete1/r";
const PULL: &str = "repos/croquete1/r/pulls/17";
const COMMENTS: &str = "repos/croquete1/r/issues/17/comments?per_page=100";
const ISSUE: &str = "https://api.github.com/repos/croquete1/r/issues/17";
const REPLY: &str = "Reviewed.\n\n<!-- apollo-office-reply:aa -->";
const CLOSED: &str = "2026-02-01T00:01:00Z";
const INITIAL: &str = "2026-02-01T00:00:00Z";

fn target(body: &str) -> (Value, Value) {
    let repo = REMOTE_IO.with(|remote| remote.borrow().repository());
    let pull = json!({"id":51,"number":17,"url":format!("https://api.github.com/{PULL}"),
        "issue_url":ISSUE,"user":repo["owner"],"state":"closed","title":"Closed pull",
        "updated_at":CLOSED,"body":null,"merged":false,"merged_at":null,"comments":1,
        "head":{"repo":repo,"ref":"review","sha":"a".repeat(40)},
        "base":{"repo":repo,"ref":"main","sha":"b".repeat(40)}});
    let comment = comments::row(repo["owner"].clone(), 124, body);
    object(PULL, pull.clone());
    object(COMMENTS, json!([comment]));
    (pull, comment)
}

fn no_delivery() {
    REMOTE_IO.with(|remote| {
        let f = remote.borrow();
        assert_eq!((f.creates, f.pushes, f.comments.len()), (0, 0, 0));
    });
}

async fn reply(a: &Ax) -> (ReplyOrigin, Value) {
    let grant = Grant::read(&a.db, REPO, None).unwrap();
    let head = "c".repeat(40);
    a.db.0
        .lock()
        .unwrap()
        .execute(
            "insert into watcher_outbox(id,repo,num,author,body,state,created,updated,source_head)
         values('aa',?,17,'croquete1',?,'uncertain',1,1,?)",
            rusqlite::params![REPO, REPLY, head],
        )
        .unwrap();
    let row = outbox(a);
    Operation::reply(&grant, &row)
        .unwrap()
        .begin(a)
        .await
        .unwrap()
        .unwrap();
    target(REPLY);
    (ReplyOrigin::from(&grant), row)
}

fn outbox(a: &Ax) -> Value {
    a.db.try_all("select * from watcher_outbox where id='aa'", vec![])
        .unwrap()
        .remove(0)
}

#[tokio::test]
async fn retired_reply_requires_one_exact_owner_receipt_and_never_resends() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let (origin, row) = reply(&a).await;
            a.db.0
                .lock()
                .unwrap()
                .execute("delete from rp", [])
                .unwrap();
            assert!(Grant::read(&a.db, REPO, None).is_err());
            let before = requests(&a);
            let (pull, comment) = target(REPLY);
            object(COMMENTS, json!([]));
            assert!(confirm(&a, &row).await.is_err());
            assert_eq!(history(), ["user", FULL, PULL, COMMENTS]);
            object(
                COMMENTS,
                json!([comment, comments::row(comment["user"].clone(), 125, REPLY)]),
            );
            let mut duplicate = pull.clone();
            duplicate["comments"] = json!(2);
            object(PULL, duplicate);
            assert_eq!(confirm(&a, &row).await.unwrap(), None);
            assert_eq!(history(), ["user", FULL, PULL, COMMENTS, PULL]);
            object(
                COMMENTS,
                json!([comments::row(comment["user"].clone(), 124, "other")]),
            );
            object(PULL, pull);
            assert_eq!(confirm(&a, &row).await.unwrap(), None);
            assert_eq!(history(), ["user", FULL, PULL, COMMENTS, PULL]);
            assert_eq!(requests(&a), before);
            assert_eq!(outbox(&a), row);
            object(COMMENTS, json!([comment]));
            assert_eq!(confirm(&a, &row).await.unwrap(), Some(origin.clone()));
            assert_eq!(history(), ["user", FULL, PULL, COMMENTS, PULL]);
            assert!(requests(&a) > before);
            assert_eq!(record(|r| r.auth_requests), 4);
            assert!(a
                .db
                .finish_watcher_reply_for_snapshot(&row, "sent", Some(&origin))
                .unwrap());
            assert_eq!(outbox(&a)["state"], "sent");
            let done = requests(&a);
            assert!(confirm(&a, &row).await.is_err());
            assert_eq!(requests(&a), done);
            assert!(history().is_empty());
            assert_eq!(record(|r| r.auth_requests), 4);
            no_delivery();
        })
        .await;
}

#[tokio::test]
async fn private_receipt_requires_the_original_payload_instance_and_intent_for_every_read() {
    for (after, sql, count) in [
        ("user", "update watcher_outbox set body='concurrent'", 1),
        (FULL, "update watcher_outbox set source_head='changed'", 2),
        (
            FULL,
            "update private_installation set instance='eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee'",
            2,
        ),
        (PULL, "delete from repository_replies", 3),
        (PULL, "delete from coordination_state", 3),
        (COMMENTS, "update watcher_outbox set state='sent'", 4),
    ] {
        let (a, _guard, remote) = app();
        REMOTE_IO
            .scope(remote, async {
                let (_, row) = reply(&a).await;
                change(&a, after, sql);
                let before = requests(&a);
                assert!(confirm(&a, &row).await.is_err(), "{sql}");
                assert_eq!(history(), ["user", FULL, PULL, COMMENTS][..count], "{sql}");
                assert_eq!(requests(&a), before);
                assert_eq!(record(|r| r.auth_requests), 1);
                no_delivery();
            })
            .await;
    }
}

#[tokio::test]
async fn private_reply_quota_and_stale_receipts_stop_before_credentials() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let (_, row) = reply(&a).await;
            let before = requests(&a);
            crate::actions::pause(&a.db, crate::db::now() + 60_000).unwrap();
            assert!(confirm(&a, &row).await.is_err());
            a.db.0
                .lock()
                .unwrap()
                .execute("delete from actions_quota", [])
                .unwrap();
            let mut stale = row.clone();
            stale["body"] = json!("changed");
            assert!(confirm(&a, &stale).await.is_err());
            a.db.0
                .lock()
                .unwrap()
                .execute("delete from coordination_state", [])
                .unwrap();
            assert!(confirm(&a, &row).await.is_err());
            assert!(history().is_empty());
            assert_eq!(requests(&a), before);
            assert_eq!(record(|r| r.auth_requests), 0);
            no_delivery();
        })
        .await;
}

fn closed_state(a: &Ax) -> String {
    a.db.0
        .lock()
        .unwrap()
        .query_row(
            "select state from steward_closures where num=17",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

async fn closure(a: &Ax, comment: bool) -> Grant {
    let grant = Grant::read(&a.db, REPO, None).unwrap();
    let head = "a".repeat(40);
    let epoch = "f".repeat(32);
    let owner = grant.owner_id;
    let payload = format!(
        r#"{{"repo":"{REPO}","number":17,"owner_id":{owner},"repository_id":42,"epoch":"{epoch}","head":"{head}","base":"main","issue":1,"replacement":18,"updated":"{INITIAL}","comment":"Closed by replacement"}}"#
    );
    let (state, at, stage) = if comment {
        ("comment_uncertain", CLOSED, "closure-comment")
    } else {
        ("uncertain", "", "close")
    };
    {
        let c = a.db.0.lock().unwrap();
        c.execute(
            "insert into steward_closures(repo,num,payload,state,remote_at) values(?,17,?,?,?)",
            rusqlite::params![REPO, payload, state, at],
        )
        .unwrap();
        c.execute(
            "insert into prs(repo,num,st,upd,d) values(?,17,'open',?,?)",
            rusqlite::params![REPO, INITIAL, json!({"watcher_head":head}).to_string()],
        )
        .unwrap();
    }
    Operation::pull(&grant, 17, &[stage, &payload])
        .unwrap()
        .begin(a)
        .await
        .unwrap()
        .unwrap();
    target("Closed by replacement");
    grant
}

#[tokio::test]
async fn closure_and_comment_receipts_stop_when_local_binding_changes_and_recover_exactly_once() {
    for comment in [false, true] {
        let (a, _guard, remote) = app();
        REMOTE_IO
            .scope(remote, async {
                let grant = closure(&a, comment).await;
                change(&a, PULL, "update repository_bindings set repository_id=99");
                let before = requests(&a);
                assert!(crate::steward_close::reconcile(&a, &grant).await.is_err());
                assert_eq!(history(), ["user", FULL, PULL]);
                assert_eq!(requests(&a), before);
                assert_eq!(
                    closed_state(&a),
                    if comment {
                        "comment_uncertain"
                    } else {
                        "uncertain"
                    }
                );
                a.db.0
                    .lock()
                    .unwrap()
                    .execute("update repository_bindings set repository_id=42", [])
                    .unwrap();
                record(|r| r.change = None);
                crate::steward_close::reconcile(&a, &grant).await.unwrap();
                if comment {
                    assert_eq!(history(), ["user", FULL, PULL, COMMENTS, PULL]);
                } else {
                    assert_eq!(history(), ["user", FULL, PULL]);
                }
                assert!(requests(&a) > before);
                assert_eq!(
                    closed_state(&a),
                    if comment { "complete" } else { "observed" }
                );
                let done = requests(&a);
                crate::steward_close::reconcile(&a, &grant).await.unwrap();
                assert!(history().is_empty());
                assert_eq!(requests(&a), done);
                assert_eq!(record(|r| r.auth_requests), 2);
                no_delivery();
            })
            .await;
    }
}

#[tokio::test]
async fn shared_confirmation_stops_before_another_call_if_the_receipt_changes() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let (_, row) = reply(&a).await;
            let before = requests(&a);
            crate::coordination::tests::change_during_next_read(
                &a,
                "update watcher_outbox set body='concurrent'",
            );
            assert!(confirm(&a, &row).await.is_err());
            assert_eq!(history(), ["user", FULL, PULL, COMMENTS, PULL]);
            assert_eq!(requests(&a), before + 1);
            assert_eq!(outbox(&a)["body"], "concurrent");
            assert_eq!(outbox(&a)["state"], "uncertain");
            no_delivery();
        })
        .await;
}

#[tokio::test]
async fn scheduler_recovers_a_retired_reply_after_a_lost_local_write_without_resending() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            reply(&a).await;
            a.db.0
                .lock()
                .unwrap()
                .execute_batch(
                    "delete from rp;
         create trigger lose_sent before update on watcher_outbox
           when new.state='sent' begin select raise(ignore); end;",
                )
                .unwrap();
            let before = requests(&a);
            assert!(crate::wk::exercise_watcher_delivery(&a, "croquete1")
                .await
                .is_ok());
            assert_eq!(history(), ["user", FULL, PULL, COMMENTS, PULL]);
            assert!(requests(&a) > before);
            assert_eq!(outbox(&a)["state"], "uncertain");
            assert_eq!(outbox(&a)["body"], REPLY);
            assert!(outbox(&a)["updated"].as_i64().unwrap() > 1);
            a.db.0
                .lock()
                .unwrap()
                .execute_batch(
                    "drop trigger lose_sent;
            update watcher_outbox set updated=1;",
                )
                .unwrap();
            assert!(crate::wk::exercise_watcher_delivery(&a, "croquete1")
                .await
                .is_ok());
            assert_eq!(history(), ["user", FULL, PULL, COMMENTS, PULL]);
            assert_eq!(outbox(&a)["state"], "sent");
            let done = requests(&a);
            assert!(crate::wk::exercise_watcher_delivery(&a, "croquete1")
                .await
                .is_ok());
            assert!(history().is_empty());
            assert_eq!(requests(&a), done);
            assert_eq!(record(|r| r.auth_requests), 2);
            no_delivery();
        })
        .await;
}

#[tokio::test]
async fn private_receipt_cannot_read_another_pull_or_a_changed_closure() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let grant = closure(&a, true).await;
            let payload: String =
                a.db.0
                    .lock()
                    .unwrap()
                    .query_row(
                        "select payload from steward_closures where num=17",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
            let operation = Operation::pull(&grant, 17, &["closure-comment", &payload]).unwrap();
            let receipt = operation.receipt(&a, &|_| Ok(true)).unwrap();
            let before = requests(&a);
            assert!(
                crate::origin::observe(&receipt, 18, crate::origin::Target::Comments)
                    .await
                    .is_err()
            );
            assert_eq!(record(|r| r.auth_requests), 0);
            assert!(history().is_empty());
            let (mut pull, _) = target("Closed by replacement");
            pull["head"]["sha"] = json!("d".repeat(40));
            object(PULL, pull);
            assert!(crate::steward_close::reconcile(&a, &grant).await.is_err());
            assert_eq!(history(), ["user", FULL, PULL]);
            target("Closed by replacement");
            change(
                &a,
                PULL,
                "update steward_closures set remote_at='2026-02-01T00:02:00Z'",
            );
            assert!(crate::steward_close::reconcile(&a, &grant).await.is_err());
            assert_eq!(history(), ["user", FULL, PULL]);
            assert_eq!(requests(&a), before);
            assert_eq!(closed_state(&a), "comment_uncertain");
            assert_eq!(record(|r| r.auth_requests), 2);
            no_delivery();
        })
        .await;
}

#[tokio::test]
async fn steward_scheduler_observes_retired_closures_without_new_comments() {
    for comment in [false, true] {
        let (a, _guard, remote) = app();
        REMOTE_IO
            .scope(remote, async {
                closure(&a, comment).await;
                a.db.0
                    .lock()
                    .unwrap()
                    .execute("delete from rp", [])
                    .unwrap();
                let before = requests(&a);
                Box::pin(crate::steward::recover_retired(&a)).await.unwrap();
                assert_eq!(
                    closed_state(&a),
                    if comment { "complete" } else { "observed" }
                );
                let done = requests(&a);
                assert!(done > before);
                assert_eq!(record(|r| r.auth_requests), 1);
                assert!(!history().is_empty());
                Box::pin(crate::steward::recover_retired(&a)).await.unwrap();
                assert!(history().is_empty());
                assert_eq!(requests(&a), done);
                no_delivery();
            })
            .await;
    }
}
