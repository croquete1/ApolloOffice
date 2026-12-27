//! Drive the Steward through the real closure and subsequent comment.
use super::super::comments::{Delivery, Outcome};
use super::*;
use crate::repository::Grant;
use crate::steward_close;

const PULL: &str = "repos/croquete1/r/pulls/17";
const COMMENTS: &str = "repos/croquete1/r/issues/17/comments?per_page=100";
const CLOSED: &str = "2026-02-01T00:02:00Z";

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
        pr["state"] = json!("closed");
        pr["updated_at"] = json!(CLOSED);
        pr.clone()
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
    let actor = pr["user"].clone();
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
    object(
        "repos/croquete1/r/issues/3",
        json!({
        "number":3,"node_id":"I_fixture","id":83,"state":"closed","user":actor,
        "repository_url":"https://api.github.com/repos/croquete1/r",
        "html_url":"https://github.com/croquete1/r/issues/3"}),
    );
    object(
        "closed-by/3",
        json!({"data":{"repository":{
        "id":"R_fixture","nameWithOwner":REPO,
        "issue":{"number":3,"id":"I_fixture","closed":true,"timelineItems":{
        "pageInfo":{"hasNextPage":false},"nodes":[{"closer":{"__typename":"PullRequest",
        "id":"PR_replacement","number":18,"merged":true,
        "repository":{"id":"R_fixture","nameWithOwner":REPO}}}]}}}}}),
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
