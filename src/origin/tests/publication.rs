//! Exercise the real HTTP client, including status and quota handling.
use super::*;
use crate::app::Ax;
use crate::coordination::Operation;
use crate::origin::publication::Target as CommentTarget;
use std::sync::{Arc, Mutex};

const OWNER: &str = "croquete1";
const BODY: &str = "Ready.\n\n<!-- apollo-office-reply:aa -->";
const COMMENT: &str = "repos/croquete1/r/issues/7/comments";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Case {
    Ready,
    WrongGraphPull,
    GraphError,
    DifferentUser,
    ReplacedDetail,
    StalePayload,
    LostIntent,
    OtherTask,
    Hold,
    BadUrl,
    OtherIssue,
    OtherActor,
    ChangedBody,
    ViaApp,
    WrongStatus,
    Redirect,
    Quota,
    Unavailable,
    RevokedAfterPost,
    OtherReadback,
    MissingNode,
    ChangedAt,
    ReadbackQuota,
}

fn pending(a: &Ax) -> Value {
    let c = a.db.0.lock().unwrap();
    c.execute(
        "insert into prs(repo,num,st,upd,d) values(?,7,'open','fixture',?)",
        rusqlite::params![REPO, json!({"watcher_head":TOPIC}).to_string()],
    )
    .unwrap();
    c.execute(
        "insert into watcher_outbox(id,repo,num,author,body,state,created,updated,source_head)
         values('aa',?,7,?,?,'pending',1,1,?)",
        rusqlite::params![REPO, OWNER, BODY, TOPIC],
    )
    .unwrap();
    drop(c);
    a.db.one("select * from watcher_outbox where id='aa'", crate::pa![])
        .unwrap()
}

fn graph(case: Case, pr: &Value) -> Value {
    let mut data = json!({"data":{"viewer":actor(),"repository":{
        "nameWithOwner":REPO,"fullDatabaseId":"42","owner":actor(),
        "pullRequest":{"number":7,"fullDatabaseId":"74","author":actor(),"state":"OPEN",
        "headRefOid":TOPIC,"baseRefOid":BASE,"updatedAt":pr["updated_at"]}}}});
    match case {
        Case::WrongGraphPull => {
            data["data"]["repository"]["pullRequest"]["fullDatabaseId"] = json!("73")
        }
        Case::GraphError => data["errors"] = json!([{"message":"partial"}]),
        Case::DifferentUser => data["data"]["viewer"]["id"] = json!(7),
        _ => {}
    }
    data
}

fn receipt(case: Case) -> Value {
    let mut user = actor();
    user["type"] = json!("User");
    let mut response = json!({"id":131,"user":user,"body":BODY,"author_association":"OWNER",
       "node_id":"IC_131","created_at":"2026-03-02T08:30:00Z","updated_at":"2026-03-02T08:30:00Z",
      "url":"https://api.github.com/repos/croquete1/r/issues/comments/131",
      "issue_url":"https://api.github.com/repos/croquete1/r/issues/7"});
    match case {
        Case::BadUrl => {
            response["url"] = json!("https://api.github.com/repos/croquete1/r/issues/comments/132")
        }
        Case::OtherIssue => {
            response["issue_url"] = json!("https://api.github.com/repos/croquete1/r/issues/8")
        }
        Case::OtherActor => response["user"]["id"] = json!(17),
        Case::ChangedBody => response["body"] = json!("other"),
        Case::ViaApp => response["performed_via_github_app"] = json!({"id":7}),
        _ => {}
    }
    response
}

#[derive(Default)]
struct Calls {
    requests: Vec<(Method, String, Option<Value>)>,
    durable: bool,
}

struct Scenario {
    expected: Vec<String>,
    log: Arc<Mutex<Calls>>,
    api: GitHub,
    pull: Value,
}

