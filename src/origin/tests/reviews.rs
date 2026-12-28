use super::*;

const DATE: &str = "2026-12-24T11:00:00Z";
const PULL: &str = "https://api.github.com/repos/croquete1/r/pulls/7";
const ISSUE: &str = "https://api.github.com/repos/croquete1/r/issues/7";
const PROBE: usize = 11;
const LAST: usize = 16;

fn comment(id: i64) -> Value {
    json!({"user":actor(),"id":id,"body":"Example","author_association":"OWNER",
        "created_at":DATE,"updated_at":DATE,"issue_url":ISSUE})
}

fn review(id: i64) -> Value {
    json!({"user":actor(),"id":id,"node_id":format!("PRR_{id}"),"state":"COMMENTED",
        "body":"Needs work","submitted_at":DATE,"commit_id":TOPIC,
        "author_association":"OWNER","pull_request_url":PULL})
}

fn inline(id: i64) -> Value {
    json!({"user":actor(),"id":id,"pull_request_review_id":id,"body":"Inline","author_association":"OWNER",
        "created_at":DATE,"updated_at":DATE,"pull_request_url":PULL,"path":"src/main.rs",
        "commit_id":TOPIC,"original_line":1,"line":null,"diff_hunk":"@@ -1 +1 @@"})
}

pub(super) fn discussion() -> (Fixture, Value) {
    let mut f = Fixture::review();
    let mut pr = detail();
    for (field, value) in [
        ("html_url", json!("https://github.com/croquete1/r/pull/7")),
        ("id", json!(74)),
        ("url", json!(PULL)),
        ("issue_url", json!(ISSUE)),
        ("comments", json!(101)),
        ("review_comments", json!(101)),
    ] {
        pr[field] = value;
    }
    for i in [5, 8] {
        f.steps[i].1 = pr.clone();
    }
    (f, pr)
}

fn steps() -> Vec<(String, Value)> {
    let (mut f, pr) = discussion();
    let mut page = |path: &str, row: fn(i64) -> Value| {
        if path == "pulls/7/reviews" {
            f.push("pulls/7/reviews?per_page=1", json!([review(1)]));
        }
        f.push(
            &format!("{path}?per_page=100&page=1"),
            Value::Array((1..=100).map(row).collect()),
        );
        f.push(&format!("{path}?per_page=100&page=2"), json!([row(101)]));
    };
    page("issues/7/comments", comment);
    page("pulls/7/reviews", review);
    page("pulls/7/comments", inline);
    f.push("pulls/7", pr);
    f.steps.into()
}

