//! Private update requests must remain distinct from final squash approvals.
use super::*;

const UPDATE: &str = "steward:update:croquete1/r#17";

impl Record {
    pub(super) fn update_request(&mut self, path: &str, data: &Value) -> Value {
        assert_eq!(path, "repos/croquete1/r/pulls/17/update-branch");
        let a = self.merge_app.as_ref().unwrap();
        let ticket = a.db.kg(UPDATE);
        let pr = &self.objects[PULL];
        assert_eq!(ticket["status"], "attempted");
        assert_eq!(ticket["head"], pr["head"]["sha"]);
        assert_eq!(ticket["base"], pr["base"]["sha"]);
        assert_eq!(data, &json!({"expected_head_sha":pr["head"]["sha"]}));
        assert_eq!(ticket["number"], 17);
        assert_eq!(ticket["target"]["pull"]["id"], pr["id"]);
        assert_eq!(ticket["target"]["pull"]["node"], pr["node_id"]);
        assert_eq!(ticket["target"]["pull"]["head_ref"], pr["head"]["ref"]);
        assert_eq!(ticket["target"]["base_ref"], pr["base"]["ref"]);
        if self.lose_merge_response {
            return Value::Null;
        }
        json!({"message":"Updating pull request branch.","url":"https://github.com/repos/croquete1/r/pulls/17"})
    }
}

fn diverged(a: &Ax) -> (Value, Value) {
    let pair = plan(a);
    record(|r| {
        let comparison = r
            .objects
            .iter_mut()
            .find(|(k, _)| k.contains("/compare/"))
            .unwrap()
            .1;
        comparison["status"] = json!("diverged");
        comparison["behind_by"] = json!(1);
        let common = json!("9".repeat(40));
        assert_ne!(comparison["base_commit"]["sha"], common);
        comparison["merge_base_commit"]["sha"] = common;
    });
    pair
}

#[tokio::test]
async fn private_branch_update_rechecks_quota_after_the_durable_reservation() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let pair = diverged(&a);
            a.db.0
                .lock()
                .unwrap()
                .execute_batch(
                    "create trigger suspend_update after insert on kv
            when new.k='steward:update:croquete1/r#17' begin
            insert into actions_quota(slot,resume) values(1,9223372036854775807); end;",
                )
                .unwrap();
            run(&a, &pair).await;
            assert!(
                crate::actions::quota_ready(&a.db).is_err(),
                "error {:?} reads {:?}",
                a.db.kg(ERROR),
                history()
            );
            assert_eq!(a.db.kg(UPDATE)["head"], "c".repeat(40));
            assert_eq!(
                record(|r| r.puts),
                0,
                "private update sent during durable pause"
            );
            assert_ne!(a.db.kg(UPDATE)["status"], "accepted");
            assert!(a.db.kg(ATTEMPT).is_null());
            assert!(a.db.kg(RECEIPT).is_null());
        })
        .await;
}

#[tokio::test]
async fn private_branch_update_only_acknowledges_delivery_until_a_new_head_is_observed() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let pair = diverged(&a);
            run(&a, &pair).await;
            assert_eq!(
                record(|r| r.puts),
                1,
                "error {:?} reads {:?}",
                a.db.kg(ERROR),
                history()
            );
            assert_eq!(a.db.kg(UPDATE)["status"], "accepted");
            assert_eq!(record(|r| (r.cli_puts, r.cli_reads)), (0, 0));
            assert!(a.db.kg(UPDATE).get("observed_head").is_none());
            assert!(a.db.kg(ATTEMPT).is_null());
            assert!(a.db.kg(RECEIPT).is_null());
            run(&a, &pair).await;
            assert_eq!(record(|r| r.puts), 1);
        })
        .await;
}

const ACTIVITY: &str =
    "repos/croquete1/r/activity?ref=refs%2Fheads%2Freview&direction=desc&per_page=100";
const COMMITS: &str = "repos/croquete1/r/pulls/17/commits?per_page=100";

