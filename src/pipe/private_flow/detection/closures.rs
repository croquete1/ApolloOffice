//! Drive the Steward through the real closure and subsequent comment.
use super::super::comments::{Delivery, Outcome};
use super::*;
use crate::repository::Grant;
use crate::steward_close;

const PULL: &str = "repos/croquete1/r/pulls/17";
const COMMENTS: &str = "repos/croquete1/r/issues/17/comments?per_page=100";
const CLOSED: &str = "2026-02-01T00:02:00Z";
const SEARCH:&str="search/issues?q=repo%3Acroquete1%2Fr+is%3Apr+is%3Amerged+author%3Acroquete1+base%3Amain+3+in%3Atitle%2Cbody&per_page=100";

impl Record {
    pub(in crate::pipe::private_flow) fn close(&mut self, a: &Ax) -> Value {
        let row =
            a.db.one(
                "select state, payload from steward_closures where repo='croquete1/r' and num=17",
                pa![],
            )
            .unwrap();
        assert_eq!(row["state"], "uncertain");
        let intent: Value = serde_json::from_str(row["payload"].as_str().unwrap()).unwrap();
        let pr = self.objects.get_mut(PULL).unwrap();
        assert_eq!(pr["state"], "open");
        assert_eq!(pr["head"]["sha"], intent["head"]);
        assert_eq!(pr["updated_at"], intent["updated"]);
        assert_eq!(pr["id"], intent["target"]["id"]);
        assert_eq!(pr["node_id"], intent["target"]["node"]);
        assert_eq!(pr["base"]["sha"], intent["target"]["base_sha"]);
        pr["closed_at"] = json!(CLOSED);
        pr["state"] = json!("closed");
        pr["updated_at"] = json!(CLOSED);
        if self.lose_closure_response {
            Value::Null
        } else {
            pr.clone()
        }
    }

    pub(in crate::pipe::private_flow) fn comment_published(&mut self, row: &Value) {
        let pr = self.objects.get_mut(PULL).unwrap();
        assert_eq!(pr["state"], "closed");
        pr["comments"] = json!(1);
        self.objects.insert(COMMENTS.to_owned(), json!([row]));
    }
}

fn plan(a: &Ax, outcome: Outcome) -> Value {
    let [mut pr, ..] = reviews::sample();
    let mut candidate = reviews::view();
    pr["user"]["type"] = json!("User");
    let actor = pr["user"].clone();
    pr["author_association"] = json!("OWNER");
    pr["node_id"] = json!("PR_original");
    pr["head"]["repo"]["node_id"] = json!("R_fixture");
    pr["created_at"] = json!("2026-02-01T00:00:00Z");
    pr["closed_at"] = Value::Null;
    pr["body"] = json!("Fixes #3");
    pr["comments"] = json!(0);
    pr["review_comments"] = json!(0);
    pr["merged_at"] = Value::Null;
    pr["base"]["repo"]["node_id"] = json!("R_fixture");
    candidate["body"] = pr["body"].clone();
    candidate["author"] = actor.clone();
    object(PULL, pr.clone());
    object(COMMENTS, json!([]));
    let mut replacement = pr.clone();
    replacement["number"] = json!(18);
    replacement["id"] = json!(52);
    replacement["node_id"] = json!("PR_replacement");
    replacement["url"] = json!("https://api.github.com/repos/croquete1/r/pulls/18");
    replacement["issue_url"] = json!("https://api.github.com/repos/croquete1/r/issues/18");
    replacement["html_url"] = json!("https://github.com/croquete1/r/pull/18");
    replacement["merged"] = json!(true);
    replacement["merged_by"] = actor.clone();
    replacement["merged_at"] = pr["updated_at"].clone();
    replacement["closed_at"] = pr["updated_at"].clone();
    replacement["state"] = json!("closed");
    let head = "d".repeat(40);
    replacement["head"]["ref"] = json!("replacement");
    replacement["head"]["sha"] = json!(head);
    object("repos/croquete1/r/pulls/18", replacement);
    object(
        "repos/croquete1/r/pulls/18/commits?per_page=100",
        json!([{
        "sha":head,"author":actor,"committer":actor,"commit":{"message":"Replacement"},
        "url":format!("https://api.github.com/repos/{REPO}/commits/{head}")}]),
    );
    object(
        "repos/croquete1/r/activity?ref=refs%2Fheads%2Freplacement&direction=desc&per_page=100",
        json!([{
        "id":96,"actor":actor,"ref":"refs/heads/replacement","before":"0".repeat(40),"after":head,"activity_type":"branch_creation"}]),
    );
    let at = &pr["updated_at"];
    let created = "2026-02-01T00:00:00Z";
    let repository = json!({"nameWithOwner":REPO,"id":"R_fixture","fullDatabaseId":"42"});
    object(
        "repos/croquete1/r/issues/3",
        json!({
        "number":3,"node_id":"I_fixture","id":83,"state":"closed","user":actor,
        "url":"https://api.github.com/repos/croquete1/r/issues/3",
        "author_association":"OWNER","title":"Issue","body":null,"labels":[],"assignees":[],"comments":0,
        "created_at":created,"closed_at":at,"updated_at":at,
        "repository_url":"https://api.github.com/repos/croquete1/r",
        "html_url":"https://github.com/croquete1/r/issues/3"}),
    );
    object(
        SEARCH,
        json!({"total_count":1,"incomplete_results":false,"search_type":"lexical",
        "items":[{"number":18,"id":84,"node_id":"PR_replacement","state":"closed","user":actor,
        "author_association":"OWNER","created_at":created,"closed_at":at,"updated_at":at,
        "repository_url":"https://api.github.com/repos/croquete1/r",
        "html_url":"https://github.com/croquete1/r/pull/18",
        "url":"https://api.github.com/repos/croquete1/r/issues/18",
        "pull_request":{"url":"https://api.github.com/repos/croquete1/r/pulls/18","merged_at":at}}]}),
    );
    object(
        "closed-by/3",
        json!({"data":{"viewer":actor,"repository":{
        "id":"R_fixture","nameWithOwner":REPO,"fullDatabaseId":"42","owner":actor,
        "issue":{"number":3,"id":"I_fixture","fullDatabaseId":"83","author":actor,"closed":true,"closedAt":at,"updatedAt":at,"timelineItems":{
        "pageInfo":{"hasNextPage":false},"nodes":[{"actor":actor,"createdAt":at,"id":"CE_1","closer":{"__typename":"PullRequest",
        "id":"PR_replacement","number":18,"merged":true,"fullDatabaseId":"52","mergedAt":at,
        "headRefOid":head,"baseRefOid":pr["base"]["sha"],"repository":repository}}]}}}}}),
    );
    object(
        "repos/croquete1/r/issues/18",
        record(|r| r.objects[SEARCH]["items"][0].clone()),
    );
    let mut delivery = Delivery::new(a);
    delivery.outcome = outcome;
    REMOTE_IO.with(|remote| remote.borrow_mut().delivery = Some(delivery));
    let c = a.db.0.lock().unwrap();
    c.execute("update rp set steward_close=1 where full=?", [REPO])
        .unwrap();
    c.execute(
        "insert into prs(repo,num,st,upd,d) values(?,17,'open',?,?)",
        rusqlite::params![
            REPO,
            pr["updated_at"].as_str().unwrap(),
            json!({"watcher_head":pr["head"]["sha"]}).to_string()
        ],
    )
    .unwrap();
    candidate
}

