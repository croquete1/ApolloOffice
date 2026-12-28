//! Exercise the real private Steward with a transport scoped to this future.
use super::*;

mod updates;

const PULL: &str = "repos/croquete1/r/pulls/17";
const ATTEMPT: &str = "steward:merge_attempt:croquete1/r#17";
const RECEIPT: &str = "steward:merged:croquete1/r#17";
const ERROR: &str = "steward:merge_error:croquete1/r";
const SUITES:&str="repos/croquete1/r/commits/cccccccccccccccccccccccccccccccccccccccc/check-suites?per_page=100&page=1";
const RUNS:&str="repos/croquete1/r/commits/cccccccccccccccccccccccccccccccccccccccc/check-runs?per_page=100&page=1";
const STATUS: &str =
    "repos/croquete1/r/commits/cccccccccccccccccccccccccccccccccccccccc/status?per_page=100&page=1";

impl Record {
    pub(in crate::pipe::private_flow) fn integrate(
        &mut self,
        path: &str,
        data: &Value,
        cli: bool,
    ) -> Value {
        self.puts += 1;
        self.cli_puts += usize::from(cli);
        if path.ends_with("/update-branch") {
            return self.update_request(path, data);
        }
        let a = self.merge_app.as_ref().unwrap();
        assert_eq!(path, "repos/croquete1/r/pulls/17/merge");
        let attempt = a.db.kg(ATTEMPT);
        let pr = self.objects.get_mut(PULL).unwrap();
        assert_eq!(attempt["number"], NUMBER);
        assert_eq!(attempt["head"], pr["head"]["sha"]);
        assert_eq!(attempt["base_sha"], pr["base"]["sha"]);
        assert_eq!(attempt["target"]["pull"]["id"], pr["id"]);
        assert_eq!(attempt["target"]["pull"]["node"], pr["node_id"]);
        assert_eq!(attempt["target"]["pull"]["head_ref"], pr["head"]["ref"]);
        assert_eq!(attempt["target"]["proof"]["local"]["tree"], "e".repeat(40));
        assert_eq!(pr["state"], "open");
        assert_eq!(
            data,
            &json!({"merge_method":"squash","sha":attempt["head"]})
        );
        let sha = observe_squash(pr);
        if self.lose_merge_response {
            Value::Null
        } else {
            json!({"merged":true,"sha":sha})
        }
    }
}

fn observe_squash(pr: &mut Value) -> String {
    let sha = "d".repeat(40);
    pr["state"] = json!("closed");
    pr["merged"] = json!(true);
    pr["merge_commit_sha"] = json!(sha);
    pr["merged_at"] = json!("2026-02-01T00:02:00Z");
    pr["closed_at"] = pr["merged_at"].clone();
    pr["updated_at"] = pr["merged_at"].clone();
    pr["merged_by"] = pr["user"].clone();
    sha
}

