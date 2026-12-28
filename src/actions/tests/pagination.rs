use super::*;
use crate::github_http::fixture::Script;

fn link(number: usize, relation: &str) -> String {
    format!(
        r#"<https://api.github.com/repositories/2/actions/runs?event=push&status=failure&head_sha={}&branch=main&per_page=50&page={number}>; rel="{relation}""#,
        oid()
    )
}

fn responses(n: i64) -> Vec<(String, Value)> {
    let rows = (1..=n).map(run).collect::<Vec<_>>();
    Fixture::full(&rows)
        .replies
        .into_iter()
        .map(|(path, r)| (path, r.unwrap()))
        .collect()
}

#[tokio::test]
async fn https_inventory_accepts_both_directions_and_never_follows_the_links() {
    let (a, g) = setup();
    let mut script = Script::start(responses(51), |_, path| {
        if path.ends_with("&page=1") {
            Some(format!("{}, {}", link(2, "next"), link(2, "last")))
        } else if path.ends_with("&page=2") {
            Some(format!("{}, {}", link(1, "prev"), link(1, "first")))
        } else {
            None
        }
    })
    .await;
    let scan = ledger::reserve(&a.db, &g, now()).unwrap().unwrap();
    sync(&a, &g, &scan, &mut script.api).await.unwrap();
    script.assert_reads(12);
    assert_eq!(count(&a.db), 51);
    assert_eq!(status(&a.db, "o/r").unwrap()["complete"], true);
}

#[tokio::test]
async fn https_inventory_rejects_contradictory_pages_before_persisting() {
    for (n, at, invalid) in [
        (1, 4, Some(link(2, "next"))),
        (1, 5, Some(link(2, "next"))),
        (51, 4, None),
        (
            51,
            4,
            Some(link(2, "next").replace("repositories/2/", "repositories/9/")),
        ),
        (51, 4, Some(link(3, "next"))),
        (
            51,
            4,
            Some(link(2, "next").replace("branch=main", "branch=other")),
        ),
        (
            51,
            4,
            Some(format!("{}, {}", link(2, "next"), link(3, "last"))),
        ),
        (
            51,
            5,
            Some(format!("{}, {}", link(1, "prev"), link(3, "next"))),
        ),
    ] {
        let (a, g) = setup();
        let mut script = Script::start(responses(n), move |index, path| {
            if index == at {
                invalid.clone()
            } else if n > PAGE as i64 && path.ends_with("&page=1") {
                Some(link(2, "next"))
            } else {
                None
            }
        })
        .await;
        let scan = ledger::reserve(&a.db, &g, now()).unwrap().unwrap();
        let result = sync(&a, &g, &scan, &mut script.api).await;
        assert_eq!(result, Err(Error::Invalid), "count {n} step {at}");
        script.assert_reads(at + 1);
        assert_eq!(count(&a.db), 0);
        assert_eq!(
            a.db.try_n("select observed from actions_cursor", vec![])
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn https_inventory_preserves_last_batch_across_reopen_and_resumes_once() {
    let (dir, _cleanup) = crate::test_support::protected_directory();
    let path = dir.join("office.db");
    let a = app(Db::open(&path).unwrap());
    approve_fixture(&a.db);
    let grant = Grant::read(&a.db, "o/r", None).unwrap();
    let at = now() - POLL_GAP_MS - FAILURE_PAUSE_MS;
    let ticket = ledger::reserve(&a.db, &grant, at).unwrap().unwrap();
    let (observed, first) = inventory(&mut Fixture::full(&[run(1)]), &grant)
        .await
        .unwrap();
    ledger::record(&a.db, &grant, &ticket, &observed, &first, at).unwrap();

    let ticket = ledger::reserve(&a.db, &grant, at + POLL_GAP_MS)
        .unwrap()
        .unwrap();
    let before = status(&a.db, "o/r").unwrap();
    assert_eq!(before["observed"], at);
    assert_eq!(before["failures"], 1);
    assert_eq!(before["complete"], false);
    let mut broken = Script::start(responses(2), |index, _| {
        (index == 5).then(|| link(2, "next"))
    })
    .await;
    // The failed observation is dated in the past so that we can reopen
    // and resume without waiting for a real ten-minute backoff.
    let observed_at = at + POLL_GAP_MS;
    assert_eq!(
        sync_with_clock(&a, &grant, &ticket, &mut broken.api, || observed_at).await,
        Err(Error::Invalid)
    );
    broken.assert_reads(6);
    let mut expired = Script::start(responses(2), |_, _| None).await;
    assert_eq!(
        sync(&a, &grant, &ticket, &mut expired.api).await,
        Err(Error::Revoked)
    );
    expired.assert_reads(0);
    drop(a);

    let a = app(Db::open(&path).unwrap());
    let grant = Grant::read(&a.db, "o/r", None).unwrap();
    assert_eq!(status(&a.db, "o/r").unwrap(), before);
    assert_eq!(count(&a.db), 1);
    let resume = before["not_before"].as_i64().unwrap();
    assert!(ledger::reserve(&a.db, &grant, resume - 1)
        .unwrap()
        .is_none());
    let ticket = ledger::reserve(&a.db, &grant, now()).unwrap().unwrap();
    let mut complete = Script::start(responses(2), |_, _| None).await;
    sync(&a, &grant, &ticket, &mut complete.api).await.unwrap();
    complete.assert_reads(10);
    assert_eq!(count(&a.db), 2);
    let after = status(&a.db, "o/r").unwrap();
    assert_eq!(after["failures"], 2);
    assert_eq!(after["complete"], true);
    assert!(ledger::reserve(&a.db, &grant, now()).unwrap().is_none());
}
