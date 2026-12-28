//! Exercise the real asynchronous update endpoint over local TLS.
use super::*;
use crate::origin::merge::update;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Update {
    Valid,
    ApiUrl,
    DifferentPull,
    MissingMessage,
    Legacy,
    Replaced,
    Paused,
    Response(u16),
}

async fn send(case: Update) {
    let ((a, g), _) = two_installations();
    let (source, _) = closure::source(false);
    let steps = source.steps;
    let before = steps.len();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let record = calls.clone();
    let app = a.clone();
    let (dir, _guard) = crate::test_support::protected_directory();
    let api = crate::github_http::fixture::serve(&dir, "branch", 64, move |method, path, data| {
        let mut log = record.lock().unwrap();
        let index = log.len();
        log.push((method, path, data));
        if let Some((_, row)) = steps.get(index) {
            return (hyper::Response::builder().status(200), row.clone());
        }
        let mut response = hyper::Response::builder().status(202);
        let mut body =
            json!({"message":"requested","url":format!("https://github.com/repos/{REPO}/pulls/7")});
        match case {
            Update::ApiUrl => {
                body["url"] = json!(format!("https://api.github.com/repos/{REPO}/pulls/7"))
            }
            Update::DifferentPull => {
                body["url"] = json!(format!("https://github.com/repos/{REPO}/pulls/8"))
            }
            Update::MissingMessage => body["message"] = json!(" "),
            Update::Replaced => app.db.ks("update-ticket", &json!("replaced")),
            Update::Paused => app
                .db
                .0
                .lock()
                .unwrap()
                .execute_batch(
                    "insert into actions_quota(slot,resume) values(1,9223372036854775807)",
                )
                .unwrap(),
            Update::Response(307) => {
                response = response.status(307).header("location", "/unexpected")
            }
            Update::Response(status) => response = response.status(status),
            _ => {}
        }
        (response, body)
    })
    .await;
    let mut client = Candidate::from_source(
        Bound {
            db: &a.db,
            grant: &g,
            api,
            access: Access::Active(None),
        },
        7,
    )
    .unwrap();
    client.pull().await.unwrap();
    let target = client.update_target().unwrap();
    let scope = update::Scope {
        number: 7,
        head: TOPIC,
        base: BASE,
        target: Some(&target),
    };
    let request = if case == Update::Legacy {
        update::Scope {
            target: None,
            ..scope
        }
    } else {
        scope
    };
    let operation = request.operation(&g).unwrap();
    let effect = operation.begin(&a).await.unwrap().unwrap();
    crate::coordination::recheck_dispatch(&a, Some(&effect))
        .await
        .unwrap();
    a.db.ks("update-ticket", &json!("reserved"));
    let result = client
        .update_branch(&a, scope, &effect, |tx| {
            tx.query_row(
                "select exists(select 1 from kv where k='update-ticket' and v=?)",
                [json!("reserved").to_string()],
                |r| r.get(0),
            )
        })
        .await;
    assert_eq!(
        result.is_ok(),
        matches!(case, Update::Valid | Update::ApiUrl),
        "{case:?}"
    );
    assert_eq!(
        crate::actions::quota_ready(&a.db).is_err(),
        matches!(case, Update::Response(429 | 403) | Update::Paused)
    );
    let calls = calls.lock().unwrap();
    assert_eq!(
        calls.len(),
        before + usize::from(case != Update::Legacy),
        "{case:?}"
    );
    assert!(calls[..before]
        .iter()
        .all(|(m, _, d)| *m == Method::GET && d.is_none()));
    if case != Update::Legacy {
        assert_eq!(
            calls[before],
            (
                Method::PUT,
                format!("repos/{REPO}/pulls/7/update-branch"),
                Some(json!({"expected_head_sha":TOPIC}))
            )
        );
    }
}

#[tokio::test]
async fn https_only_accepts_a_targeted_update_response_with_an_unchanged_ticket() {
    for case in [
        Update::Legacy,
        Update::Replaced,
        Update::Paused,
        Update::DifferentPull,
        Update::MissingMessage,
        Update::ApiUrl,
        Update::Valid,
    ] {
        send(case).await;
    }
}

#[tokio::test]
async fn https_branch_update_requires_202_without_redirect_or_retry() {
    for code in [200, 201, 307, 403, 422, 429, 503] {
        send(Update::Response(code)).await;
    }
}

#[tokio::test]
async fn https_async_acknowledgement_is_never_an_ordinary_success() {
    let (dir, _guard) = crate::test_support::protected_directory();
    let mut api = crate::github_http::fixture::serve(&dir, "wrong-status", 4, |_, _, _| {
        (
            hyper::Response::builder().status(202),
            json!({"message":"accepted"}),
        )
    })
    .await;
    for method in [Method::GET, Method::POST, Method::PUT, Method::PATCH] {
        assert!(api.call(method, "user", None).await.is_err());
    }
}