fn plan(a: &Ax) -> (Value, Value) {
    let [mut pr, ..] = reviews::sample();
    pr["node_id"] = json!("PR_original");
    pr["user"]["type"] = json!("User");
    pr["author_association"] = json!("OWNER");
    pr["created_at"] = json!("2026-02-01T00:00:00Z");
    pr["closed_at"] = Value::Null;
    pr["base"]["repo"]["node_id"] = json!("R_fixture");
    pr["head"]["repo"]["node_id"] = json!("R_fixture");
    pr["comments"] = json!(0);
    pr["review_comments"] = json!(0);
    pr["merged_at"] = Value::Null;
    pr["draft"] = json!(false);
    pr["mergeable"] = json!(true);
    pr["mergeable_state"] = json!("clean");
    pr["changed_files"] = json!(1);
    let head = pr["head"]["sha"].as_str().unwrap();
    let base = pr["base"]["sha"].as_str().unwrap();
    let tree = "e".repeat(40);
    let squash = "d".repeat(40);
    object(
        &format!("repos/{REPO}/git/commits/{squash}"),
        json!({"sha":squash,"tree":{"sha":tree},"parents":[{"sha":base}]}),
    );
    object(PULL, pr.clone());
    let path = "repos/croquete1/r/branches/main";
    let mut branch = REMOTE_IO.with(|remote| remote.borrow().main_branch());
    branch["protected"] = json!(false);
    object(path, branch);
    let files = json!([{"status":"modified","filename":"src/lib.rs","sha":"f".repeat(40)}]);
    object(&format!("{PULL}/files?per_page=100"), files.clone());
    object(&format!("{PULL}/reviews?per_page=100"), json!([]));
    object(&format!("{PULL}/reviews?per_page=1"), json!([]));
    object(&format!("{PULL}/comments?per_page=100"), json!([]));
    object(
        "repos/croquete1/r/issues/17/comments?per_page=100",
        json!([]),
    );
    let url = format!("https://api.github.com/repos/{REPO}");
    object(
        &format!("repos/{REPO}/git/commits/{head}"),
        json!({"sha":head,"url":format!("{url}/git/commits/{head}"),
            "tree":{"sha":tree,"url":format!("{url}/git/trees/{tree}")}}),
    );
    let repo = &pr["base"]["repo"];
    object(
        SUITES,
        json!({"total_count":1,"check_suites":[{
        "id":301,"app":{"id":100},"head_sha":head,"repository":repo,
        "url":format!("{url}/check-suites/301"),"latest_check_runs_count":1,
        "status":"completed","conclusion":"success"}]}),
    );
    object(
        RUNS,
        json!({"total_count":1,"check_runs":[{
        "id":302,"app":{"id":100},"head_sha":head,"check_suite":{"id":301},"name":"test (windows-latest)",
        "url":format!("{url}/check-runs/302"),"status":"completed","conclusion":"success"}]}),
    );
    object(
        STATUS,
        json!({"total_count":1,"sha":head,"repository":repo,
        "url":format!("{url}/commits/{head}/status"),"state":"success","statuses":[
        {"id":303,"context":"build","url":format!("{url}/statuses/{head}"),"state":"success"}]}),
    );
    let members = record(|r| r.objects[&format!("{PULL}/commits?per_page=100")].clone());
    object(
        &format!("repos/{REPO}/compare/{base}...{head}?per_page=100&page=1"),
        json!({"base_commit":{"sha":base},"merge_base_commit":{"sha":base},"behind_by":0,"ahead_by":1,"status":"ahead",
            "total_commits":1,"url":format!("{url}/compare/{base}...{head}"),"commits":members,"files":files}),
    );
    object(
        "threads/17",
        json!({"data":{"viewer":pr["user"],"repository":{
            "id":"R_fixture","fullDatabaseId":"42","nameWithOwner":REPO,"owner":pr["user"],
            "pullRequest":{"id":pr["node_id"],"number":17,"fullDatabaseId":"51","state":"OPEN",
            "headRefOid":head,"baseRefOid":base,"updatedAt":pr["updated_at"],"author":pr["user"],
            "isDraft":false,"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","reviewDecision":null,
            "reviewThreads":{"totalCount":0,"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}
        }}}}),
    );
    record(|r| r.merge_app = Some(a.clone()));
    a.db.run(
        "update rp set auto_merge=1,local_merge=1,ci='cargo test' where full=?",
        pa![REPO.to_string()],
    );
    let policy =
        a.db.one(
            "select merge_activation from rp where full=?",
            pa![REPO.to_string()],
        )
        .unwrap();
    let evidence = json!({
        "merge_activation":policy["merge_activation"],"base":base,"published_sha":head,
        "ci_tree":tree,"publish_tree":tree,"author":"author",
        "ci_evidence":{"exit":0,"command":"cargo test","candidate":head},
        "ci_verified_at":100,"last_review":{"model":"reviewer","t":101,"verdict":{"ok":true}}
    });
    a.db.jnew(
        REPO,
        1,
        "mergecheck",
        "PR",
        "url",
        "done",
        "",
        evidence,
        Some(NUMBER),
        -5.0,
    );
    let mut listed = reviews::view();
    listed["isDraft"] = json!(false);
    listed["mergeStateStatus"] = json!("CLEAN");
    (
        listed,
        json!({"overlaps":[],"possible_duplicates":[],"checks":"ok"}),
    )
}

async fn run(a: &Ax, pair: &(Value, Value)) {
    Box::pin(crate::steward_merge::run(
        a,
        REPO,
        std::slice::from_ref(&pair.0),
        std::slice::from_ref(&pair.1),
        true,
        &Default::default(),
    ))
    .await;
}

#[tokio::test]
async fn private_merge_rechecks_quota_after_the_durable_reservation() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let pair = plan(&a);
            a.db.0
                .lock()
                .unwrap()
                .execute_batch(
                    "create trigger suspend_merge after insert on kv
            when new.k='steward:merge_attempt:croquete1/r#17' begin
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
            assert_eq!(a.db.kg(ATTEMPT)["number"], NUMBER);
            assert_eq!(
                record(|r| r.puts),
                0,
                "private merge sent during durable pause"
            );
            assert!(a.db.kg(RECEIPT).is_null());
            a.db.0
                .lock()
                .unwrap()
                .execute_batch("drop trigger suspend_merge; delete from actions_quota;")
                .unwrap();
            run(&a, &pair).await;
            assert_eq!(record(|r| r.puts), 0);
            assert!(a.db.kg(RECEIPT).is_null());
        })
        .await;
}