fn state(a: &Ax) -> String {
    a.db.one(
        "select state from steward_closures where repo='croquete1/r' and num=17",
        pa![],
    )
    .unwrap()["state"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn attempts() -> (usize, usize) {
    REMOTE_IO.with(|remote| {
        let f = remote.borrow();
        let delivery = f.delivery.as_ref().unwrap();
        assert_eq!(delivery.posts, f.comments.len());
        (delivery.closures, delivery.posts)
    })
}

#[tokio::test]
async fn superseded_private_pr_closes_once_and_uses_its_committed_comment() {
    for outcome in [
        Outcome::Normal,
        Outcome::WrongReceipt,
        Outcome::PauseAfterPost,
    ] {
        let (a, _guard, remote) = app();
        REMOTE_IO
            .scope(remote, async {
                let candidate = plan(&a, outcome);
                let grant = Grant::read(&a.db, REPO, None).unwrap();
                Box::pin(steward_close::run(&a, REPO, &[candidate]))
                    .await
                    .unwrap();
                assert_eq!(attempts(), (1, 1));
                assert_eq!(
                    state(&a),
                    if outcome == Outcome::Normal {
                        "complete"
                    } else {
                        "comment_uncertain"
                    }
                );
                if outcome == Outcome::PauseAfterPost {
                    assert!(crate::actions::quota_ready(&a.db).is_err());
                    a.db.0
                        .lock()
                        .unwrap()
                        .execute("delete from actions_quota", [])
                        .unwrap();
                }
                steward_close::reconcile(&a, &grant).await.unwrap();
                assert_eq!(state(&a), "complete");
                let calls = crate::coordination::tests::requests(&a);
                steward_close::reconcile(&a, &grant).await.unwrap();
                assert_eq!(crate::coordination::tests::requests(&a), calls);
                assert_eq!(attempts(), (1, 1));
            })
            .await;
    }
}

#[tokio::test]
async fn closure_rechecks_quota_after_the_durable_reservation() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let candidate = plan(&a, Outcome::Normal);
            let grant = Grant::read(&a.db, REPO, None).unwrap();
            a.db.0
                .lock()
                .unwrap()
                .execute_batch(
                    "create trigger suspend_close after insert on steward_closures
             when new.state='uncertain' begin
             insert into actions_quota(slot,resume) values(1,9223372036854775807); end;",
                )
                .unwrap();
            let candidates = [candidate];
            let result = Box::pin(steward_close::run(&a, REPO, &candidates)).await;
            assert!(crate::actions::quota_ready(&a.db).is_err());
            assert_eq!(state(&a), "uncertain");
            assert_eq!(
                attempts(),
                (0, 0),
                "closure sent during a durable quota pause"
            );
            assert!(result.is_err());
            a.db.0
                .lock()
                .unwrap()
                .execute_batch("drop trigger suspend_close; delete from actions_quota;")
                .unwrap();
            assert!(steward_close::reconcile(&a, &grant).await.is_err());
            let _ = Box::pin(steward_close::run(&a, REPO, &candidates)).await;
            assert_eq!(state(&a), "uncertain");
            assert_eq!(attempts(), (0, 0));
        })
        .await;
}