fn links(index: usize, _: &str) -> Option<String> {
    let (path, start) = match index {
        9 | 10 => ("issues/7/comments", 9),
        PROBE => return Some(r#"<https://api.github.com/repositories/42/pulls/7/reviews?per_page=1&page=2>; rel="next", <https://api.github.com/repositories/42/pulls/7/reviews?page=101&per_page=1>; rel="last""#.into()),
        12 | 13 => ("pulls/7/reviews",12),
        14 | 15 => ("pulls/7/comments",14),
        _=> return None,
    };
    let base = format!("https://api.github.com/repositories/42/{path}");
    if index == start {
        Some(format!(
            r#"<{base}?page=2&per_page=100>; rel="next", <{base}?page=2&per_page=100>; rel="last""#
        ))
    } else {
        Some(format!(
            r#"<{base}?page=1&per_page=100>; rel="prev", <{base}?page=1&per_page=100>; rel="first""#
        ))
    }
}

fn view() -> Value {
    json!({"number":7,"state":"OPEN","reviewDecision":null,"mergedAt":null,"updatedAt":DATE,"title":"example","url":"https://github.com/croquete1/r/pull/7",
        "headRefOid":TOPIC,"baseRefOid":BASE,"headRefName":"work/7","baseRefName":"main",
        "headRepositoryOwner":{"login":"croquete1"},"headRepository":{"name":"r"}})
}

async fn read(script: &Script) -> Result<crate::origin::reviews::Inventory> {
    let ((app, grant), _) = two_installations();
    let mut api = Bound {
        db: &app.db,
        grant: &grant,
        access: Access::Active(None),
        api: script.api.clone(),
    };
    crate::origin::reviews::inventory(&mut api, 7, &view()).await
}

#[tokio::test]
async fn https_three_feeds_require_full_linked_pages_and_a_stable_pull() {
    let script = Script::start(steps(), links).await;
    let result = read(&script).await.unwrap();
    for (got, last) in [
        (&result.issues, comment(101)),
        (&result.reviews, review(101)),
        (&result.inline, inline(101)),
    ] {
        assert_eq!(got.len(), 101);
        assert_eq!(got.last(), Some(&last));
    }
    script.assert_reads(LAST + 1);
    for broken in [9, 10, 12, 13, 14, 15] {
        let script = Script::start(steps(), move |index, path| {
            if index == broken {
                None
            } else {
                links(index, path)
            }
        })
        .await;
        assert!(read(&script).await.is_err(), "missing link {broken}");
        script.assert_reads(broken + 1);
    }
    for (key, value) in [
        ("comments", json!(100)),
        ("id", json!(75)),
        ("review_comments", json!(102)),
        ("updated_at", json!("2026-12-24T11:01:00Z")),
    ] {
        let mut rows = steps();
        rows[LAST].1[key] = value;
        let script = Script::start(rows, links).await;
        assert!(read(&script).await.is_err(), "changed {key}");
        script.assert_reads(LAST + 1);
    }
}

#[tokio::test]
async fn https_review_cardinality_cannot_be_forged_or_hidden_by_omitting_links() {
    for (from, to) in [
        ("repositories/42/", "repositories/99/"),
        ("pulls/7/reviews", "pulls/8/reviews"),
        ("pulls/7/reviews", "pulls/7/comments"),
        ("?per_page=1&", "?per_page=2&"),
        ("page=101&", "page=0101&"),
        ("page=101&", "page=10001&"),
        ("rel=\"last\"", "rel=\"prev\""),
        ("page=2>", "page=3>"),
    ] {
        let script = Script::start(steps(), move |index, path| {
            let header = links(index, path)?;
            if index == PROBE {
                let changed = header.replace(from, to);
                assert_ne!(changed, header);
                Some(changed)
            } else {
                Some(header)
            }
        })
        .await;
        assert!(read(&script).await.is_err(), "{from} -> {to}");
        script.assert_reads(PROBE + 1);
    }
    for body in [
        json!({"count":101}),
        json!([101, [review(1)]]),
        json!([]),
        json!([review(1), review(2)]),
    ] {
        let mut rows = steps();
        rows[PROBE].1 = body;
        let script = Script::start(rows, links).await;
        assert!(read(&script).await.is_err());
        script.assert_reads(PROBE + 1);
    }
    let mut rows = steps();
    rows[PROBE].1[0]["body"] = json!("Earlier body");
    let script = Script::start(rows, links).await;
    assert!(read(&script).await.is_err());
    script.assert_reads(PROBE + 2);

    for index in [10, 13, 15] {
        let mut rows = steps();
        rows[index].1[0] = rows[index - 1].1[99].clone();
        let script = Script::start(rows, links).await;
        assert!(read(&script).await.is_err());
        script.assert_reads(index + 1);
    }
}

#[tokio::test]
async fn https_review_rows_are_checked_before_the_next_request() {
    for (index, field, bad) in [
        (9, "author_association", json!("COLLABORATOR")),
        (9, "updated_at", json!("2026-12-24T10:59:59Z")),
        (10, "created_at", json!(false)),
        (PROBE, "user", json!({"login":"croquete1","id":999})),
        (
            PROBE,
            "pull_request_url",
            json!("https://api.github.com/repos/croquete1/r/pulls/8"),
        ),
        (12, "state", json!("UNKNOWN")),
        (13, "node_id", json!("PRR_1")),
        (13, "submitted_at", json!("2026-12-24T10:59:59Z")),
        (14, "pull_request_review_id", json!(108)),
        (14, "commit_id", json!("0".repeat(40))),
        (15, "diff_hunk", json!({})),
        (15, "line", json!(-1)),
        (15, "path", json!("../other")),
        (15, "body", Value::Null),
    ] {
        let mut rows = steps();
        let row = usize::from(index == 12);
        rows[index].1[row][field] = bad;
        let script = Script::start(rows, links).await;
        assert!(read(&script).await.is_err(), "{index} {field}");
        script.assert_reads(index + 1);
    }
}

#[tokio::test]
async fn https_discussion_shares_one_budget_including_the_final_read() {
    let rows = steps();
    let before = rows[..LAST]
        .iter()
        .map(|(_, data)| data.to_string().len())
        .sum::<usize>();
    let total = before + rows[LAST].1.to_string().len();
    for (limit, requests, success) in [
        (before, LAST, false),
        (total - 1, LAST + 1, false),
        (total, LAST + 1, true),
    ] {
        let mut script = Script::start(rows.clone(), links).await;
        script.api.limit_bytes(limit);
        assert_eq!(read(&script).await.is_ok(), success);
        script.assert_reads(requests);
    }
}

fn permission_page(first: bool) -> Value {
    let ids = if first { 1..=100 } else { 101..=101 };
    let nodes=ids.map(|id|json!({"state":"CHANGES_REQUESTED","author":actor(),"id":format!("PRR_{id}"),"fullDatabaseId":id.to_string(),"authorCanPushToRepository":true})).collect::<Vec<_>>();
    json!({"data":{"viewer":actor(),"repository":{"owner":actor(),"nameWithOwner":REPO,"fullDatabaseId":42,
        "pullRequest":{"number":7,"fullDatabaseId":"74","author":actor(),"state":"OPEN","headRefOid":TOPIC,
        "baseRefOid":BASE,"updatedAt":DATE,"reviewDecision":"CHANGES_REQUESTED",
        "reviews":{"totalCount":101,"pageInfo":{"hasNextPage":first,"endCursor":if first {"next"} else {"end"}},"nodes":nodes}}}}})
}

#[tokio::test]
async fn https_permissions_bind_both_queries_and_stop_after_revocation_or_pause() {
    use crate::github_http::fixture::serve;
    use hyper::Response;
    use std::sync::{Arc, Mutex};

    for (fault, extra) in [
        (None, 3),
        (Some("update rp set on_=0"), 1),
        (
            Some("insert into actions_quota(slot,resume) values(1,4102444800000)"),
            1,
        ),
    ] {
        let ((app, grant), _) = two_installations();
        let other = app.clone();
        let mut rows = steps();
        for (_, page) in &mut rows[PROBE..=13] {
            for row in page.as_array_mut().unwrap() {
                row["state"] = json!("CHANGES_REQUESTED");
            }
        }
        rows.insert(LAST, ("graphql".to_string(), permission_page(true)));
        rows.insert(LAST + 1, ("graphql".to_string(), permission_page(false)));
        let expected = rows.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let (dir, _cleanup) = crate::test_support::protected_directory();
        let client = serve(&dir, "permissions", 32, move |m, p, body| {
            let mut list = seen.lock().unwrap();
            let index = list.len();
            list.push((m, p.clone(), body));
            let mut builder = Response::builder().status(200);
            if let Some(header) = links(index, &p) {
                builder = builder.header("link", header);
            }
            if index == LAST {
                if let Some(sql) = fault {
                    other.db.0.lock().unwrap().execute_batch(sql).unwrap();
                }
            }
            (
                builder,
                rows.get(index)
                    .map(|(_, data)| data.clone())
                    .unwrap_or_default(),
            )
        })
        .await;
        let mut api = Bound {
            db: &app.db,
            grant: &grant,
            access: Access::Active(None),
            api: client,
        };
        let mut original = view();
        original["reviewDecision"] = json!("CHANGES_REQUESTED");
        let result = crate::origin::reviews::inventory(&mut api, 7, &original).await;
        if fault.is_some() {
            assert!(result.is_err());
        } else {
            let approved = result.unwrap();
            assert_eq!(approved.reviews.len(), 101);
            assert_eq!(
                approved.authorized,
                (1..=101).map(|i| format!("PRR_{i}")).collect::<Vec<_>>()
            );
        }
        let list = calls.lock().unwrap();
        assert_eq!(list.len(), LAST + extra);
        for (index, (method, path, data)) in list.iter().enumerate() {
            assert_eq!(path, &expected[index]);
            if path == "graphql" {
                assert_eq!(*method, Method::POST);
                let body = data.as_ref().unwrap();
                let query = body["query"].as_str().unwrap();
                assert!(
                    query.starts_with("query ReviewPermissions(") && !query.contains("mutation")
                );
                assert!(
                    query.contains("authorCanPushToRepository")
                        && query.contains("states:[CHANGES_REQUESTED]")
                );
                let cursor = if index == LAST {
                    Value::Null
                } else {
                    json!("next")
                };
                assert_eq!(
                    body["variables"],
                    json!({"owner":"croquete1","name":"r","number":7,"cursor":cursor})
                );
            } else {
                assert_eq!(*method, Method::GET);
                assert!(data.is_none());
            }
        }
    }
}

#[tokio::test]
async fn https_first_pull_and_comment_sources_must_already_match() {
    for (field, new) in [
        ("id", json!(75)),
        ("comments", json!(102)),
        ("review_comments", json!(0)),
        (
            "issue_url",
            json!("https://api.github.com/repos/croquete1/r/issues/8"),
        ),
    ] {
        let mut rows = steps();
        rows[5].1[field] = new;
        let script = Script::start(rows, links).await;
        assert!(read(&script).await.is_err(), "{field}");
        script.assert_reads(9);
    }
    for index in [9, PROBE, 14] {
        for field in ["type", "performed_via_github_app"] {
            let mut rows = steps();
            if field == "type" {
                rows[index].1[0]["user"]["type"] = json!("Bot");
            } else {
                rows[index].1[0][field] = json!({"id":29});
            }
            if index == PROBE {
                rows[12].1[0] = rows[PROBE].1[0].clone();
            }
            let script = Script::start(rows, links).await;
            assert!(read(&script).await.is_err(), "{index} {field}");
            script.assert_reads(index + 1);
        }
    }
}
