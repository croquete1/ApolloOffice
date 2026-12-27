//! Real HTTPS transport. The companion Steward tests exercise the actual
//! closure ledger, including lost responses and activation changes.
use super::*;
use crate::{coordination::Operation, origin::closure::Candidate};
use std::sync::{Arc, Mutex};

const PULL: &str = "repos/croquete1/r/pulls/7";
const TIME: &str = "2026-12-24T11:00:00Z";
const SEARCH: &str = concat!(
    "search/issues?q=repo%3Acroquete1%2Fr+is%3Apr+is%3Amerged+",
    "author%3Acroquete1+base%3Amain+3+in%3Atitle%2Cbody&per_page=100"
);

pub(super) fn source(closed: bool) -> (Fixture, Value) {
    let (mut f, mut pr) = reviews::discussion();
    pr["user"]["type"] = json!("User");
    pr["author_association"] = json!("OWNER");
    pr["node_id"] = json!("PR_target");
    pr["created_at"] = json!("2026-11-24T11:00:00Z");
    pr["state"] = json!(if closed { "closed" } else { "open" });
    pr["merged_at"] = Value::Null;
    pr["closed_at"] = if closed { json!(TIME) } else { Value::Null };
    for side in ["head", "base"] {
        pr[side]["repo"]["node_id"] = json!("R_fixture");
    }
    for (path, row) in f.steps.iter_mut() {
        if path == PULL {
            *row = pr.clone();
        }
    }
    (f, pr)
}

