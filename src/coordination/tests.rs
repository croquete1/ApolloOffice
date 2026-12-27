use super::*;
use reqwest::Method;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::sync::Barrier;

mod dispatch;
mod pair;
mod policy;

pub(crate) use dispatch::{
    assert_moved_without_writes, assert_not_sent, conflict_after_intent, move_after_intent,
};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[derive(Default)]
struct Git {
    branches: BTreeMap<String, String>,
    objects: BTreeMap<String, Value>,
    attempted: usize,
    applied: usize,
    writes: usize,
    public: bool,
    wrong_owner: bool,
    wrong_repository: bool,
    collaborators: Option<Value>,
    collaborator_reads: usize,
    revoke_on_read: Option<usize>,
    lost_response: bool,
    fail_lookup: bool,
    corrupt_parent: bool,
    fail_read_after_write: bool,
    interruption: dispatch::Interruption,
    quota: Option<i64>,
    requests: usize,
    next_read: Option<(Db, &'static str)>,
}
#[derive(Clone, Default)]
pub(super) struct Fixture {
    state: Arc<Mutex<Git>>,
    barrier: Option<Arc<Barrier>>,
}

fn reference(branch: &str, sha: &str) -> Value {
    json!({"ref":format!("refs/heads/{branch}"),
        "url":format!("https://api.github.com/repos/{CONTROL}/git/refs/heads/{branch}"),
        "object":{"type":"commit","sha":sha,"url":format!("https://api.github.com/repos/{CONTROL}/git/commits/{sha}")}})
}

impl Api for Fixture {
    async fn request(
        &mut self,
        method: Method,
        path: &str,
        data: Option<Value>,
        page: Page,
    ) -> Result<Value> {
        assert_eq!(page, Page::Complete);
        {
            let mut state = self.state.lock().unwrap();
            state.requests += 1;
            if let Some((db, sql)) = state.next_read.take() {
                assert_eq!(method, Method::GET);
                db.0.lock().unwrap().execute_batch(sql).unwrap();
            }
            if let Some(until) = state.quota {
                return Err(Error::Quota(until));
            }
        }
        if path == "user" {
            return Ok(json!({"id":OWNER,"login":"croquete1"}));
        }
        let route = path.strip_prefix(&format!("repos/{CONTROL}")).unwrap();
        if let Some(name) = route.strip_prefix("/git/ref/heads/") {
            assert_eq!(method, Method::GET);
            if name == "main" {
                return Ok(reference("main", ROOT));
            }
            let current = {
                let mut state = self.state.lock().unwrap();
                if state.fail_lookup {
                    return Err(Error::Unavailable);
                }
                state.read_tip(name)
            };
            if let Some(barrier) = self.barrier.take() {
                barrier.wait().await;
            }
            return current
                .map(|sha| reference(name, &sha))
                .ok_or(Error::Missing);
        }
        let mut state = self.state.lock().unwrap();
        if method == Method::GET {
            if route.is_empty() {
                return Ok(
                    json!({"id":if state.wrong_repository{7}else{crate::gh::COORDINATION_REPOSITORY_ID},
                    "full_name":CONTROL,"owner":{"id":if state.wrong_owner{5}else{OWNER},"login":"croquete1"},
                    "private":!state.public,"visibility":"private","fork":false,"permissions":{"push":true},
                    "default_branch":"main","disabled":false,"archived":false}),
                );
            }
            if route == "/collaborators" {
                assert!(data.is_none());
                state.collaborator_reads += 1;
                if state.revoke_on_read == Some(state.collaborator_reads) {
                    return Ok(json!([]));
                }
                return Ok(state
                    .collaborators
                    .clone()
                    .unwrap_or_else(policy::owner_only));
            }
            let sha = route.strip_prefix("/git/commits/").unwrap();
            return state.objects.get(sha).cloned().ok_or(Error::Missing);
        }
        state.writes += 1;
        let v = data.unwrap();
        if route == "/git/commits" {
            assert_eq!(method, Method::POST);
            assert_eq!(v["tree"], TREE);
            assert_eq!(v["parents"].as_array().unwrap().len(), 1);
            let record: Record = serde_json::from_str(v["message"].as_str().unwrap()).unwrap();
            assert_eq!(record.message().unwrap(), v["message"]);
            let sha = format!("{:040x}", state.objects.len() + 1);
            let parent = if state.corrupt_parent {
                "d".repeat(40)
            } else {
                v["parents"][0].as_str().unwrap().to_owned()
            };
            let row = json!({"sha":sha,"url":format!("https://api.github.com/repos/{CONTROL}/git/commits/{sha}"),
                "tree":{"sha":TREE,"url":format!("https://api.github.com/repos/{CONTROL}/git/trees/{TREE}")},
                "parents":[{"sha":parent,"url":format!("https://api.github.com/repos/{CONTROL}/git/commits/{parent}")}],
                "message":v["message"]});
            state.objects.insert(sha, row.clone());
            return Ok(row);
        }
        state.attempted += 1;
        let sha = v["sha"].as_str().unwrap();
        let name = if method == Method::POST {
            assert_eq!(route, "/git/refs");
            let name = v["ref"]
                .as_str()
                .unwrap()
                .strip_prefix("refs/heads/")
                .unwrap();
            if state.branches.contains_key(name) {
                return Err(Error::Conflict);
            }
            name
        } else {
            assert_eq!(method, Method::PATCH);
            assert_eq!(v["force"], false);
            let name = route.strip_prefix("/git/refs/heads/").unwrap();
            if state.branches[name] != state.objects[sha]["parents"][0]["sha"] {
                return Err(Error::Conflict);
            }
            name
        };
        state.branches.insert(name.into(), sha.into());
        state.applied += 1;
        if state.fail_read_after_write {
            state.fail_lookup = true;
        }
        if state.lost_response {
            return Err(Error::Unavailable);
        }
        Ok(reference(name, sha))
    }
}

fn install(db: Db, id: &str) -> (Db, Grant) {
    ledger::bind(&db, Some(id)).unwrap();
    db.run("insert into rp(full,on_) values('croquete1/r',1)", vec![]);
    db.run("insert into repository_bindings(full,owner_id,repository_id,approved) values('croquete1/r',16768315,42,1)",vec![]);
    let grant = Grant::read(&db, "croquete1/r", None).unwrap();
    (db, grant)
}

#[tokio::test]
async fn only_one_winner_even_when_both_read_absent_and_the_other_machine_can_work() {
    let (a, ga) = install(Db::mem(), A);
    let (b, gb) = install(Db::mem(), B);
    let task = Task::actions(&ga, 1, 1).unwrap();
    let mut left = Fixture {
        barrier: Some(Arc::new(Barrier::new(2))),
        ..Default::default()
    };
    let mut right = left.clone();
    let (first, second) = tokio::join!(
        acquire(&mut left, &a, &ga, &task, A),
        acquire(&mut right, &b, &gb, &task, B)
    );
    assert_ne!(first.is_ok(), second.is_ok());
    {
        let git = left.state.lock().unwrap();
        assert_eq!((git.attempted, git.applied), (2, 1));
    }
    assert_eq!(
        acquire(&mut left, &a, &ga, &task, A).await.is_ok(),
        first.is_ok()
    );
    assert_eq!(
        acquire(&mut right, &b, &gb, &task, B).await.is_ok(),
        second.is_ok()
    );
    let one = Task::actions(&ga, 2, 1).unwrap();
    let two = Task::actions(&gb, 1, 2).unwrap();
    let (first, second) = tokio::join!(
        acquire(&mut left, &a, &ga, &one, A),
        acquire(&mut right, &b, &gb, &two, B)
    );
    assert!(first.is_ok() && second.is_ok());
    let git = left.state.lock().unwrap();
    assert_eq!((git.attempted, git.applied, git.branches.len()), (4, 3, 3));
}

#[tokio::test]
async fn lost_write_reconciles_without_replay_and_an_old_database_cannot_resume() {
    let dir = std::env::temp_dir().join(format!("apollo-coord-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&dir).unwrap();
    let _clean = crate::test_support::TempDirGuard::new(dir.clone());
    let path = dir.join("state.db");
    let (db, g) = install(Db::open(&path).unwrap(), A);
    let task = Task::pull(&g, 8).unwrap();
    let mut api = Fixture::default();
    {
        let mut host = api.state.lock().unwrap();
        host.lost_response = true;
        host.fail_read_after_write = true;
    }
    assert!(acquire(&mut api, &db, &g, &task, A).await.is_err());
    drop(db);
    let db = Db::open(&path).unwrap();
    assert_eq!(ledger::bind(&db, None), Err(Error::Revoked));
    assert_eq!(ledger::bind(&db, Some(B)), Err(Error::Revoked));
    ledger::bind(&db, Some(A)).unwrap();
    {
        let mut host = api.state.lock().unwrap();
        host.fail_lookup = false;
        host.fail_read_after_write = false;
    }
    let previous = acquire(&mut api, &db, &g, &task, A).await.unwrap();
    assert_eq!(api.state.lock().unwrap().attempted, 1);
    let op = digest(&["provider", "approved-operation"]);
    let intent = previous.next(Phase::Intent, &op).unwrap();
    let live = remote::publish(&mut api, &db, &g, Some(&previous), intent, true)
        .await
        .unwrap();
    assert_eq!(
        acquire(&mut api, &db, &g, &task, A).await,
        Err(Error::Conflict)
    );
    let stale = previous.raw().unwrap();
    let (old, old_grant) = install(Db::mem(), A);
    old.0
        .lock()
        .unwrap()
        .execute(
            "insert into coordination_state values(?,?)",
            rusqlite::params![task.0, stale],
        )
        .unwrap();
    assert!(acquire(&mut api, &old, &old_grant, &task, A).await.is_err());
    assert!(live.next(Phase::Confirmed, &digest(&["other"])).is_err());
    let settled = live.next(Phase::Confirmed, &op).unwrap();
    let done = remote::publish(&mut api, &db, &g, Some(&live), settled, false)
        .await
        .unwrap();
    assert_eq!(acquire(&mut api, &db, &g, &task, A).await.unwrap(), done);
    assert_eq!(api.state.lock().unwrap().attempted, 3);
}

#[tokio::test]
async fn unverified_repository_storage_and_parent_never_permit_a_ref_write() {
    for case in [
        "public",
        "owner",
        "id",
        "network",
        "ignored",
        "payload",
        "parent",
        "lost-receipt",
        "revoked",
    ] {
        let (db, g) = install(Db::mem(), A);
        let mut api = Fixture::default();
        let task = Task::pull(&g, 8).unwrap();
        {
            let mut git = api.state.lock().unwrap();
            match case {
                "public"=>git.public=true,
                "owner"=>git.wrong_owner=true,
                "id"=>git.wrong_repository=true,
                "network"=>git.fail_lookup=true,
                "parent"=>git.corrupt_parent=true,
                "ignored"=>db.0.lock().unwrap().execute_batch("create trigger fault before insert on coordination_state begin select raise(ignore); end").unwrap(),
                "payload"=>db.0.lock().unwrap().execute_batch("create trigger fault after insert on coordination_state begin update coordination_state set receipt='{}'; end").unwrap(),
                "lost-receipt"=>db.0.lock().unwrap().execute_batch("create trigger fault before update on coordination_state begin select raise(ignore); end").unwrap(),
                "revoked"=>db.0.lock().unwrap().execute_batch("create trigger fault after insert on coordination_state begin update rp set on_=0; end").unwrap(),
                _=>unreachable!(),
            }
        }
        assert!(
            acquire(&mut api, &db, &g, &task, A).await.is_err(),
            "{case}"
        );
        let git = api.state.lock().unwrap();
        assert_eq!(git.attempted, 0, "{case}");
        assert_eq!(
            git.writes,
            usize::from(matches!(case, "parent" | "lost-receipt")),
            "{case}"
        );
    }
}

#[tokio::test]
async fn confirmed_effect_remains_unique_across_new_operations_and_revocation() {
    let (a, g) = install(Db::mem(), A);
    let (b, g2) = install(Db::mem(), B);
    let mut api = Fixture::default();
    let push = Operation::branch(&g, "office/one", &["push", "first"]).unwrap();
    let conflict = Operation::branch(&g2, "office/one", &["push", "second"]).unwrap();
    let create = Operation::branch(&g, "office/one", &["create", "first"]).unwrap();
    let _effect = push.reserve(&mut api, &a, A).await.unwrap();
    assert!(conflict.reserve(&mut api, &b, B).await.is_err());
    assert!(create.complete(&mut api, &a, A).await.is_err());
    assert!(create.reserve(&mut api, &a, A).await.is_err());
    assert!(push.complete(&mut api, &a, B).await.is_err());
    assert_eq!(api.state.lock().unwrap().applied, 2);
    push.complete(&mut api, &a, A).await.unwrap();
    push.complete(&mut api, &a, A).await.unwrap();
    assert!(push.reserve(&mut api, &a, A).await.is_err());
    assert_eq!(api.state.lock().unwrap().applied, 3);
    let _effect = create.reserve(&mut api, &a, A).await.unwrap();
    create.complete(&mut api, &a, A).await.unwrap();
    assert!(push.reserve(&mut api, &a, A).await.is_err());
    assert_eq!(api.state.lock().unwrap().applied, 5);
    let reply = Operation::pull(&g, 10, &["watcher", "reply"]).unwrap();
    let _effect = reply.reserve(&mut api, &a, A).await.unwrap();
    a.run("update rp set on_=0", vec![]);
    let retired = Grant::for_receipt(&a, &g.full).unwrap();
    assert!(!retired.current(&a, None));
    let observed = Operation::pull(&retired, 10, &["watcher", "reply"]).unwrap();
    observed.complete(&mut api, &a, A).await.unwrap();
    assert!(reply.reserve(&mut api, &a, A).await.is_err());
    assert!(observed.reserve(&mut api, &a, A).await.is_err());
    assert_eq!(api.state.lock().unwrap().applied, 8);
}

#[tokio::test]
async fn confirmed_remote_effect_needs_exact_local_readback_before_success() {
    for fault in [
        "select raise(ignore)",
        "select raise(abort,'disk')",
        "update coordination_completed set receipt='{}' where operation=new.operation",
    ] {
        let (db, g) = install(Db::mem(), A);
        let mut api = Fixture::default();
        let reply = Operation::pull(&g, 2, &["reply", "once"]).unwrap();
        let subsequent = Operation::pull(&g, 2, &["reply", "two"]).unwrap();
        let _held = reply.reserve(&mut api, &db, A).await.unwrap();
        let when = if fault.starts_with("update") {
            "after"
        } else {
            "before"
        };
        db.0.lock().unwrap().execute_batch(&format!("create trigger break_receipt {when} insert on coordination_completed begin {fault}; end;")).unwrap();
        assert!(reply.complete(&mut api, &db, A).await.is_err());
        assert!(subsequent.reserve(&mut api, &db, A).await.is_err());
        assert_eq!(api.state.lock().unwrap().applied, 3);
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger break_receipt")
            .unwrap();
        reply.complete(&mut api, &db, A).await.unwrap();
        assert!(reply.reserve(&mut api, &db, A).await.is_err());
        assert_eq!(api.state.lock().unwrap().applied, 3);
        let _next = subsequent.reserve(&mut api, &db, A).await.unwrap();
        assert_eq!(api.state.lock().unwrap().applied, 4);
    }
}

#[tokio::test]
async fn lost_completion_reconciles_after_lookup_recovers_without_repetition() {
    let (db, g) = install(Db::mem(), A);
    let mut api = Fixture::default();
    let op = Operation::pull(&g, 2, &["merge", "once"]).unwrap();
    let _held = op.reserve(&mut api, &db, A).await.unwrap();
    api.state.lock().unwrap().fail_read_after_write = true;
    assert!(op.complete(&mut api, &db, A).await.is_err());
    assert!(op.reserve(&mut api, &db, A).await.is_err());
    assert_eq!(api.state.lock().unwrap().attempted, 3);
    api.state.lock().unwrap().fail_lookup = false;
    op.complete(&mut api, &db, A).await.unwrap();
    assert_eq!(api.state.lock().unwrap().attempted, 3);
}

pub(crate) fn two_installations() -> ((crate::app::Ax, Grant), (crate::app::Ax, Grant)) {
    let remote = Fixture::default();
    (endpoint(&remote, A), endpoint(&remote, B))
}

fn endpoint(api: &Fixture, id: &str) -> (crate::app::Ax, Grant) {
    let (db, g) = install(Db::mem(), id);
    (application(db, api, id), g)
}

pub(crate) fn file_endpoint(path: &std::path::Path, reopen: bool) -> crate::app::Ax {
    assert_eq!(path.try_exists().unwrap(), reopen);
    let db = Db::open(path).unwrap();
    let db = if reopen {
        assert_eq!(
            ledger::observed_identity(&db.0.lock().unwrap())
                .unwrap()
                .as_deref(),
            Some(A)
        );
        ledger::bind(&db, Some(A)).unwrap();
        db
    } else {
        install(db, A).0
    };
    application(db, &Fixture::default(), A)
}

fn fixture(a: &crate::app::Ax) -> &Fixture {
    let Backend::Fixture(api) = &a.coordinator.as_ref().unwrap().api else {
        panic!("expected a local coordination fixture")
    };
    api
}

pub(crate) fn change_during_next_read(a: &crate::app::Ax, sql: &'static str) {
    fixture(a).state.lock().unwrap().next_read = Some((a.db.clone(), sql));
}

pub(crate) fn requests(a: &crate::app::Ax) -> usize {
    fixture(a).state.lock().unwrap().requests
}

pub(crate) fn assert_offline(a: &crate::app::Ax) {
    assert_eq!(requests(a), 0);
}

fn application(db: Db, api: &Fixture, id: &str) -> crate::app::Ax {
    let mut a = crate::app::App::new(db, std::path::PathBuf::new(), 1, "fixture".into());
    a.coordinator = Some(Coordinator {
        instance: id.into(),
        api: Backend::Fixture(api.clone()),
    });
    a.actions_poll = true;
    let a = Arc::new(a);
    a.lv.lock().unwrap().o.man = false;
    a
}

#[tokio::test]
async fn push_receipt_must_be_an_exact_ancestor_through_only_unsent_creation_attempts() {
    let api = Fixture::default();
    let (a, g) = endpoint(&api, A);
    let push = Operation::branch(&g, "fix/one", &["push", "one"]).unwrap();
    let create = Operation::branch(&g, "fix/one", &["create", "one"]).unwrap();
    let other = Operation::branch(&g, "fix/one", &["create", "two"]).unwrap();
    let effect = push.begin(&a).await.unwrap().unwrap();
    let task = effect.entry.record.task.clone();
    push.observed_push(&a, &create).await.unwrap();
    let read = || {
        ledger::load(&a.db.0.lock().unwrap(), &task)
            .unwrap()
            .unwrap()
    };
    let original = read();
    let mut intermediate = String::new();
    for i in 0..2 {
        let held = create.begin(&a).await.unwrap();
        if i == 0 {
            intermediate = read().sha.unwrap();
        }
        assert!(push.observed_push(&a, &create).await.is_err());
        finish(&a, held, false).await.unwrap();
        push.observed_push(&a, &create).await.unwrap();
    }
    let latest = read();
    assert_eq!(latest.record.seq, original.record.seq + 4);
    let writes = api.state.lock().unwrap().writes;
    assert!(push.observed_push(&a, &other).await.is_err());
    assert!(other.observed_push(&a, &create).await.is_err());
    assert!(push.observed(&a).await.is_err());
    let old = api.state.lock().unwrap().objects[&intermediate].clone();
    for (field, wrong) in [
        ("sha", json!("a".repeat(40))),
        ("parents", json!([])),
        ("message", json!(original.record.message().unwrap())),
        ("tree", json!({"sha":TREE})),
        ("url", json!("unrelated")),
    ] {
        let mut changed = old.clone();
        changed[field] = wrong;
        api.state
            .lock()
            .unwrap()
            .objects
            .insert(intermediate.clone(), changed);
        assert!(push.observed_push(&a, &create).await.is_err(), "{field}");
    }
    api.state.lock().unwrap().objects.insert(intermediate, old);
    let branch = format!("apollo/v1/{task}");
    api.state
        .lock()
        .unwrap()
        .branches
        .insert(branch.clone(), original.sha.clone().unwrap());
    assert!(push.observed_push(&a, &create).await.is_err());
    api.state
        .lock()
        .unwrap()
        .branches
        .insert(branch, latest.sha.clone().unwrap());
    let receipt = original.raw().unwrap();
    for value in [
        "{}".to_owned(),
        latest.raw().unwrap(),
        format!("{receipt} "),
    ] {
        a.db.0
            .lock()
            .unwrap()
            .execute("update coordination_completed set receipt=?", [value])
            .unwrap();
        assert!(push.observed_push(&a, &create).await.is_err());
    }
    a.db.0
        .lock()
        .unwrap()
        .execute("update coordination_completed set receipt=?", [receipt])
        .unwrap();
    assert_eq!(read(), latest);
    push.observed_push(&a, &create).await.unwrap();
    assert_eq!(api.state.lock().unwrap().writes, writes);
    assert!(push.begin(&a).await.is_err());
    create.begin(&a).await.unwrap().unwrap();
    create.observed(&a).await.unwrap();
    assert!(push.observed_push(&a, &create).await.is_err());
    assert!(create.begin(&a).await.is_err());
}

#[tokio::test]
async fn shared_dispatch_gate_checks_owner_before_work_and_fences_one_base_revision() {
    let api = Fixture::default();
    let (left, g) = endpoint(&api, A);
    let (right, h) = endpoint(&api, B);
    assert_eq!(claim_issue(&left, &g.full, 1).await, Ok(true));
    assert_eq!(claim_issue(&right, &h.full, 1).await, Ok(false));
    assert_eq!(claim_issue(&right, &h.full, 2).await, Ok(true));
    ensure_pull(&left, &g, 7, Some("fix/one")).await.unwrap();
    assert!(ensure_pull(&right, &h, 7, None).await.is_err());
    assert!(ensure_pull(&right, &h, 8, Some("fix/one")).await.is_err());
    ensure_pull(&right, &h, 8, Some("fix/two")).await.unwrap();
    let (base, head, other) = ("a".repeat(40), "b".repeat(40), "d".repeat(40));
    let one = Operation::merge(&g, 7, "main", &base, &head).unwrap();
    let two = Operation::merge(&h, 8, "main", &base, &other).unwrap();
    let mut dispatched = 0;
    assert_eq!(
        one.admit(&left, async { Ok(true) }, |_| Ok(None::<u32>))
            .await,
        Ok(None)
    );
    let accepted = one
        .admit(&left, async { Ok(true) }, |_| Ok(Some(7)))
        .await
        .unwrap();
    if accepted == Some(7) {
        dispatched += 1;
    }
    let mut checks = 0;
    let denied = two
        .admit(
            &right,
            async {
                checks += 1;
                Ok(true)
            },
            |_| Ok(Some(8)),
        )
        .await;
    assert!(denied.is_err());
    assert_eq!((dispatched, checks), (1, 0));
    one.observed(&left).await.unwrap();
    assert!(one
        .admit(&left, async { Ok(true) }, |_| Ok(Some(7)))
        .await
        .is_err());
    let after = Operation::merge(&h, 8, "main", &"e".repeat(40), &other).unwrap();
    assert_eq!(
        after
            .admit(&right, async { Ok(true) }, |_| Ok(Some(8)))
            .await,
        Ok(Some(8))
    );
    after.observed(&right).await.unwrap();
}

#[tokio::test]
async fn quota_stops_coordination_and_actions_without_another_request() {
    let api = Fixture::default();
    let (a, g) = endpoint(&api, A);
    let until = crate::db::now() + 3_600_000;
    api.state.lock().unwrap().quota = Some(until);
    assert_eq!(claim_issue(&a, &g.full, 1).await, Err(Error::Quota(until)));
    api.state.lock().unwrap().quota = None;
    assert_eq!(claim_issue(&a, &g.full, 2).await, Err(Error::Quota(until)));
    assert_eq!(crate::actions::quota_ready(&a.db), Err(Error::Quota(until)));
    assert_eq!(api.state.lock().unwrap().requests, 1);
    a.db.run("update actions_quota set resume=1", vec![]);
    assert_eq!(claim_issue(&a, &g.full, 2).await, Ok(true));
}

#[tokio::test]
async fn release_unsent_work_and_stop_on_revocation_during_shared_preparation() {
    let api = Fixture::default();
    let (a, g) = endpoint(&api, A);
    let op = Operation::pull(&g, 4, &["watcher", "one"]).unwrap();
    let result = op
        .admit(
            &a,
            async {
                a.db.run("update rp set on_=0", vec![]);
                Ok(true)
            },
            |_| Ok(Some(1)),
        )
        .await;
    assert!(result.is_err());
    let row = ledger::load(&a.db.0.lock().unwrap(), &Task::pull(&g, 4).unwrap().0)
        .unwrap()
        .unwrap();
    assert_eq!(
        (row.stage, row.record.phase),
        (Stage::Confirmed, Phase::NotSent)
    );
    assert!(op.observed(&a).await.is_err());
    assert_eq!(api.state.lock().unwrap().applied, 3);
}

#[test]
fn private_binding_and_revocation_commit_together() {
    use crate::session::Audience;
    let db = Db::mem();
    let code = Audience::Local.issue_code(&db).unwrap();
    let legacy = Audience::Local.redeem(&db, &code).unwrap().unwrap();
    let pending = Audience::Local.issue_code(&db).unwrap();
    db.0.lock()
        .unwrap()
        .execute_batch(
            "create trigger ignore_logout before delete on ses begin select raise(ignore); end;",
        )
        .unwrap();
    assert!(ledger::bind(&db, Some(A)).is_err());
    assert_eq!(
        db.n("select count(*) from private_installation", crate::pa![]),
        0
    );
    assert_eq!(db.n("select count(*) from lnk", crate::pa![]), 1);
    assert!(Audience::Local.authenticate(&db, &legacy).is_some());
    db.0.lock()
        .unwrap()
        .execute_batch("drop trigger ignore_logout")
        .unwrap();
    ledger::bind(&db, Some(A)).unwrap();
    assert!(Audience::Local.authenticate(&db, &legacy).is_none());
    assert!(Audience::Local.redeem(&db, &pending).unwrap().is_none());
    let vpn = Audience::Vpn {
        instance: A.into(),
        listener: "10.1.1.1:8443".parse().unwrap(),
        peer: "10.1.1.2".parse().unwrap(),
    };
    let local = Audience::Local.issue_code(&db).unwrap();
    let tunnel = vpn.issue_code(&db).unwrap();
    assert!(ledger::bind(&db, Some(B)).is_err());
    assert_eq!(db.n("select count(*) from lnk", crate::pa![]), 2);
    ledger::bind(&db, Some(A)).unwrap();
    assert!(vpn.redeem(&db, &tunnel).unwrap().is_none());
    assert!(Audience::Local.redeem(&db, &local).unwrap().is_some());
}