#[tokio::test]
async fn private_merge_rechecks_the_local_proof_after_reserving() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let pair = plan(&a);
            a.db.0
                .lock()
                .unwrap()
                .execute_batch(
                    "create trigger lose_proof after insert on kv
            when new.k='steward:merge_attempt:croquete1/r#17' begin
            update jobs set st='drop' where kind='mergecheck'; end;",
                )
                .unwrap();
            run(&a, &pair).await;
            assert_eq!(
                record(|r| r.puts),
                0,
                "private merge sent without its tested candidate"
            );
            assert!(a.db.kg(RECEIPT).is_null());
        })
        .await;
}

#[tokio::test]
async fn private_merge_confirms_one_owned_squash_for_the_tested_head() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let pair = plan(&a);
            run(&a, &pair).await;
            assert_eq!(
                record(|r| r.puts),
                1,
                "error {:?} reads {:?}",
                a.db.kg(ERROR),
                history()
            );
            assert_eq!(a.db.kg(RECEIPT)["merge_sha"], "d".repeat(40));
            assert_eq!(record(|r| r.cli_puts), 0);
            assert_eq!(record(|r| r.cli_reads), 0);
            assert_eq!(a.db.kg(RECEIPT)["nonce"], a.db.kg(ATTEMPT)["nonce"]);
            assert_eq!(a.db.kg(RECEIPT)["target"]["pull"]["node"], "PR_original");
            assert!(a.db.kg(ERROR).is_null());
            run(&a, &pair).await;
            assert_eq!(record(|r| r.puts), 1);
        })
        .await;
}

const FULL: &str = "repos/croquete1/r";
const SQUASH: &str = "repos/croquete1/r/git/commits/dddddddddddddddddddddddddddddddddddddddd";

async fn lose_response(a: &Ax) -> Value {
    let pair = plan(a);
    record(|r| r.lose_merge_response = true);
    run(a, &pair).await;
    assert_eq!(record(|r| (r.puts, r.cli_puts)), (1, 0));
    assert!(a.db.kg(RECEIPT).is_null());
    assert_eq!(a.db.kg(ERROR)["phase"], "merge");
    history();
    a.db.0
        .lock()
        .unwrap()
        .execute("delete from rp", [])
        .unwrap();
    let attempt = a.db.kg(ATTEMPT);
    assert_eq!(attempt["v"], 2);
    attempt
}

async fn retired(a: &Ax) {
    Box::pin(crate::steward::recover_retired(a)).await.unwrap();
    assert_eq!(record(|r| (r.puts, r.cli_puts)), (1, 0));
}

