//! The private transport records every attempted mutation and checks
//! the committed local receipt before simulating a GitHub response.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Outcome {
    Normal,
    WrongReceipt,
    PauseAfterPost,
    OtherListing,
}

pub(super) struct Delivery {
    pub app: Ax,
    pub views: usize,
    pub posts: usize,
    pub closures: usize,
    pub outcome: Outcome,
}

impl Delivery {
    pub(super) fn new(a: &Ax) -> Self {
        Self {
            app: a.clone(),
            views: 0,
            posts: 0,
            closures: 0,
            outcome: Outcome::Normal,
        }
    }
}

pub(super) fn view(f: &mut Fixture, data: &Value) -> Value {
    let delivery = f.delivery.as_mut().expect("expected comment target");
    delivery.views += 1;
    assert_eq!(
        data["variables"],
        json!({"owner":"croquete1","name":"r","number":17})
    );
    let pull = f.get("repos/croquete1/r/pulls/17");
    let actor = f.actor();
    json!({"data":{"viewer":actor,
        "repository":{"fullDatabaseId":"42","nameWithOwner":REPO,"owner":actor,
        "pullRequest":{"number":17,"fullDatabaseId":"51","state":if pull["state"]=="open" {"OPEN"} else {"CLOSED"},
         "headRefOid":pull["head"]["sha"],"baseRefOid":pull["base"]["sha"],
         "updatedAt":pull["updated_at"],"author":actor}}}})
}

pub(super) fn row(mut user: Value, id: i64, body: &str) -> Value {
    user["type"] = json!("User");
    json!({"user":user, "id":id, "node_id":format!("IC_fixture{id}"),"author_association":"OWNER", "body":body,
        "created_at":"2026-02-01T00:02:10Z","updated_at":"2026-02-01T00:02:10Z",
        "issue_url":"https://api.github.com/repos/croquete1/r/issues/17",
        "url":format!("https://api.github.com/repos/croquete1/r/issues/comments/{id}")})
}

pub(super) fn post(f: &mut Fixture, data: &Value) -> Value {
    let delivery = f.delivery.as_mut().expect("unexpected comment");
    delivery.posts += 1;
    let a = &delivery.app;
    let outcome = delivery.outcome;
    if delivery.closures == 0 {
        let row =
            a.db.one("select * from watcher_outbox where id='reply'", pa![])
                .unwrap();
        assert_eq!(row["state"], "uncertain");
        assert_eq!(row["author"], "croquete1");
        assert_eq!(row["repo"], REPO);
        assert_eq!(row["num"], NUMBER);
        assert_eq!(data, &json!({"body":row["body"]}));
    } else {
        assert_eq!(delivery.closures, 1);
        let row =
            a.db.one(
                "select state,payload from steward_closures where repo='croquete1/r' and num=17",
                pa![],
            )
            .unwrap();
        assert_eq!(row["state"], "comment_uncertain");
        let intent: Value = serde_json::from_str(row["payload"].as_str().unwrap()).unwrap();
        assert_eq!(data, &json!({"body":intent["comment"]}));
        assert_eq!(intent["replacement"], 18);
    }
    assert!(crate::actions::quota_ready(&a.db).is_ok());
    assert_eq!(
        a.db.try_n("select count(*) from coordination_state", pa![])
            .unwrap(),
        1
    );
    if outcome == Outcome::PauseAfterPost {
        crate::actions::pause(&a.db, crate::db::now() + 60_000).unwrap();
    }
    let body = data["body"].as_str().unwrap();
    f.comments.push(body.to_owned());
    let mut row = row(f.actor(), 1, body);
    if let Some(record) = &mut f.detection {
        record.comment_published(&row);
    }
    if outcome == Outcome::WrongReceipt {
        row["id"] = json!(2);
    }
    row
}