fn advance() -> [String; 2] {
    let mut pr = record(|r| r.objects[PULL].clone());
    let head = "8".repeat(40);
    let old = pr["head"]["sha"].as_str().unwrap().to_owned();
    let base = pr["base"]["sha"].as_str().unwrap().to_owned();
    let commit = record(|r| r.objects[COMMITS][0].clone());
    let mut new = commit.clone();
    new["sha"] = json!(head);
    new["url"] = json!(format!(
        "https://api.github.com/repos/{REPO}/commits/{head}"
    ));
    let first = record(|r| r.objects[ACTIVITY][0].clone());
    object(
        ACTIVITY,
        json!([{"id":96,"actor":pr["user"],"ref":"refs/heads/review","before":old,
        "after":head,"activity_type":"push"},first]),
    );
    pr["head"]["sha"] = json!(head);
    pr["commits"] = json!(2);
    object(PULL, pr);
    object(COMMITS, json!([commit, new]));
    [old.clone(), base].map(|ancestor| {
        let route = format!("repos/{REPO}/compare/{ancestor}...{head}");
        let path = format!("{route}?per_page=100&page=1");
        let commits = if ancestor == old {
            json!([new])
        } else {
            json!([commit, new])
        };
        let count = commits.as_array().unwrap().len();
        object(
            &path,
            json!({"base_commit":{"sha":ancestor},"merge_base_commit":{"sha":ancestor},
            "url":format!("https://api.github.com/{route}"),"commits":commits,"status":"ahead",
            "total_commits":count,"ahead_by":count,"behind_by":0}),
        );
        path
    })
}

async fn pending(a: &Ax) -> Value {
    let pair = diverged(a);
    record(|r| r.lose_merge_response = true);
    run(a, &pair).await;
    assert_eq!(record(|r| (r.puts, r.cli_reads)), (1, 0));
    let ticket = a.db.kg(UPDATE);
    assert_eq!(ticket["v"], 2);
    assert_eq!(ticket["status"], "uncertain");
    history();
    a.db.0
        .lock()
        .unwrap()
        .execute("delete from rp", [])
        .unwrap();
    ticket
}

#[tokio::test]
async fn retired_update_needs_both_immutable_comparisons_and_a_current_owned_pull() {
    use crate::coordination::tests::requests;
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let ticket = pending(&a).await;
            let before = requests(&a);
            let [old, base] = advance();
            for (path, field, value) in [
                (PULL, "/id", json!(12)),
                (PULL, "/node_id", json!("PR_other")),
                (PULL, "/head/repo/node_id", json!("R_other")),
                (ACTIVITY, "/0/actor/id", json!(77)),
                (old.as_str(), "/base_commit/sha", json!("5".repeat(40))),
                (&old, "/commits/0/sha", json!("6".repeat(40))),
                (
                    &old,
                    "/url",
                    json!("https://api.github.com/repos/croquete1/r/compare/a...b"),
                ),
                (&base, "/ahead_by", json!(1)),
                (&base, "/behind_by", json!(1)),
                (&base, "/commits/1/author/id", json!(77)),
                (&base, "/merge_base_commit/sha", json!("0".repeat(40))),
                (&base, "/total_commits", json!(3)),
            ] {
                let original = record(|r| r.objects[path].clone());
                let mut changed = original.clone();
                let slot = changed.pointer_mut(field).unwrap();
                assert_ne!(*slot, value);
                *slot = value;
                object(path, changed);
                retired(&a).await;
                let reads = history();
                assert!(reads.iter().any(|p| p == path), "{field}: {reads:?}");
                assert_eq!(requests(&a), before, "{field}");
                assert_eq!(a.db.kg(UPDATE), ticket);
                object(path, original);
            }
            let mut changed = record(|r| r.objects[PULL].clone());
            changed["id"] = json!(655);
            for at in [3, 4] {
                record(|r| r.substitute = Some((PULL, at, changed.clone())));
                retired(&a).await;
                assert_eq!(history().iter().filter(|s| *s == PULL).count(), at);
                assert_eq!(a.db.kg(UPDATE), ticket);
                assert_eq!(requests(&a) > before, at == 4);
            }
            record(|r| r.substitute = None);
            retired(&a).await;
            let reads = history();
            assert_eq!(
                &reads[reads.len() - 4..],
                &[old, base, PULL.into(), PULL.into()]
            );
            let done = a.db.kg(UPDATE);
            assert_eq!(done["status"], "observed", "{:?}", a.db.kg(ERROR));
            assert_eq!(done["observed_head"], "8".repeat(40));
            assert_eq!(done["nonce"], ticket["nonce"]);
            assert_eq!(done["target"], ticket["target"]);
            assert!(a.db.kg(ERROR).is_null());
            let after = requests(&a);
            retired(&a).await;
            assert!(history().is_empty());
            assert_eq!(requests(&a), after);
            assert!(a.db.kg(RECEIPT).is_null());
        })
        .await;
}

