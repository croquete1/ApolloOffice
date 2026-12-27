use super::*;

const TARGET: &str = "repos/croquete1/r/issues/3";

fn row(id: i64) -> Value {
    let mut user = actor();
    user["type"] = json!("User");
    json!({"user":user,"id":id,"body":"Example","author_association":"OWNER","node_id":format!("IC_fixture{id}"),
        "url":format!("https://api.github.com/repos/{REPO}/issues/comments/{id}"),
        "updated_at":"2026-03-03T03:03:03Z",
        "created_at":"2026-03-03T03:03:03Z","issue_url":format!("https://api.github.com/{TARGET}")})
}

fn steps() -> Vec<(String, Value)> {
    let issue = json!({"id":83,"user":actor(),"number":3,"state":"open","assignees":[],
        "comments":101,"title":"Fixture issue","body":null,"labels":[],
        "url":format!("https://api.github.com/{TARGET}"),
        "repository_url":"https://api.github.com/repos/croquete1/r",
        "html_url":"https://github.com/croquete1/r/issues/3","updated_at":"2026-03-04T11:11:11Z"});
    vec![
        ("user".into(), actor()),
        (format!("repos/{REPO}"), repo()),
        (TARGET.into(), issue.clone()),
        (
            format!("{TARGET}/comments?per_page=100&page=1"),
            Value::Array((1..=100).map(row).collect()),
        ),
        (
            format!("{TARGET}/comments?per_page=100&page=2"),
            json!([row(101)]),
        ),
        (TARGET.into(), issue),
    ]
}

fn links(index: usize, _: &str) -> Option<String> {
    let base = "https://api.github.com/repositories/42/issues/3/comments";
    match index {
        3 => Some(format!(
            r#"<{base}?page=2&per_page=100>; rel="next", <{base}?page=2&per_page=100>; rel="last""#
        )),
        4 => Some(format!(
            r#"<{base}?page=1&per_page=100>; rel="prev", <{base}?page=1&per_page=100>; rel="first""#
        )),
        _ => None,
    }
}

async fn read(script: &Script) -> Result<Vec<Value>> {
    let ((app, grant), _) = two_installations();
    let mut bound = Bound {
        db: &app.db,
        grant: &grant,
        access: Access::Active(None),
        api: script.api.clone(),
    };
    issue::inventory(&mut bound, 3).await.map(|(_, rows)| rows)
}

#[tokio::test]
async fn https_comments_require_consistent_links_for_this_issue_and_repository() {
    for (index, from, to) in [
        (3, "repositories/42", "repositories/43"),
        (3, "issues/3/", "issues/4/"),
        (3, "page=2", "page=3"),
        (3, "per_page=100", "per_page=99"),
        (3, "next", "unknown"),
        (3, "", ""),
        (4, "", ""),
        (4, "prev", "next"),
    ] {
        let script = Script::start(steps(), move |i, path| {
            let link = links(i, path);
            if i != index {
                return link;
            }
            if from.is_empty() {
                return None;
            }
            Some(link.unwrap().replacen(from, to, 1))
        })
        .await;
        assert!(
            matches!(read(&script).await, Err(Error::Invalid)),
            "{index} {from}"
        );
        script.assert_reads(index + 1);
    }
    let script = Script::start(steps(), links).await;
    let comments = read(&script).await.unwrap();
    assert_eq!(comments.len(), 101);
    assert_eq!(comments[0], row(1));
    assert_eq!(comments[100], row(101));
    script.assert_reads(6);
}

#[tokio::test]
async fn https_comments_stop_on_page_errors_and_recheck_the_issue() {
    for (index, key, value) in [
        (2, "id", json!(0)),
        (2, "comments", json!(10001)),
        (2, "comments", json!(u64::MAX)),
        (2, "number", json!(4)),
        (2, "body", json!({})),
        (
            2,
            "url",
            json!("https://api.github.com/repos/croquete1/r/issues/4"),
        ),
        (3, "", json!([row(1)])),
        (4, "", json!([row(100)])),
        (4, "", json!([])),
        (5, "id", json!(84)),
        (5, "state", json!("closed")),
        (5, "body", json!("edited")),
        (5, "updated_at", json!("2026-03-04T11:11:12Z")),
        (5, "comments", json!(102)),
    ] {
        let mut responses = steps();
        if key.is_empty() {
            responses[index].1 = value;
        } else {
            responses[index].1[key] = value;
        }
        let script = Script::start(responses, links).await;
        assert!(read(&script).await.is_err(), "{index} {key}");
        script.assert_reads(index + 1);
    }
}