#[tokio::test]
async fn retired_merge_recovers_only_the_original_pull_and_single_parent_squash() {
    use crate::coordination::tests::requests;
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let attempt = lose_response(&a).await;
            let before = requests(&a);
            let pr = record(|r| r.objects[PULL].clone());
            let commit = record(|r| r.objects[SQUASH].clone());
            for (path, field, value) in [
                (PULL, "/id", json!(655)),
                (PULL, "/node_id", json!("PR_other")),
                (PULL, "/head/repo/node_id", json!("R_other")),
                (PULL, "/head/ref", json!("changed")),
                (PULL, "/merged_by/id", json!(123)),
                (PULL, "/head/sha", json!("f".repeat(40))),
                (PULL, "/author_association", json!("CONTRIBUTOR")),
                (SQUASH, "/sha", json!("c".repeat(40))),
                (SQUASH, "/tree/sha", json!("c".repeat(40))),
                (SQUASH, "/parents", json!([])),
                (
                    SQUASH,
                    "/parents",
                    json!([{"sha":attempt["base_sha"]},{"sha":attempt["head"]}]),
                ),
                (SQUASH, "/parents/0/sha", json!("c".repeat(40))),
            ] {
                let original = if path == PULL { &pr } else { &commit };
                let mut altered = original.clone();
                assert_ne!(altered.pointer(field), Some(&value), "{field}");
                *altered.pointer_mut(field).unwrap() = value;
                object(path, altered);
                retired(&a).await;
                let reads = history();
                assert!(
                    reads.starts_with(&["user".into(), FULL.into(), PULL.into()]),
                    "{reads:?}"
                );
                if path == SQUASH {
                    assert_eq!(reads.last().unwrap(), SQUASH);
                }
                assert_eq!(requests(&a), before, "{field}");
                assert!(a.db.kg(RECEIPT).is_null(), "{field}");
                assert_eq!(a.db.kg(ATTEMPT), attempt);
                object(path, original.clone());
            }
            let mut advanced = pr;
            advanced["base"]["sha"] = json!("d".repeat(40));
            object(PULL, advanced);
            retired(&a).await;
            assert_eq!(history(), ["user", FULL, PULL, SQUASH]);
            let done = requests(&a);
            assert!(done > before);
            let receipt = a.db.kg(RECEIPT);
            assert!(a.db.kg(ERROR).is_null());
            assert_eq!(receipt["target"], attempt["target"]);
            assert_eq!(receipt["nonce"], attempt["nonce"]);
            assert_eq!(receipt["base_sha"], attempt["base_sha"]);
            assert_eq!(receipt["merge_sha"], "d".repeat(40));
            retired(&a).await;
            assert!(history().is_empty());
            assert_eq!(requests(&a), done);
        })
        .await;
}

#[tokio::test]
async fn merge_receipt_preserves_ticket_on_storage_failure_and_rechecks_after_reads() {
    use crate::coordination::tests::requests;
    let (a, _guard, remote) = app();
    REMOTE_IO.scope(remote,async {
        let attempt=lose_response(&a).await;
        let before=requests(&a);
        let raw=a.db.one("select v from kv where k=?",pa![ATTEMPT.to_owned()]).unwrap()["v"].as_str().unwrap().to_string();
        change(&a,PULL,"update kv set v=v || ' ' where k='steward:merge_attempt:croquete1/r#17'");
        retired(&a).await;
        assert_eq!(history(),["user",FULL,PULL]);
        assert_eq!(requests(&a),before);
        assert!(a.db.kg(RECEIPT).is_null());
        let current=||a.db.one("select v from kv where k=?",pa![ATTEMPT.to_owned()]).unwrap()["v"].clone();
        assert_eq!(current(),format!("{raw} "));
        record(|r| r.change=None);
        for fault in [
            "delete from kv where k='steward:merge_attempt:croquete1/r#17';",
            "update kv set v=v || ' ' where k='steward:merge_attempt:croquete1/r#17';",
            "update kv set v=json_set(v,'$.nonce','00000000000000000000000000000000') where k=new.k;",
        ]{
            a.db.0.lock().unwrap().execute_batch(&format!("create trigger lost_ticket after insert on kv
              when new.k='steward:merged:croquete1/r#17' begin {fault} end;")).unwrap();
            retired(&a).await;
            assert_eq!(history(),["user",FULL,PULL,SQUASH]);
            assert!(a.db.kg(RECEIPT).is_null());
            assert_eq!(current(),format!("{raw} "));
            a.db.0.lock().unwrap().execute_batch("drop trigger lost_ticket").unwrap();
        }
        assert!(requests(&a)>before);
        retired(&a).await;
        assert_eq!(history(),["user",FULL,PULL,SQUASH]);
        assert_eq!(a.db.kg(RECEIPT)["nonce"],attempt["nonce"]);
        retired(&a).await;
        assert!(history().is_empty());
    }).await;
}

#[tokio::test]
async fn private_merge_rejects_partial_bindings_and_pauses_before_recovery_credentials() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let original = lose_response(&a).await;
            let before = record(|r| r.auth_requests);
            for field in ["v", "target", "nonce"] {
                let mut attempt = original.clone();
                attempt.as_object_mut().unwrap().remove(field);
                a.db.ks(ATTEMPT, &attempt);
                retired(&a).await;
                assert!(a.db.kg(RECEIPT).is_null());
                assert_eq!(a.db.kg(ATTEMPT), attempt);
                assert!(history().is_empty());
            }
            a.db.ks(ATTEMPT, &original);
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
            assert_eq!(record(|r| r.auth_requests), before + 1);
            assert_eq!(history(), ["user", FULL, PULL, SQUASH]);
            assert_eq!(a.db.kg(RECEIPT)["target"], original["target"]);
        })
        .await;
}