#[tokio::test]
async fn private_update_reconciles_unlisted_attempt_after_an_ignored_delivery_write() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let pair = diverged(&a);
            a.db.0
                .lock()
                .unwrap()
                .execute_batch(
                    "create trigger ignore_update before update on kv
            when new.k='steward:update:croquete1/r#17' begin select raise(ignore); end;",
                )
                .unwrap();
            run(&a, &pair).await;
            let attempt = a.db.kg(UPDATE);
            assert_eq!(attempt["status"], "attempted");
            assert_eq!(a.db.kg(ERROR)["phase"], "merge");
            assert_eq!(record(|r| (r.puts, r.cli_reads)), (1, 0));
            history();
            advance();
            let empty_plan = Default::default();
            let scan = || {
                Box::pin(crate::steward_merge::run(
                    &a,
                    REPO,
                    &[],
                    &[],
                    false,
                    &empty_plan,
                ))
            };
            scan().await;
            assert_eq!(a.db.kg(UPDATE), attempt);
            assert_eq!(a.db.kg(ERROR)["phase"], "reconciliation");
            assert_eq!(history().iter().filter(|s| *s == PULL).count(), 4);
            a.db.0
                .lock()
                .unwrap()
                .execute_batch("drop trigger ignore_update")
                .unwrap();
            scan().await;
            assert_eq!(
                a.db.kg(UPDATE)["status"],
                "observed",
                "{:?}",
                a.db.kg(ERROR)
            );
            assert!(a.db.kg(ERROR).is_null());
            history();
            scan().await;
            assert!(history().is_empty());
            assert_eq!(record(|r| (r.puts, r.cli_reads)), (1, 0));
        })
        .await;
}

#[tokio::test]
async fn retired_update_requires_original_identity_and_intent_before_credentials() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let ticket = pending(&a).await;
            advance();
            let before = record(|r| r.auth_requests);
            for field in [
                "nonce",
                "target",
                "v",
                "number",
                "merge_activation",
                "at",
                "head",
                "base",
                "error",
            ] {
                let mut changed = ticket.clone();
                changed.as_object_mut().unwrap().remove(field).unwrap();
                a.db.ks(UPDATE, &changed);
                retired(&a).await;
                assert_eq!(a.db.kg(UPDATE), changed);
            }
            let mut legacy = ticket.clone();
            let fields = legacy.as_object_mut().unwrap();
            for field in ["nonce", "target", "v", "number"] {
                fields.remove(field);
            }
            a.db.ks(UPDATE, &legacy);
            retired(&a).await;
            assert_eq!(a.db.kg(UPDATE), legacy);
            for (path, value) in [
                ("/target/pull/id", json!(121)),
                ("/target/base_ref", json!("other")),
                ("/target/local", json!(false)),
                ("/number", json!(23)),
                ("/head", json!("1".repeat(40))),
            ] {
                let mut changed = ticket.clone();
                *changed.pointer_mut(path).unwrap() = value;
                a.db.ks(UPDATE, &changed);
                retired(&a).await;
                assert_eq!(a.db.kg(UPDATE), changed);
            }
            a.db.ks(UPDATE, &ticket);
            a.db.0
                .lock()
                .unwrap()
                .execute_batch(
                    "insert into actions_quota(slot,resume) values(1,9223372036854775807)",
                )
                .unwrap();
            retired(&a).await;
            assert_eq!(record(|r| r.auth_requests), before);
            assert!(history().is_empty());
            a.db.0
                .lock()
                .unwrap()
                .execute_batch("delete from actions_quota")
                .unwrap();
            retired(&a).await;
            assert_eq!(a.db.kg(UPDATE)["status"], "observed");
            assert_eq!(record(|r| r.auth_requests), before + 1);
        })
        .await;
}

