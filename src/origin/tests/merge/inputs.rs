//! Real HTTP pagination and GraphQL cursor handling for private merge inputs.
use super::*;
use crate::origin::merge::Candidate;
use std::sync::{Arc, Mutex};

fn pages() -> Vec<(String, Value)> {
    let (mut f, _) = closure::source(false);
    let url = format!("https://api.github.com/repos/{REPO}");
    for feed in ["check-suites", "check-runs", "status"] {
        for (page, ids) in [(1, 1..=100), (2, 101..=101)] {
            let path = format!("commits/{TOPIC}/{feed}?per_page=100&page={page}");
            let rows = ids
                .map(|id| match feed {
                    "check-suites" => {
                        json!({"id":id,"head_sha":TOPIC,"url":format!("{url}/{feed}/{id}"),
                        "status":"completed","conclusion":"success","latest_check_runs_count":1,
                        "app":{"id":19},"repository":repo()})
                    }
                    "check-runs" => {
                        json!({"id":id+200,"head_sha":TOPIC,"url":format!("{url}/{feed}/{}",id+200),
                        "status":"completed","conclusion":"success","check_suite":{"id":id},
                        "app":{"id":19},"name":format!("test {id}")})
                    }
                    "status" => {
                        json!({"id":id+400,"context":format!("build {id}"),"state":"success",
                        "url":format!("{url}/statuses/{TOPIC}")})
                    }
                    _ => unreachable!(),
                })
                .collect::<Vec<_>>();
            let value = match feed {
                "check-suites" => json!({"total_count":101,"check_suites":rows}),
                "check-runs" => json!({"total_count":101,"check_runs":rows}),
                "status" => json!({"total_count":101,"statuses":rows,"sha":TOPIC,
                    "repository":repo(),"url":format!("{url}/commits/{TOPIC}/status"),"state":"success"}),
                _ => unreachable!(),
            };
            f.push(&path, value);
        }
    }
    f.steps.into()
}

fn link(_: usize, path: &str) -> Option<String> {
    let route = path.strip_prefix("repos/croquete1/r/commits/")?;
    let (commit, page) = route.split_once('?')?;
    if !commit.contains('/') {
        return None;
    }
    let url = format!("https://api.github.com/repositories/42/commits/{commit}");
    match page {
        "per_page=100&page=1" => Some(format!(
            r#"<{url}?page=2&per_page=100>; rel="next", <{url}?per_page=100&page=2>; rel="last""#
        )),
        "per_page=100&page=2" => Some(format!(
            r#"<{url}?page=1&per_page=100>; rel="prev", <{url}?per_page=100&page=1>; rel="first""#
        )),
        _ => None,
    }
}

async fn read(script: &Script) -> std::result::Result<(Value, Value), String> {
    let ((a, g), _) = two_installations();
    let mut source = Candidate::from_source(
        Bound {
            db: &a.db,
            grant: &g,
            api: script.api.clone(),
            access: Access::Active(None),
        },
        7,
    )
    .unwrap();
    source.pull().await.unwrap();
    source.checks().await
}

#[tokio::test]
async fn https_check_inventory_binds_all_three_feeds_to_the_requested_ref() {
    let steps = pages();
    let total = steps.len();
    let script = Script::start(steps, link).await;
    let (runs, statuses) = read(&script).await.unwrap();
    script.assert_reads(total);
    assert_eq!(runs["check_runs"].as_array().unwrap().len(), 101);
    assert_eq!(runs["check_runs"][100]["id"], 301);
    assert_eq!(statuses["statuses"][100]["id"], 501);
}