#[tokio::test]
async fn retired_merge_rejects_downgrade_and_changed_tree_before_reading_github() {
    let (a, _guard, remote) = app();
    REMOTE_IO.scope(remote,async {
        let original=lose_response(&a).await;
        let before=record(|r| r.auth_requests);
        let mut legacy=original.clone();
        let fields=legacy.as_object_mut().unwrap();
        fields.remove("target");
        fields.remove("v");
        let mut relabelled=original.clone();
        relabelled["target"]["proof"]=json!("protected");
        let mut tree=original.clone();
        tree["target"]["proof"]["local"]["tree"]=json!("f".repeat(40));
        let mut changed=original.clone();
        changed["target"]["pull"]["id"]=json!(52);
        for attempt in [legacy,relabelled,tree,changed] {
            a.db.ks(ATTEMPT,&attempt);
            retired(&a).await;
            assert_eq!(record(|r| r.auth_requests),before);
            assert!(history().is_empty());
            assert!(a.db.kg(RECEIPT).is_null());
            assert_eq!(a.db.kg(ATTEMPT),attempt);
        }
        a.db.ks(ATTEMPT,&original);
        change(&a,PULL,r#"update kv set v='{"pr":17,"phase":"merge_reconciliation","reason":"newer failure"}'
           where k='steward:merge_error:croquete1/r'"#);
        retired(&a).await;
        assert_eq!(history(),["user",FULL,PULL,SQUASH]);
        assert_eq!(a.db.kg(RECEIPT)["target"],original["target"]);
        assert_eq!(a.db.kg(ERROR)["reason"],"newer failure");
    }).await;
}

#[tokio::test]
async fn private_historical_merge_recovers_only_with_its_legacy_shared_intent() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let pair = plan(&a);
            let pr = record(|r| r.objects[PULL].clone());
            let grant = crate::repository::Grant::read(&a.db, REPO, None).unwrap();
            let original = json!({
                "number":NUMBER,"head":pr["head"]["sha"],"base":"main",
                "base_sha":pr["base"]["sha"],"author":pr["user"]["login"],
                "activation":grant.generation(),"at":crate::db::now()
            });
            record(|r| observe_squash(r.objects.get_mut(PULL).unwrap()));
            a.db.ks(ATTEMPT, &original);
            assert!(history().is_empty(), "fixture registered unexpected I/O");
            run(&a, &pair).await;
            assert!(history().is_empty());
            assert_eq!(record(|r| r.auth_requests), 0);
            assert!(a.db.kg(RECEIPT).is_null());
            let operation = crate::coordination::Operation::merge(
                &grant,
                NUMBER,
                "main",
                pr["base"]["sha"].as_str().unwrap(),
                pr["head"]["sha"].as_str().unwrap(),
            )
            .unwrap();
            operation.begin(&a).await.unwrap().unwrap();
            a.db.0
                .lock()
                .unwrap()
                .execute("update rp set on_=0", [])
                .unwrap();
            Box::pin(crate::steward::recover_retired(&a)).await.unwrap();
            assert_eq!(history(), ["user", FULL, PULL, SQUASH]);
            assert_eq!(a.db.kg(ATTEMPT), original);
            assert_eq!(a.db.kg(RECEIPT)["merge_sha"], "d".repeat(40));
            assert!(a.db.kg(ERROR).is_null());
            Box::pin(crate::steward::recover_retired(&a)).await.unwrap();
            assert!(history().is_empty());
            assert_eq!(record(|r| r.puts), 0);
        })
        .await;
}

#[tokio::test]
async fn private_merge_rejects_replaced_pull_with_identical_head_before_reservation() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let pair = plan(&a);
            let mut replacement = record(|r| r.objects[PULL].clone());
            replacement["node_id"] = json!("PR_replaced");
            record(|r| r.substitute = Some((PULL, 3, replacement)));
            run(&a, &pair).await;
            assert!(history().iter().filter(|s| *s == PULL).count() >= 3);
            assert_eq!(record(|r| r.puts), 0);
            assert!(a.db.kg(ATTEMPT).is_null());
            assert!(a.db.kg(RECEIPT).is_null());
        })
        .await;
}