fn client<'a>(a: &'a crate::app::Ax, grant: &'a Grant, api: GitHub) -> Candidate<'a> {
    Candidate::from_source(
        Bound {
            db: &a.db,
            grant,
            api,
            access: Access::Active(None),
        },
        "main",
        7,
    )
    .unwrap()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Case {
    Valid,
    Hold,
    WrongTask,
    WrongStatus,
    Redirect,
    Busy,
    Quota,
    WrongNode,
    Reopened,
    ChangedTitle,
    Revoked,
    LostIntent,
    ReadbackQuota,
    ReadbackId,
    ReadbackBody,
}

async fn attempt(case: Case) {
    let ((a, g), _) = two_installations();
    let (initial, _) = source(false);
    let (mut readback, mut reply) = source(true);
    let operation = Operation::pull(&g, 7, &["close", "fixture"]).unwrap();
    let effect = operation.begin(&a).await.unwrap().unwrap();
    match case {
        Case::WrongNode => reply["node_id"] = json!("PR_other"),
        Case::ChangedTitle => reply["title"] = json!("different"),
        Case::Reopened => reply["state"] = json!("open"),
        Case::ReadbackId | Case::ReadbackBody => {
            for (p, row) in readback.steps.iter_mut().filter(|(p, _)| p == PULL) {
                assert_eq!(p, PULL);
                if case == Case::ReadbackId {
                    row["id"] = json!(75);
                } else {
                    row["body"] = json!("changed");
                }
            }
        }
        _ => {}
    }
    let before = initial.steps.len();
    let mut steps = initial.steps;
    steps.push_back((PULL.into(), reply));
    steps.extend(readback.steps);
    let wanted = match case {
        Case::Hold | Case::WrongTask => before,
        Case::Revoked
        | Case::WrongStatus
        | Case::WrongNode
        | Case::Reopened
        | Case::ChangedTitle
        | Case::Redirect
        | Case::Busy
        | Case::Quota => before + 1,
        Case::ReadbackQuota | Case::LostIntent => before + 2,
        _ => steps.len(),
    };
    let expected = steps
        .iter()
        .take(wanted)
        .map(|(p, _)| p.clone())
        .collect::<Vec<_>>();
    let log = Arc::new(Mutex::new(Vec::new()));
    let record = log.clone();
    let app = a.clone();
    let (dir, _guard) = crate::test_support::protected_directory();
    let api = crate::github_http::fixture::serve(&dir, "closure", 64, move |method, path, data| {
        let mut calls = record.lock().unwrap();
        let index = calls.len();
        calls.push((method, path, data));
        let mut response = hyper::Response::builder().status(200);
        if index == before {
            response = match case {
                Case::WrongStatus => response.status(201),
                Case::Redirect => response.status(307).header("location", "/unexpected"),
                Case::Busy => response.status(503),
                Case::Quota => response.status(429).header("retry-after", "90"),
                Case::Revoked => {
                    app.db
                        .0
                        .lock()
                        .unwrap()
                        .execute("update rp set on_=0", [])
                        .unwrap();
                    response
                }
                _ => response,
            };
        } else if index == before + 1 {
            match case {
                Case::LostIntent => {
                    app.db
                        .0
                        .lock()
                        .unwrap()
                        .execute("delete from coordination_state", [])
                        .unwrap();
                }
                Case::ReadbackQuota => response = response.status(429).header("retry-after", "90"),
                _ => {}
            }
        }
        (
            response,
            steps
                .get(index)
                .map(|(_, value)| value.clone())
                .unwrap_or_default(),
        )
    })
    .await;
    let mut source = client(&a, &g, api);
    let observed = source.pull(7).await.unwrap();
    crate::coordination::recheck_dispatch(&a, Some(&effect))
        .await
        .unwrap();
    if case == Case::Hold {
        a.lv.lock().unwrap().o.man = true;
    }
    let (operation, effect) = if case == Case::WrongTask {
        let other = Operation::pull(&g, 8, &["close", "other"]).unwrap();
        let active = other.begin(&a).await.unwrap().unwrap();
        (other, active)
    } else {
        (operation, effect)
    };
    let result = source
        .close(&a, &operation, &effect, &observed, |tx| {
            g.current_in(tx, None)
        })
        .await;
    assert_eq!(
        result.is_ok(),
        case == Case::Valid,
        "{case:?} {:?}",
        result.as_ref().err()
    );
    assert_eq!(
        crate::actions::quota_ready(&a.db).is_err(),
        matches!(case, Case::ReadbackQuota | Case::Quota)
    );
    let calls = log.lock().unwrap();
    assert_eq!(calls.len(), wanted, "{case:?}");
    for (index, (method, path, data)) in calls.iter().enumerate() {
        assert_eq!(path, &expected[index]);
        if index == before {
            assert_eq!(method, &Method::PATCH);
            assert_eq!(*data, Some(json!({"state":"closed"})));
        } else {
            assert_eq!(method, &Method::GET);
            assert!(data.is_none());
        }
    }
}

#[tokio::test]
async fn https_only_the_reserved_target_can_be_closed_once() {
    for case in [
        Case::Valid,
        Case::Hold,
        Case::WrongTask,
        Case::WrongStatus,
        Case::Redirect,
        Case::Busy,
        Case::Quota,
        Case::WrongNode,
        Case::Reopened,
        Case::ChangedTitle,
    ] {
        attempt(case).await;
    }
}

#[tokio::test]
async fn https_closure_readback_is_an_authorized_source_check() {
    for case in [
        Case::Revoked,
        Case::LostIntent,
        Case::ReadbackQuota,
        Case::ReadbackId,
        Case::ReadbackBody,
    ] {
        attempt(case).await;
    }
}

fn hit(n: i64) -> Value {
    json!({"user":{"login":"croquete1","id":crate::coordination::OWNER,"type":"User"},
        "number":n,"id":n+1500,"node_id":format!("PR_{n}"),"state":"closed","author_association":"OWNER",
        "created_at":TIME,"closed_at":TIME,"updated_at":TIME,
        "repository_url":"https://api.github.com/repos/croquete1/r",
        "url":format!("https://api.github.com/repos/croquete1/r/issues/{n}"),
        "html_url":format!("https://github.com/croquete1/r/pull/{n}"),
        "pull_request":{"url":format!("https://api.github.com/repos/croquete1/r/pulls/{n}"),"merged_at":TIME}})
}

#[tokio::test]
async fn https_search_rejects_truncation_and_duplicate_identities_at_the_real_limit() {
    let ((a, g), _) = two_installations();
    for (count, field, link, accepted) in [
        (0, "", false, true),
        (99, "", false, true),
        (100, "", false, false),
        (1, "", true, false),
        (2, "id", false, false),
        (2, "node_id", false, false),
        (2, "number", false, false),
    ] {
        let mut items = (1..=count).map(hit).collect::<Vec<_>>();
        if !field.is_empty() {
            items[1][field] = items[0][field].clone();
        }
        let response = json!({"total_count":count,"incomplete_results":false,"items":items});
        let script = Script::start(vec![(SEARCH.into(), response)], move |_, _| {
            link.then(|| format!("<https://api.github.com/{SEARCH}&page=2>; rel=\"next\""))
        })
        .await;
        let mut scope = client(&a, &g, script.api.clone());
        let result = scope.search(3).await;
        assert_eq!(result.is_ok(), accepted, "{count} {field} {link}");
        script.assert_reads(1);
    }
}

#[tokio::test]
async fn https_closer_proof_requires_viewer_issue_repository_and_exact_replacement() {
    let ((a, g), _) = two_installations();
    let mut pr = source(true).1;
    pr["merged_at"] = json!(TIME);
    pr["merged"] = json!(true);
    pr["merged_by"] = actor();
    let issue = json!({"number":3,"node_id":"I_3","id":48,"closed_at":TIME,"updated_at":TIME});
    let graph = json!({"data":{"viewer":actor(),"repository":{
        "nameWithOwner":REPO,"id":"R_fixture","fullDatabaseId":"42","owner":actor(),
        "issue":{"number":3,"id":"I_3","fullDatabaseId":"48","author":actor(),"closed":true,"updatedAt":TIME,"closedAt":TIME,
        "timelineItems":{"pageInfo":{"hasNextPage":false},"nodes":[{"id":"CE_1","actor":actor(),"createdAt":TIME,
        "closer":{"__typename":"PullRequest","id":"PR_target","fullDatabaseId":"74","number":7,"merged":true,"mergedAt":TIME,
        "headRefOid":TOPIC,"baseRefOid":BASE,"repository":{"id":"R_fixture","nameWithOwner":REPO,"fullDatabaseId":"42"}}}]}}}}});
    for field in [
        "",
        "/data/viewer/id",
        "/data/repository/fullDatabaseId",
        "/data/repository/issue/id",
        "/data/repository/issue/timelineItems/nodes/0/closer/fullDatabaseId",
        "/data/repository/issue/timelineItems/nodes/0/closer/headRefOid",
        "/data/repository/issue/timelineItems/nodes/0/actor/id",
        "/data/repository/issue/timelineItems/nodes/0/closer/repository/id",
    ] {
        let mut response = graph.clone();
        if !field.is_empty() {
            *response.pointer_mut(field).unwrap() = Value::Null;
        }
        let log = Arc::new(Mutex::new(Vec::new()));
        let calls = log.clone();
        let (dir, _guard) = crate::test_support::protected_directory();
        let api =
            crate::github_http::fixture::serve(&dir, "event", 4, move |method, path, data| {
                calls.lock().unwrap().push((method, path, data));
                (hyper::Response::builder().status(200), response.clone())
            })
            .await;
        let mut source = client(&a, &g, api);
        let result = source.event(&issue, &pr).await;
        assert_eq!(matches!(result, Ok(Some(_))), field.is_empty(), "{field}");
        let seen = log.lock().unwrap();
        let [(method, path, Some(data))] = seen.as_slice() else {
            panic!("expected a single query")
        };
        assert_eq!(method, &Method::POST);
        assert_eq!(path, "graphql");
        assert_eq!(
            data["variables"],
            json!({"owner":"croquete1","name":"r","number":3})
        );
        assert!(data["query"]
            .as_str()
            .unwrap()
            .starts_with("query ClosingEvent("));
    }
}