impl Scenario {
    async fn start(a: &Ax, case: Case) -> Self {
        let (f, pull) = reviews::discussion();
        let mut steps = vec![
            ("user".to_owned(), actor()),
            ("graphql".to_owned(), graph(case, &pull)),
        ];
        steps.extend(f.steps);
        if case == Case::ReplacedDetail {
            for (_, detail) in steps
                .iter_mut()
                .filter(|(p, _)| p == "repos/croquete1/r/pulls/7")
            {
                detail["id"] = json!(75);
            }
        }
        steps.push((COMMENT.to_owned(), receipt(case)));
        let mut readback = receipt(Case::Ready);
        match case {
            Case::OtherReadback => {
                readback["id"] = json!(132);
                readback["url"] =
                    json!("https://api.github.com/repos/croquete1/r/issues/comments/132");
                readback["node_id"] = json!("IC_132");
            }
            Case::MissingNode => readback["node_id"] = Value::Null,
            Case::ChangedAt => readback["updated_at"] = json!("2026-03-02T08:30:01Z"),
            _ => {}
        }
        steps.push(("repos/croquete1/r/issues/comments/131".to_owned(), readback));
        let expected = steps.iter().map(|(p, _)| p.clone()).collect();
        let log = Arc::new(Mutex::new(Calls::default()));
        let requests = log.clone();
        let app = a.clone();
        let (dir, _guard) = crate::test_support::protected_directory();
        let api = crate::github_http::fixture::serve(
            &dir,
            "comment",
            SOURCE_REQUESTS + 4,
            move |method, path, data| {
                let mut observed = requests.lock().unwrap();
                let index = observed.requests.len();
                observed.requests.push((method, path.clone(), data));
                let mut reply = hyper::Response::builder().status(200);
                if path == "repos/croquete1/r/issues/comments/131" && case == Case::ReadbackQuota {
                    reply = reply.status(429).header("retry-after", "120");
                }
                if path == COMMENT {
                    let row = app
                        .db
                        .one("select * from watcher_outbox where id='aa'", crate::pa![])
                        .unwrap();
                    observed.durable = row["state"] == "uncertain"
                        && row["body"] == BODY
                        && row["source_head"] == TOPIC;
                    reply = match case {
                        Case::WrongStatus => reply,
                        Case::Redirect => reply.status(307).header("location", "/unapproved"),
                        Case::Unavailable => reply.status(503),
                        Case::Quota => reply.status(429).header("retry-after", "120"),
                        Case::RevokedAfterPost => {
                            app.db
                                .0
                                .lock()
                                .unwrap()
                                .execute("update rp set on_=0", [])
                                .unwrap();
                            reply.status(201)
                        }
                        _ => reply.status(201),
                    };
                }
                (
                    reply,
                    steps
                        .get(index)
                        .map(|(_, row)| row.clone())
                        .unwrap_or_default(),
                )
            },
        )
        .await;
        Self {
            expected,
            log,
            api,
            pull,
        }
    }

    fn assert_calls(&self, count: usize) {
        let log = self.log.lock().unwrap();
        assert_eq!(
            log.requests.iter().map(|(_, p, _)| p).collect::<Vec<_>>(),
            self.expected[..count].iter().collect::<Vec<_>>()
        );
        for (method, path, data) in &log.requests {
            match path.as_str() {
                "graphql" => {
                    assert_eq!(*method, Method::POST);
                    let body = data.as_ref().unwrap();
                    assert!(body["query"]
                        .as_str()
                        .unwrap()
                        .starts_with("query CommentTarget("));
                    assert_eq!(
                        body["variables"],
                        json!({"owner":OWNER,"name":"r","number":7})
                    );
                }
                COMMENT => {
                    assert_eq!(*method, Method::POST);
                    assert_eq!(*data, Some(json!({"body":BODY})));
                    assert!(log.durable);
                }
                _ => {
                    assert_eq!(*method, Method::GET);
                    assert!(data.is_none());
                }
            }
        }
    }

    fn bound<'a>(&self, a: &'a Ax, g: &'a Grant) -> Bound<'a, GitHub> {
        Bound {
            db: &a.db,
            grant: g,
            access: Access::Active(None),
            api: self.api.clone(),
        }
    }
}