const PR_FILES: &str = "repos/croquete1/r/pulls/17/files?per_page=100";
const REVIEW_SAMPLE: &str = "repos/croquete1/r/pulls/17/reviews?per_page=1";
const PR_REVIEWS: &str = "repos/croquete1/r/pulls/17/reviews?per_page=100";
const BRANCH: &str = "repos/croquete1/r/branches/main";
const RULES: &str = "repos/croquete1/r/branches/main/protection";
const GIT_COMMIT: &str = "repos/croquete1/r/git/commits/cccccccccccccccccccccccccccccccccccccccc";

#[tokio::test]
async fn private_merge_checks_each_final_source_before_reserving() {
    for (path, field, value) in [
        (PR_FILES, "/0/sha", json!("e".repeat(40))),
        (SUITES, "/check_suites/0/repository/id", json!(43)),
        (SUITES, "/check_suites/0/latest_check_runs_count", json!(2)),
        (SUITES, "/check_suites/0/conclusion", json!("cancelled")),
        (RUNS, "/check_runs/0/status", json!("queued")),
        (RUNS, "/check_runs/0/head_sha", json!("a".repeat(40))),
        (RUNS, "/check_runs/0/check_suite/id", json!(99)),
        (
            RUNS,
            "/check_runs/0/url",
            json!("https://api.github.com/repos/croquete1/r/check-runs/99"),
        ),
        (STATUS, "/statuses/0/id", json!(304)),
        (STATUS, "/statuses/0/state", json!("failure")),
        (
            STATUS,
            "/url",
            json!("https://api.github.com/repos/croquete1/r/commits/other/status"),
        ),
        (
            GIT_COMMIT,
            "/tree/url",
            json!("https://api.github.com/repos/croquete1/r/git/trees/other"),
        ),
        ("threads/17", "/data/repository/id", json!("R_other")),
        (
            "threads/17",
            "/data/repository/pullRequest/reviewDecision",
            json!("CHANGES_REQUESTED"),
        ),
        (
            "threads/17",
            "/data/repository/pullRequest/mergeStateStatus",
            json!("BLOCKED"),
        ),
    ] {
        let (a, _guard, remote) = app();
        REMOTE_IO
            .scope(remote, async {
                let pair = plan(&a);
                let mut changed = record(|r| r.objects[path].clone());
                let original = changed.pointer_mut(field).unwrap();
                assert_ne!(*original, value, "{field}");
                *original = value;
                record(|r| r.substitute = Some((path, 2, changed)));
                run(&a, &pair).await;
                let calls = history();
                assert_eq!(
                    calls.iter().filter(|s| *s == path).count(),
                    2,
                    "{field}: {calls:?}"
                );
                assert_eq!(record(|r| (r.puts, r.cli_reads)), (0, 0), "{field}");
                assert!(a.db.kg(ATTEMPT).is_null(), "{field}");
                assert!(a.db.kg(RECEIPT).is_null(), "{field}");
                assert_eq!(a.db.kg(ERROR)["phase"], "merge", "{field}");
            })
            .await;
    }
}

fn empty_checks() {
    object(SUITES, json!({"total_count":0,"check_suites":[]}));
    object(RUNS, json!({"total_count":0,"check_runs":[]}));
}

#[tokio::test]
async fn private_merge_allows_consistent_empty_feeds_only_with_local_proof() {
    for disappear in [false, true] {
        let (a, _guard, remote) = app();
        REMOTE_IO
            .scope(remote, async {
                let pair = plan(&a);
                let mut status = record(|r| r.objects[STATUS].clone());
                status["total_count"] = json!(0);
                status["state"] = json!("pending");
                status["statuses"] = json!([]);
                empty_checks();
                if disappear {
                    record(|r| r.substitute = Some((STATUS, 2, status)));
                } else {
                    object(STATUS, status);
                }
                run(&a, &pair).await;
                assert_eq!(history().iter().filter(|s| *s == STATUS).count(), 2);
                assert_eq!(
                    record(|r| (r.puts, r.cli_reads)),
                    (usize::from(!disappear), 0)
                );
                assert_eq!(a.db.kg(ATTEMPT).is_null(), disappear);
                assert_eq!(a.db.kg(RECEIPT).is_null(), disappear);
            })
            .await;
    }
}

