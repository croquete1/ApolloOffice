//! Exercise the real authenticated client against the isolated HTTPS fixture.
use super::*;
use crate::{
    coordination::Operation,
    origin::merge::{Candidate, Scope},
};
use std::sync::{Arc, Mutex};

mod inputs;
mod updates;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Case {
    Valid,
    WrongIntent,
    WrongBase,
    WrongProof,
    MissingTicket,
    Response(u16),
    Revoked,
    QuotaOnConfirmation,
    ChangedTicket,
    DifferentMerge,
    WrongParent,
}

async fn attempt(case: Case) {
    let ((a, g), _) = two_installations();
    let (initial, mut pr) = closure::source(false);
    let scope = Scope {
        number: 7,
        base: "main",
        base_sha: BASE,
        head: TOPIC,
    };
    let tree = "e".repeat(40);
    let before = initial.steps.len();
    let mut steps = initial.steps;
    steps.push_back((
        format!("repos/{REPO}/pulls/7/merge"),
        json!({"merged":true,"sha":OTHER}),
    ));
    pr["state"] = json!("closed");
    pr["merged"] = json!(true);
    pr["merged_at"] = pr["updated_at"].clone();
    pr["closed_at"] = pr["updated_at"].clone();
    pr["merged_by"] = pr["user"].clone();
    pr["merge_commit_sha"] = json!(if case == Case::DifferentMerge {
        PREV
    } else {
        OTHER
    });
    steps.push_back((format!("repos/{REPO}/pulls/7"), pr));
    let parent = if case == Case::WrongParent {
        PREV
    } else {
        BASE
    };
    steps.push_back((
        format!("repos/{REPO}/git/commits/{OTHER}"),
        json!({"sha":OTHER,"tree":{"sha":tree},"parents":[{"sha":parent}]}),
    ));
    let wanted = match case {
        Case::WrongIntent | Case::WrongBase | Case::WrongProof | Case::MissingTicket => before,
        Case::Response(_) | Case::Revoked => before + 1,
        Case::QuotaOnConfirmation | Case::ChangedTicket | Case::DifferentMerge => before + 2,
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
    let api = crate::github_http::fixture::serve(&dir, "squash", 64, move |method, path, data| {
        let mut calls = record.lock().unwrap();
        let index = calls.len();
        calls.push((method, path, data));
        let mut response = hyper::Response::builder().status(200);
        if index == before {
            match case {
                Case::Response(307) => {
                    response = response.status(307).header("location", "/unexpected")
                }
                Case::Response(429) => response = response.status(429).header("retry-after", "90"),
                Case::Response(code) => response = response.status(code),
                Case::Revoked => {
                    app.db
                        .0
                        .lock()
                        .unwrap()
                        .execute("update rp set on_=0", [])
                        .unwrap();
                }
                _ => {}
            }
        } else if index == before + 1 {
            match case {
                Case::ChangedTicket => app.db.ks("merge-ticket", &json!("replaced")),
                Case::QuotaOnConfirmation => {
                    response = response.status(429).header("retry-after", "90")
                }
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
    let target = source.target(Some(&tree)).unwrap();
    let operation = match case {
        Case::WrongIntent => Operation::pull(&g, 7, &["close", "fixture"]),
        Case::WrongBase => Operation::merge(&g, 7, "main", PREV, TOPIC),
        Case::WrongProof => scope.operation(&g, Some(&source.target(None).unwrap())),
        _ => scope.operation(&g, Some(&target)),
    }
    .unwrap();
    let effect = operation.begin(&a).await.unwrap().unwrap();
    crate::coordination::recheck_dispatch(&a, Some(&effect))
        .await
        .unwrap();
    if case != Case::MissingTicket {
        a.db.ks("merge-ticket", &json!("reserved"));
    }
    let result = source
        .squash(&a, scope, &target, &effect, |tx| {
            tx.query_row(
                "select exists(select 1 from kv where k='merge-ticket' and v=?)",
                [json!("reserved").to_string()],
                |r| r.get(0),
            )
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
        matches!(case, Case::Response(429) | Case::QuotaOnConfirmation)
    );
    let calls = log.lock().unwrap();
    assert_eq!(calls.len(), wanted, "{case:?}");
    for (index, (method, path, data)) in calls.iter().enumerate() {
        assert_eq!(path, &expected[index]);
        if index == before {
            assert_eq!(method, &Method::PUT);
            assert_eq!(*data, Some(json!({"merge_method":"squash","sha":TOPIC})));
        } else {
            assert_eq!(method, &Method::GET);
            assert!(data.is_none());
        }
    }
}

#[tokio::test]
async fn https_only_the_reserved_merge_can_send_once_and_rejects_non_success() {
    for case in [
        Case::WrongIntent,
        Case::WrongBase,
        Case::WrongProof,
        Case::MissingTicket,
        Case::Response(201),
        Case::Response(202),
        Case::Response(307),
        Case::Response(405),
        Case::Response(409),
        Case::Response(422),
        Case::Response(429),
        Case::Response(503),
    ] {
        attempt(case).await;
    }
}

#[tokio::test]
async fn https_merge_checks_commit_and_authority_until_confirmation() {
    for case in [
        Case::Revoked,
        Case::QuotaOnConfirmation,
        Case::ChangedTicket,
        Case::DifferentMerge,
        Case::WrongParent,
        Case::Valid,
    ] {
        attempt(case).await;
    }
}
