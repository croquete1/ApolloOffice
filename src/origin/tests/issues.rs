use super::*;

const TARGET: &str = "repos/croquete1/r/issues/3";

fn row(id: i64) -> Value {
    json!({"user":actor(),"id":id,"body":"Example","author_association":"OWNER",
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
        job: None,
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