#[tokio::test]
async fn private_merge_stops_on_a_pending_filtered_or_external_review() {
    for kind in ["pending", "filtered", "external", "owner"] {
        let (a, _guard, remote) = app();
        REMOTE_IO
            .scope(remote, async {
                let pair = plan(&a);
                let pr = record(|r| r.objects[PULL].clone());
                let mut review = json!({"id":33,"node_id":"PRR_33","state":"COMMENTED",
                "user":pr["user"],"author_association":"OWNER","commit_id":pr["head"]["sha"],
                "submitted_at":pr["updated_at"],"body":"Review","pull_request_url":pr["url"]});
                match kind {
                    "pending" => {
                        review["state"] = json!("PENDING");
                        review["submitted_at"] = Value::Null;
                    }
                    "filtered" => review["body"] = json!("<!-- apollo-office-reply:sample -->"),
                    "external" => review["user"]["id"] = json!(49),
                    "owner" => {}
                    _ => unreachable!(),
                }
                object(REVIEW_SAMPLE, json!([review]));
                object(PR_REVIEWS, json!([review]));
                run(&a, &pair).await;
                let calls = history();
                assert!(calls.iter().any(|p| p == REVIEW_SAMPLE));
                assert_eq!(calls.iter().any(|p| p == PR_REVIEWS), kind != "external");
                assert_eq!(
                    record(|r| (r.puts, r.cli_reads)),
                    (usize::from(kind == "owner"), 0),
                    "{kind}"
                );
                assert_eq!(a.db.kg(ATTEMPT).is_null(), kind != "owner");
            })
            .await;
    }
}

fn strict_protection() -> Value {
    let url = format!("https://api.github.com/{RULES}");
    json!({"url":url,"required_status_checks":{
        "url":format!("{url}/required_status_checks"),"strict":true,
        "contexts":["test (windows-latest)"],"checks":[{"context":"test (windows-latest)","app_id":100}]
    }})
}

#[tokio::test]
async fn private_merge_does_not_replace_protection_with_local_permission() {
    for condition in ["missing", "wrong-branch", "not-strict", "owner-only"] {
        let (a, _guard, remote) = app();
        REMOTE_IO
            .scope(remote, async {
                let mut pair = plan(&a);
                pair.0["reviewDecision"] = json!("APPROVED");
                pair.1["state"] = json!("revisao_final_necessaria");
                record(|r| {
                    r.objects.get_mut(BRANCH).unwrap()["protected"] = json!(true);
                    r.objects.get_mut("threads/17").unwrap()["data"]["repository"]["pullRequest"]
                        ["reviewDecision"] = json!("APPROVED");
                });
                let mut rules = strict_protection();
                match condition {
                    "missing" => rules = Value::Null,
                    "wrong-branch" => {
                        rules["url"] = json!(
                            "https://api.github.com/repos/croquete1/r/branches/dev/protection"
                        )
                    }
                    "not-strict" => rules["required_status_checks"]["strict"] = json!(false),
                    "owner-only" => {}
                    _ => unreachable!(),
                }
                object(RULES, rules);
                run(&a, &pair).await;
                let calls = history();
                assert!(calls.iter().any(|p| p == RULES));
                assert_eq!(
                    calls.iter().any(|p| p == "threads/17"),
                    condition == "owner-only",
                    "{condition}: {calls:?}"
                );
                assert_eq!(record(|r| (r.puts, r.cli_reads)), (0, 0));
                assert!(a.db.kg(ATTEMPT).is_null());
            })
            .await;
    }
}

#[tokio::test]
async fn private_merge_rejects_resolved_threads_from_another_pull_on_final_read() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let pair = plan(&a);
            let mut reply = record(|r| r.objects["threads/17"].clone());
            let id = &mut reply["data"]["repository"]["pullRequest"]["id"];
            assert_eq!(*id, "PR_original");
            *id = json!("PR_replaced");
            record(|r| r.substitute = Some(("threads/17", 2, reply)));
            run(&a, &pair).await;
            assert_eq!(history().iter().filter(|s| *s == "threads/17").count(), 2);
            assert_eq!(record(|r| r.puts), 0);
            assert!(a.db.kg(ATTEMPT).is_null());
            assert!(a.db.kg(RECEIPT).is_null());
        })
        .await;
}