#[tokio::test]
async fn https_byte_budget_is_cumulative_and_cannot_be_extended() {
    for (bytes, reads, success) in [(0, 0, false), (2, 1, false), (3, 2, false), (4, 2, true)] {
        let script = Script::start(
            vec![("user".into(), json!({})), ("user".into(), json!([]))],
            |_, _| None,
        )
        .await;
        let mut api = script.api.clone();
        api.limit_bytes(bytes);
        api.limit_bytes(500);
        let first = api.get("user").await;
        assert_eq!(first.is_ok(), bytes >= 2);
        if first.is_ok() {
            assert_eq!(api.get("user").await.is_ok(), success);
        }
        script.assert_reads(reads);
    }
}

fn receipt_steps() -> Vec<(String, Value)> {
    let mut result = steps();
    let mut pr = detail();
    let path = format!("repos/{REPO}/pulls/3");
    pr["number"] = json!(3);
    pr["id"] = json!(90);
    pr["url"] = json!(format!("https://api.github.com/{path}"));
    pr["issue_url"] = json!(format!("https://api.github.com/{TARGET}"));
    pr["comments"] = json!(101);
    result[2] = (path.clone(), pr.clone());
    result[5] = (path, pr);
    result[4].1[0]["body"] = json!("Sent\n\n<!-- apollo-office-reply:ab -->");
    result
}

async fn read_receipt(
    responses: Vec<(String, Value)>,
    revoke: bool,
    reads: usize,
) -> Result<Vec<Value>> {
    let ((a, grant), _) = two_installations();
    let operation =
        crate::coordination::Operation::pull(&grant, 3, &["closure-comment", "fixture"]).unwrap();
    operation.begin(&a).await.unwrap().unwrap();
    let observed = a.clone();
    let script = Script::start(responses, move |i, path| {
        if revoke && i == 3 {
            observed
                .db
                .0
                .lock()
                .unwrap()
                .execute("delete from coordination_state", [])
                .unwrap();
        }
        links(i, path)
    })
    .await;
    let receipt = operation.receipt(&a, &|_| Ok(true)).unwrap();
    let mut bound = Bound {
        db: &a.db,
        grant: &grant,
        access: Access::Receipt(&receipt),
        api: script.api.clone(),
    };
    let seen = receipt::inventory(&mut bound, 3, Target::Comments).await;
    script.assert_reads(reads);
    seen.map(|proof| proof.comments)
}

#[tokio::test]
async fn https_only_a_complete_stable_pull_can_confirm_a_generated_reply() {
    let responses = receipt_steps();
    let comments = read_receipt(responses.clone(), false, 6).await.unwrap();
    assert_eq!(comments.len(), 101);
    assert_eq!(comments[100], responses[4].1[0]);
    assert!(read_receipt(responses, true, 4).await.is_err());
    for (index, pointer, replacement) in [
        (2, "/number", json!(9)),
        (2, "/id", Value::Null),
        (2, "/user/id", json!(80)),
        (2, "/head/repo/id", json!(99)),
        (2, "/base/repo/id", json!(99)),
        (
            2,
            "/url",
            json!("https://api.github.com/repos/croquete1/r/pulls/4"),
        ),
        (
            2,
            "/issue_url",
            json!("https://api.github.com/repos/croquete1/r/issues/4"),
        ),
        (2, "/comments", json!(10001)),
        (2, "/comments", json!(-1)),
        (3, "/2/user/id", json!(99)),
        (3, "/2/user/type", json!("Bot")),
        (3, "/2/node_id", json!("IC_fixture2")),
        (3, "/2/updated_at", json!("2026-03-02T03:03:03Z")),
        (3, "/2/author_association", Value::Null),
        (
            3,
            "/2/url",
            json!("https://api.github.com/repos/croquete1/r/issues/comments/4"),
        ),
        (4, "/0/id", json!(100)),
        (
            4,
            "/0/issue_url",
            json!("https://api.github.com/repos/croquete1/r/issues/4"),
        ),
        (4, "/0/body", Value::Null),
        (5, "/id", json!(91)),
        (5, "/comments", json!(102)),
        (5, "/head/sha", json!(OTHER)),
        (5, "/base/sha", json!(OTHER)),
        (5, "/head/ref", json!("other")),
        (5, "/state", json!("closed")),
        (5, "/merged", json!(true)),
        (5, "/updated_at", json!("2026-12-24T11:00:01Z")),
    ] {
        let mut responses = receipt_steps();
        *responses[index].1.pointer_mut(pointer).unwrap() = replacement;
        assert!(
            read_receipt(responses, false, index + 1).await.is_err(),
            "{index} {pointer}"
        );
    }
}