#[tokio::test]
async fn https_check_inventory_rejects_changed_links_and_incomplete_second_pages() {
    let steps = pages();
    let before = steps.len() - 6;
    for (offset, needle, replacement) in [
        (0, "repositories/42", "repositories/43"),
        (1, TOPIC, OTHER),
        (2, "check-runs", "check-suites"),
        (3, "page=1&", "page=3&"),
        (4, "per_page=100", "per_page=10"),
        (5, "status", "check-runs"),
    ] {
        let index = before + offset;
        let script = Script::start(steps.clone(), move |n, p| {
            let header = link(n, p)?;
            if n != index {
                return Some(header);
            }
            let wrong = header.replace(needle, replacement);
            assert_ne!(wrong, header);
            Some(wrong)
        })
        .await;
        assert!(read(&script).await.is_err(), "{offset}");
        script.assert_reads(index + 1);
    }
    for (offset, field, value) in [
        (0, "/total_count", json!(1001)),
        (1, "/check_suites", json!([])),
        (1, "/check_suites/0/id", json!(1)),
        (2, "/total_count", json!(201)),
        (3, "/total_count", json!(102)),
        (3, "/check_runs/0/app/id", json!(99)),
        (4, "/repository/id", json!(43)),
        (5, "/statuses/0/context", json!("BUILD 1")),
        (5, "/sha", json!(OTHER)),
    ] {
        let mut bad = steps.clone();
        let dst = bad[before + offset].1.pointer_mut(field).unwrap();
        assert_ne!(*dst, value);
        *dst = value;
        let script = Script::start(bad, link).await;
        assert!(read(&script).await.is_err(), "{field}");
        script.assert_reads(before + offset + 1);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ThreadCase {
    Valid,
    Revoked,
    Paused,
    ReplacedPull,
    RepeatedCursor,
    ChangedDecision,
    MissingNode,
    Unresolved,
    WrongBase,
    WrongViewer,
    Errors,
}

fn connection(pr: &Value, second: bool) -> Value {
    let (ids, cursor) = if second {
        (101..=101, "final")
    } else {
        (1..=100, "continue")
    };
    let nodes = ids
        .map(|n| {
            json!({"id":format!("PRRT_{n}"),"isResolved":true,
        "pullRequest":{"id":pr["node_id"]}})
        })
        .collect::<Vec<_>>();
    json!({"data":{"viewer":actor(),"repository":{
        "id":"R_fixture","fullDatabaseId":"42","nameWithOwner":REPO,"owner":actor(),
        "pullRequest":{"id":pr["node_id"],"fullDatabaseId":"74","number":7,
            "state":"OPEN","headRefOid":TOPIC,"baseRefOid":BASE,"updatedAt":pr["updated_at"],
            "isDraft":false,"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","author":actor(),
            "reviewDecision":null,"reviewThreads":{"totalCount":101,"nodes":nodes,
            "pageInfo":{"hasNextPage":!second,"endCursor":cursor}}
        }
    }}})
}

async fn threads(case: ThreadCase) {
    let ((a, g), _) = two_installations();
    let (initial, pr) = closure::source(false);
    let mut second = connection(&pr, true);
    let path = "/data/repository/pullRequest";
    let view = second.pointer_mut(path).unwrap();
    match case {
        ThreadCase::ChangedDecision => view["reviewDecision"] = json!("CHANGES_REQUESTED"),
        ThreadCase::ReplacedPull => {
            view["reviewThreads"]["nodes"][0]["pullRequest"]["id"] = json!("PR_other")
        }
        ThreadCase::RepeatedCursor => {
            view["reviewThreads"]["pageInfo"]["endCursor"] = json!("continue")
        }
        ThreadCase::MissingNode => view["reviewThreads"]["nodes"] = json!([]),
        ThreadCase::Unresolved => view["reviewThreads"]["nodes"][0]["isResolved"] = json!(false),
        ThreadCase::WrongBase => view["baseRefOid"] = json!(OTHER),
        ThreadCase::WrongViewer => second["data"]["viewer"]["id"] = json!(43),
        ThreadCase::Errors => second["errors"] = json!([{"message":"incomplete"}]),
        _ => {}
    }
    let before = initial.steps.len();
    let mut steps = initial.steps;
    steps.push_back(("graphql".into(), connection(&pr, false)));
    steps.push_back(("graphql".into(), second));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let record = calls.clone();
    let app = a.clone();
    let (dir, _guard) = crate::test_support::protected_directory();
    let api =
        crate::github_http::fixture::serve(&dir, "thread-page", 32, move |method, path, data| {
            let mut history = record.lock().unwrap();
            let index = history.len();
            history.push((method, path, data));
            let mut reply = hyper::Response::builder().status(200);
            if index == before {
                match case {
                    ThreadCase::Revoked => {
                        app.db
                            .0
                            .lock()
                            .unwrap()
                            .execute("update rp set on_=0", [])
                            .unwrap();
                    }
                    ThreadCase::Paused => reply = reply.status(429).header("retry-after", "90"),
                    _ => {}
                }
            }
            (
                reply,
                steps
                    .get(index)
                    .map(|(_, row)| row.clone())
                    .unwrap_or_default(),
            )
        })
        .await;
    let mut source = Candidate::from_source(
        Bound {
            db: &a.db,
            grant: &g,
            api,
            access: Access::Active(None),
        },
        7,
    )
    .unwrap();
    source.pull().await.unwrap();
    let result = source.threads(&json!({"reviewDecision":null})).await;
    assert_eq!(result.is_ok(), case == ThreadCase::Valid, "{case:?}");
    assert_eq!(
        crate::actions::quota_ready(&a.db).is_err(),
        case == ThreadCase::Paused
    );
    let history = calls.lock().unwrap();
    let pages = if matches!(case, ThreadCase::Paused | ThreadCase::Revoked) {
        1
    } else {
        2
    };
    assert_eq!(history.len(), before + pages, "{case:?}");
    for (index, (method, path, data)) in history[before..].iter().enumerate() {
        assert_eq!(method, &Method::POST);
        assert_eq!(path, "graphql");
        let body = data.as_ref().unwrap();
        assert!(body["query"]
            .as_str()
            .unwrap()
            .starts_with("query MergeThreads("));
        assert_eq!(
            body["variables"],
            json!({"owner":"croquete1","name":"r","number":7,
            "cursor":if index==0 {None}else{Some("continue")}})
        );
    }
}

#[tokio::test]
async fn https_threads_require_complete_current_pages_and_active_approval() {
    for case in [
        ThreadCase::Valid,
        ThreadCase::Revoked,
        ThreadCase::Paused,
        ThreadCase::ReplacedPull,
        ThreadCase::RepeatedCursor,
        ThreadCase::ChangedDecision,
        ThreadCase::MissingNode,
        ThreadCase::Unresolved,
        ThreadCase::WrongBase,
        ThreadCase::WrongViewer,
        ThreadCase::Errors,
    ] {
        threads(case).await;
    }
}