#[tokio::test]
async fn retired_update_preserves_changed_bytes_and_a_concurrent_diagnostic() {
    use crate::coordination::tests::requests;
    let (a, _guard, remote) = app();
    REMOTE_IO.scope(remote,async{
        let ticket=pending(&a).await;
        advance();
        let before=requests(&a);
        change(&a,PULL,"update kv set v=v || ' ' where k='steward:update:croquete1/r#17'");
        retired(&a).await;
        assert_eq!(history().last().unwrap(),PULL);
        assert_eq!(a.db.one("select v from kv where k=?",pa![UPDATE.to_owned()]).unwrap()["v"],format!("{ticket} "));
        assert_eq!(requests(&a),before);
        change(&a,PULL,r#"update kv set v='{"pr":17,"phase":"reconciliation","reason":"changed"}' where k='steward:merge_error:croquete1/r'"#);
        retired(&a).await;
        assert_eq!(a.db.kg(UPDATE)["status"],"observed");
        assert_eq!(a.db.kg(ERROR)["reason"],"changed");
        history();
        retired(&a).await;
        assert!(history().is_empty());
    }).await;
}

#[tokio::test]
async fn private_update_rechecks_identity_files_protection_and_checks_inside_the_intent() {
    for (path, at, pointer, value) in [
        (PULL, 3, "/id", json!(654)),
        (PR_FILES, 2, "/0/filename", json!("src/other.rs")),
        (BRANCH, 3, "/protected", json!(true)),
        (RUNS, 2, "/check_runs/0/conclusion", json!("failure")),
        (STATUS, 2, "/statuses/0/id", json!(654)),
    ] {
        let (a, _guard, remote) = app();
        REMOTE_IO
            .scope(remote, async {
                let pair = diverged(&a);
                object(RULES, strict_protection());
                let mut changed = record(|r| r.objects[path].clone());
                let slot = changed.pointer_mut(pointer).unwrap();
                assert_ne!(*slot, value);
                *slot = value;
                record(|r| r.substitute = Some((path, at, changed)));
                run(&a, &pair).await;
                let calls = history();
                assert_eq!(calls.iter().any(|p| p == RULES), path == BRANCH);
                assert!(
                    calls.iter().filter(|s| *s == path).count() >= at,
                    "{pointer}: {calls:?}"
                );
                assert!(a.db.kg(UPDATE).is_null(), "{pointer}: {calls:?}");
                assert_eq!(record(|r| (r.puts, r.cli_reads)), (0, 0));
            })
            .await;
    }
}

#[tokio::test]
async fn private_pre_binding_update_can_only_settle_against_its_historical_intent() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let pair = diverged(&a);
            let pr = record(|r| r.objects[PULL].clone());
            let grant = crate::repository::Grant::read(&a.db, REPO, None).unwrap();
            let old = pr["head"]["sha"].as_str().unwrap();
            let base = pr["base"]["sha"].as_str().unwrap();
            let legacy = json!({"head":old,"base":base,"at":crate::db::now(),"status":"attempted"});
            a.db.ks(UPDATE, &legacy);
            advance();
            run(&a, &pair).await;
            assert!(history().is_empty());
            assert_eq!(record(|r| r.auth_requests), 0);
            assert_eq!(a.db.kg(UPDATE), legacy);
            let operation =
                crate::coordination::Operation::pull(&grant, NUMBER, &["update-branch", old, base])
                    .unwrap();
            operation.begin(&a).await.unwrap().unwrap();
            a.db.0
                .lock()
                .unwrap()
                .execute("update rp set on_=0", [])
                .unwrap();
            Box::pin(crate::steward::recover_retired(&a)).await.unwrap();
            assert_eq!(
                a.db.kg(UPDATE)["status"],
                "observed",
                "{:?}",
                a.db.kg(ERROR)
            );
            assert_eq!(a.db.kg(UPDATE)["observed_head"], "8".repeat(40));
            assert!(a.db.kg(ERROR).is_null());
            history();
            Box::pin(crate::steward::recover_retired(&a)).await.unwrap();
            assert!(history().is_empty());
            assert_eq!(record(|r| (r.puts, r.cli_reads)), (0, 0));
        })
        .await;
}