fn replace(path: &'static str, after: usize, edit: impl FnOnce(&mut Value)) {
    record(|record| {
        let mut value = record.objects[path].clone();
        edit(&mut value);
        record.substitute = Some((path, after, value));
    });
}

fn reads(path: &str) -> usize {
    record(|r| {
        r.reads
            .borrow()
            .iter()
            .filter(|p| p.as_str() == path)
            .count()
    })
}

#[tokio::test]
async fn lost_closure_needs_the_reserved_pull_for_recovery_and_never_comments() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let candidate = plan(&a, Outcome::Normal);
            let grant = Grant::read(&a.db, REPO, None).unwrap();
            record(|r| r.lose_closure_response = true);
            let result = Box::pin(steward_close::run(&a, REPO, &[candidate])).await;
            assert_eq!(result.unwrap_err(), "Invalid private closure response");
            assert_eq!(attempts(), (1, 0));
            assert_eq!(reads(SEARCH), 2);
            assert_eq!(reads("closed-by/3"), 2);
            let original =
                a.db.one("select * from steward_closures where num=17", pa![])
                    .unwrap();
            assert_eq!(original["state"], "uncertain");
            for (pointer, value) in [
                ("/node_id", json!("PR_other")),
                ("/id", json!(93)),
                ("/head/ref", json!("another")),
                ("/base/sha", json!("e".repeat(40))),
                ("/base/repo/node_id", json!("R_other")),
                ("/closed_at", json!("2026-02-01T00:00:59Z")),
                ("/author_association", json!("NONE")),
            ] {
                replace(PULL, 1, |pr| *pr.pointer_mut(pointer).unwrap() = value);
                let before = reads(PULL);
                assert!(
                    steward_close::reconcile(&a, &grant).await.is_err(),
                    "{pointer}"
                );
                assert!(reads(PULL) > before);
                assert_eq!(
                    a.db.one("select * from steward_closures where num=17", pa![])
                        .unwrap(),
                    original
                );
                assert_eq!(attempts(), (1, 0));
            }
            record(|r| r.substitute = None);
            steward_close::reconcile(&a, &grant).await.unwrap();
            assert_eq!(state(&a), "observed");
            let before = reads(PULL);
            steward_close::reconcile(&a, &grant).await.unwrap();
            assert_eq!(reads(PULL), before);
            assert_eq!(attempts(), (1, 0));
        })
        .await;
}

#[tokio::test]
async fn a_different_closer_or_search_after_coordination_invalidates_the_decision() {
    for (path, pointer, value) in [
        (
            "closed-by/3",
            "/data/repository/issue/timelineItems/nodes/0/id",
            json!("CE_other"),
        ),
        (
            "closed-by/3",
            "/data/repository/issue/fullDatabaseId",
            json!("86"),
        ),
        (
            "closed-by/3",
            "/data/repository/issue/timelineItems/nodes/0/actor/id",
            json!(97),
        ),
        (
            "closed-by/3",
            "/data/repository/issue/timelineItems/nodes/0/closer/fullDatabaseId",
            json!("84"),
        ),
        (SEARCH, "/incomplete_results", json!(true)),
        (SEARCH, "/total_count", json!(2)),
        (SEARCH, "/items/0/node_id", json!("PR_other")),
        (SEARCH, "/items/0/id", json!(85)),
        (SEARCH, "/items/0/user/id", json!(42)),
    ] {
        let (a, _guard, remote) = app();
        REMOTE_IO
            .scope(remote, async {
                let candidates = [plan(&a, Outcome::Normal)];
                replace(path, 2, |response| {
                    *response.pointer_mut(pointer).unwrap() = value
                });
                let _ = Box::pin(steward_close::run(&a, REPO, &candidates)).await;
                assert_eq!(reads(path), 2, "{pointer}");
                assert_eq!(attempts(), (0, 0), "{pointer}");
                assert_eq!(a.db.n("select count(*) from steward_closures", pa![]), 0);
                record(|r| r.substitute = None);
                Box::pin(steward_close::run(&a, REPO, &candidates))
                    .await
                    .unwrap();
                assert_eq!(attempts(), (1, 1));
                assert_eq!(state(&a), "complete");
            })
            .await;
    }
}