#[tokio::test]
async fn https_only_the_same_owner_and_pull_may_reach_a_reservation() {
    for case in [
        Case::WrongGraphPull,
        Case::GraphError,
        Case::DifferentUser,
        Case::ReplacedDetail,
    ] {
        let ((a, g), _) = two_installations();
        let server = Scenario::start(&a, case).await;
        let result =
            CommentTarget::observe(server.bound(&a, &g), 7, &server.pull, Some(OWNER)).await;
        if case == Case::ReplacedDetail {
            assert!(result.unwrap().prepare().await.is_err());
            server.assert_calls(server.expected.len() - 2);
        } else {
            assert!(result.is_err(), "{case:?}");
            server.assert_calls(2);
        }
    }
}

async fn attempt(case: Case) {
    let ((a, g), _) = two_installations();
    let row = pending(&a);
    let server = Scenario::start(&a, case).await;
    let target = CommentTarget::observe(server.bound(&a, &g), 7, &server.pull, Some(OWNER))
        .await
        .unwrap();
    let operation = Operation::reply(&g, &row).unwrap();
    let effect = operation.begin(&a).await.unwrap().unwrap();
    let post = target.prepare().await.unwrap();
    crate::coordination::recheck_dispatch(&a, Some(&effect))
        .await
        .unwrap();
    assert!(a
        .db
        .claim_watcher_reply_for_snapshot(&row, OWNER, &g, Some(&effect))
        .unwrap());
    match case {
        Case::StalePayload => {
            a.db.0
                .lock()
                .unwrap()
                .execute("update watcher_outbox set body='replaced'", [])
                .unwrap();
        }
        Case::LostIntent => {
            a.db.0
                .lock()
                .unwrap()
                .execute("delete from coordination_state", [])
                .unwrap();
        }
        Case::Hold => a.lv.lock().unwrap().o.man = true,
        _ => {}
    }
    let (operation, effect) = if case == Case::OtherTask {
        let other = Operation::pull(&g, 8, &["different"]).unwrap();
        let effect = other.begin(&a).await.unwrap().unwrap();
        (other, effect)
    } else {
        (operation, effect)
    };
    let result = post
        .post(&a, &operation, Some(&effect), BODY, |tx| {
            Db::watcher_claim_matches(tx, &row, OWNER, &g, "uncertain")
        })
        .await;
    assert_eq!(
        result.is_ok(),
        case == Case::Ready,
        "{case:?} {:?}",
        result.as_ref().err()
    );
    let prevented = matches!(
        case,
        Case::StalePayload | Case::LostIntent | Case::OtherTask | Case::Hold
    );
    let without_readback = !matches!(
        case,
        Case::Ready
            | Case::OtherReadback
            | Case::MissingNode
            | Case::ChangedAt
            | Case::ReadbackQuota
    );
    server.assert_calls(
        server.expected.len() - usize::from(prevented) - usize::from(without_readback),
    );
    assert_eq!(
        crate::actions::quota_ready(&a.db).is_err(),
        matches!(case, Case::Quota | Case::ReadbackQuota)
    );
    // Only the scheduler can reconcile this operation and mark it delivered.
    assert_eq!(
        a.db.one(
            "select state from watcher_outbox where id='aa'",
            crate::pa![]
        )
        .unwrap()["state"],
        "uncertain"
    );
}

#[tokio::test]
async fn https_one_comment_requires_its_exact_dispatch_and_unchanged_pending_row() {
    for case in [
        Case::Ready,
        Case::StalePayload,
        Case::LostIntent,
        Case::OtherTask,
        Case::Hold,
    ] {
        attempt(case).await;
    }
}

#[tokio::test]
async fn https_acknowledgement_is_specific_and_ambiguous_responses_never_retry() {
    for case in [
        Case::BadUrl,
        Case::OtherIssue,
        Case::OtherActor,
        Case::ChangedBody,
        Case::ViaApp,
        Case::WrongStatus,
        Case::Redirect,
        Case::Unavailable,
        Case::Quota,
        Case::RevokedAfterPost,
        Case::OtherReadback,
        Case::MissingNode,
        Case::ChangedAt,
        Case::ReadbackQuota,
    ] {
        attempt(case).await;
    }
}
