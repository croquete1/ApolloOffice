use super::*;
use crate::{
    app::App,
    test_support::{approve_fixture, TempDirGuard},
};
use reqwest::Method;
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Arc;

mod admission;
mod pagination;

#[derive(Default)]
struct Fixture {
    calls: Vec<String>,
    replies: VecDeque<(String, Result<Value>)>,
    revoke: Option<Db>,
    after_last_get: Option<fn()>,
}

impl Fixture {
    fn push(&mut self, path: &str, data: Value) {
        self.replies.push_back((path.to_owned(), Ok(data)));
    }
    fn identity(&mut self, sha: &str) {
        self.push("user", actor());
        self.push("repos/o/r", repo());
        self.push(
            "repos/o/r/branches/main",
            json!({"name":"main","commit":commit(sha)}),
        );
        self.push(
            &format!("repos/o/r/commits/{sha}/pulls?per_page=100"),
            json!([]),
        );
    }
    fn page(&mut self, n: usize, total: usize, rows: &[Value]) {
        self.push(&format!("repos/o/r/actions/runs?event=push&status=failure&head_sha={}&branch=main&per_page=50&page={n}",oid()),
            json!({"total_count":total,"workflow_runs":rows}));
    }
    fn full(rows: &[Value]) -> Self {
        let mut transport = Self::default();
        transport.identity(&oid());
        for _ in 0..2 {
            if rows.is_empty() {
                transport.page(1, 0, &[]);
            }
            for (index, chunk) in rows.chunks(PAGE).enumerate() {
                transport.page(index + 1, rows.len(), chunk);
            }
        }
        transport.identity(&oid());
        transport
    }
    fn complete(&self) {
        assert!(self.replies.is_empty());
        assert!(!self
            .calls
            .iter()
            .any(|p| p.contains("logs") || p.contains("artifact")));
    }
}

impl Api for Fixture {
    async fn request(
        &mut self,
        method: Method,
        path: &str,
        data: Option<Value>,
        _page: Page,
    ) -> Result<Value> {
        self.calls.push(path.into());
        assert_eq!(method, Method::GET);
        assert!(data.is_none());
        let (expected, response) = self.replies.pop_front().expect("unexpected API call");
        assert_eq!(path, expected);
        if self.replies.is_empty() {
            if let Some(after) = self.after_last_get.take() {
                assert!(response.is_ok());
                after();
            }
            if let Some(db) = self.revoke.take() {
                db.run("update rp set on_=0", vec![]);
            }
        }
        response
    }
}

fn oid() -> String {
    "a".repeat(40)
}
fn actor() -> Value {
    json!({"login":"o","id":1})
}
fn repo() -> Value {
    json!({"id":2,"full_name":"o/r","default_branch":"main","private":true,
        "archived":false,"fork":false,"disabled":false,"owner":actor()})
}
fn commit(sha: &str) -> Value {
    json!({"sha":sha,"parents":[],"url":format!("https://api.github.com/repos/o/r/commits/{sha}"),
        "author":actor(),"committer":actor()})
}
fn run(id: i64) -> Value {
    json!({"id":id,"event":"push","head_branch":"main","head_sha":oid(),
        "head_commit":{"id":oid()},"actor":actor(),"triggering_actor":actor(),"status":"completed",
        "conclusion":"failure","repository":repo(),"head_repository":repo(),"pull_requests":[],
        "run_attempt":1,"workflow_id":37,"url":format!("https://api.github.com/repos/o/r/actions/runs/{id}")})
}
fn app(db: Db) -> Ax {
    let mut a = App::new(db, std::env::temp_dir(), 1, "x".into());
    a.actions_poll = true;
    Arc::new(a)
}
fn setup() -> (Ax, Grant) {
    let db = Db::mem();
    approve_fixture(&db);
    let g = Grant::read(&db, "o/r", None).unwrap();
    (app(db), g)
}
fn count(db: &Db) -> i64 {
    db.try_n("select count(*) from actions_failures", vec![])
        .unwrap()
}

#[tokio::test]
async fn stable_pagination_excludes_foreign_sources_and_persists_each_attempt_once() {
    let root = std::env::temp_dir().join(format!("apollo-actions-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&root).unwrap();
    let _cleanup = TempDirGuard::new(root.clone());
    let path = root.join("office.db");
    let a = app(Db::open(&path).unwrap());
    approve_fixture(&a.db);
    let g = Grant::read(&a.db, "o/r", None).unwrap();
    let mut rows: Vec<_> = (1..=51).map(run).collect();
    for (i, key) in [
        "/actor/id",
        "/head_repository/id",
        "/triggering_actor/id",
        "/head_repository/owner/id",
    ]
    .iter()
    .enumerate()
    {
        *rows[i].pointer_mut(key).unwrap() = json!(123);
    }
    rows[50]["pull_requests"] = json!([{}]);
    let mut target = Fixture::full(&rows);
    let scan = ledger::reserve(&a.db, &g, now()).unwrap().unwrap();
    assert!(ledger::reserve(&a.db, &g, now()).unwrap().is_none());
    sync(&a, &g, &scan, &mut target).await.unwrap();
    target.complete();
    assert_eq!(count(&a.db), 46);
    let first = status(&a.db, "o/r").unwrap();
    assert_eq!(first["failures"], 46);
    assert_eq!(first["sha"], oid());
    assert_eq!(first["complete"], true);
    drop(a);
    let a = app(Db::open(&path).unwrap());
    assert_eq!(status(&a.db, "o/r").unwrap(), first);
    let mut at = first["not_before"].as_i64().unwrap();
    for (attempt, expected) in [(1, 46), (2, 47), (2, 47)] {
        rows[9]["run_attempt"] = json!(attempt);
        let mut f = Fixture::full(&rows);
        let (head, failures) = inventory(&mut f, &g).await.unwrap();
        f.complete();
        let ticket = ledger::reserve(&a.db, &g, at).unwrap().unwrap();
        ledger::record(&a.db, &g, &ticket, &head, &failures, at).unwrap();
        assert_eq!(count(&a.db), expected);
        at += POLL_GAP_MS;
    }
}

#[tokio::test]
async fn incomplete_or_changed_results_never_advance_the_cursor() {
    for case in [
        "repeated",
        "truncated",
        "excess",
        "actor-changed",
        "tip",
        "revoked",
        "network",
        "quota",
    ] {
        let (a, g) = setup();
        let scan = ledger::reserve(&a.db, &g, now()).unwrap().unwrap();
        let mut f = Fixture::default();
        f.identity(&oid());
        match case {
            "repeated" => f.page(1, 2, &[run(1), run(1)]),
            "truncated" => f.page(1, 2, &[run(1)]),
            "excess" => f.page(1, PAGE * PAGE_LIMIT + 1, &[run(1)]),
            "actor-changed" => {
                let mut other = run(1);
                other["triggering_actor"]["id"] = json!(8);
                f.page(1, 1, &[run(1)]);
                f.page(1, 1, &[other]);
            }
            "tip" => {
                f.page(1, 1, &[run(1)]);
                f.page(1, 1, &[run(1)]);
                f.identity(&"b".repeat(40));
            }
            "revoked" => {
                f = Fixture::full(&[run(1)]);
                f.revoke = Some(a.db.clone());
            }
            "network" | "quota" => {
                f.page(1, 1, &[run(1)]);
                f.replies.back_mut().unwrap().1 = Err(if case == "network" {
                    Error::Unavailable
                } else {
                    Error::Quota(now() + 100_000)
                });
            }
            _ => unreachable!(),
        }
        assert!(sync(&a, &g, &scan, &mut f).await.is_err(), "{case}");
        f.complete();
        assert_eq!(count(&a.db), 0);
        assert_eq!(
            a.db.try_n("select observed from actions_cursor", vec![])
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn readback_rejects_lost_writes_and_quota_applies_to_the_entire_installation() {
    let (a, g) = setup();
    let at = now();
    for fault in [
        "create trigger corrupt before insert on actions_failures begin select raise(ignore); end",
        "create trigger corrupt after insert on actions_failures begin update actions_failures set payload='{}'; end",
        "create trigger corrupt after update of observed on actions_cursor begin update actions_cursor set sha=''; end",
        "create trigger corrupt after update of observed on actions_cursor begin delete from actions_failures; end",
        "create trigger corrupt after insert on actions_failures begin update rp set on_=0; end",
        "create trigger corrupt after update of observed on actions_cursor begin insert into actions_quota values(1,4102444800000); end",
    ]{
        let (a,g)=setup();
        let scan=ledger::reserve(&a.db,&g,at).unwrap().unwrap();
        a.db.0.lock().unwrap().execute_batch(fault).unwrap();
        assert!(sync(&a,&g,&scan,&mut Fixture::full(&[run(1)])).await.is_err());
        assert_eq!(count(&a.db),0);
        assert_eq!(status(&a.db,"o/r").unwrap()["observed"],0);
        a.db.run("drop trigger corrupt",vec![]);
        sync(&a,&g,&scan,&mut Fixture::full(&[run(1)])).await.unwrap();
        assert_eq!(count(&a.db),1);
    }
    ledger::pause(&a.db, at + 5000).unwrap();
    ledger::pause(&a.db, at + 1).unwrap();
    assert_eq!(ledger::next(&a.db, at + 2).unwrap(), None);
    assert!(ledger::reserve(&a.db, &g, at + 2).unwrap().is_none());
    assert_eq!(ledger::next(&a.db, at + 5000).unwrap(), Some("o/r".into()));
}

#[tokio::test]
async fn web_integration_requires_verified_signer_and_every_commit_author() {
    let (_a, g) = setup();
    let sha = oid();
    let mut web = commit(&sha);
    web["committer"] = json!({"login":"web-flow","id":19864447});
    assert!(!trusted_commit(&g, &web));
    web["commit"] = json!({"verification":{"verified":true,"reason":"valid","payload":"content","signature":"example"}});
    assert!(trusted_commit(&g, &web));
    for field in [
        "/author/id",
        "/committer/id",
        "/committer/login",
        "/commit/verification/verified",
        "/commit/verification/reason",
        "/commit/verification/payload",
    ] {
        let mut bad = web.clone();
        *bad.pointer_mut(field).unwrap() = Value::Null;
        assert!(!trusted_commit(&g, &bad), "{field}");
    }
    let tip = "b".repeat(40);
    let pr = json!({"number":5,"user":actor(),"merged":true,"merged_by":actor(),"merge_commit_sha":sha,"commits":2,
        "head":{"repo":repo(),"sha":tip},"base":{"repo":repo(),"ref":"main"}});
    for case in ["valid", "foreign", "partial", "repeated", "different-head"] {
        let mut f = Fixture::default();
        f.push("user", actor());
        f.push("repos/o/r", repo());
        f.push(
            "repos/o/r/branches/main",
            json!({"name":"main","commit":web}),
        );
        f.push(
            &format!("repos/o/r/commits/{sha}/pulls?per_page=100"),
            json!([pr]),
        );
        f.push("repos/o/r/pulls/5", pr.clone());
        let mut members = vec![commit(&"c".repeat(40)), commit(&tip)];
        match case {
            "foreign" => members[0]["author"]["id"] = json!(4),
            "partial" => {
                members.remove(0);
            }
            "repeated" => members[0] = members[1].clone(),
            "different-head" => members[1] = commit(&"e".repeat(40)),
            _ => {}
        }
        f.push(
            "repos/o/r/pulls/5/commits?per_page=100",
            Value::Array(members),
        );
        assert_eq!(head(&mut f, &g).await.is_ok(), case == "valid", "{case}");
        f.complete();
    }
}

#[tokio::test]
async fn loss_of_access_stops_before_next_request_and_ignores_old_results() {
    let (a, g) = setup();
    let scan = ledger::reserve(&a.db, &g, now()).unwrap().unwrap();
    let mut f = Fixture::default();
    f.push("user", actor());
    f.revoke = Some(a.db.clone());
    assert_eq!(sync(&a, &g, &scan, &mut f).await, Err(Error::Revoked));
    f.complete();
    assert_eq!(f.calls.len(), 1);
    assert_eq!(status(&a.db, "o/r"), Err(Error::Revoked));
    assert_eq!(count(&a.db), 0);
    let (a, g) = setup();
    let scan = ledger::reserve(&a.db, &g, now()).unwrap().unwrap();
    sync(&a, &g, &scan, &mut Fixture::full(&[run(1)]))
        .await
        .unwrap();
    a.db.run("update rp set on_=0", vec![]);
    a.db.run("update repository_bindings set approved=1", vec![]);
    a.db.run("update rp set on_=1", vec![]);
    assert_eq!(status(&a.db, "o/r").unwrap(), Value::Null);
    assert_eq!(count(&a.db), 1);
}

#[test]
fn missing_run_source_is_not_an_empty_inventory() {
    let (_a, g) = setup();
    let h = Head {
        branch: "main".into(),
        sha: oid(),
    };
    for path in [
        "/id",
        "/run_attempt",
        "/head_sha",
        "/head_commit/id",
        "/event",
        "/conclusion",
        "/repository/id",
        "/head_repository/id",
        "/head_repository/full_name",
        "/actor/login",
        "/actor/id",
        "/triggering_actor/id",
        "/pull_requests",
        "/url",
    ] {
        let mut item = run(4);
        *item.pointer_mut(path).unwrap() = Value::Null;
        assert_eq!(failure(&item, &g, &h), Err(Error::Invalid), "{path}");
    }
    for value in [
        "../main",
        "a?state=all",
        "a#other",
        "main.lock",
        "/secret",
        "main//evil",
    ] {
        assert!(branch_segment(value).is_err());
    }
    assert_eq!(branch_segment("release/1.2").unwrap(), "release%2F1.2");
}

#[tokio::test]
async fn only_the_current_failure_can_be_enqueued_and_the_receipt_is_atomic() {
    let (a, g) = setup();
    let scan = ledger::reserve(&a.db, &g, now()).unwrap().unwrap();
    sync(&a, &g, &scan, &mut Fixture::full(&[run(1)]))
        .await
        .unwrap();
    let pending = ledger::candidate(&a.db, &g, now()).unwrap().unwrap();
    let item = &pending.failure;
    assert!(ledger::candidate(&a.db, &g, now()).unwrap().is_none());
    for key in [
        "run_attempt",
        "actor",
        "head_repository",
        "conclusion",
        "status",
        "head_sha",
        "workflow_id",
    ] {
        let mut f = Fixture::default();
        f.identity(&oid());
        let mut changed = run(1);
        changed[key] = json!(2);
        f.push("repos/o/r/actions/runs/1", changed);
        assert!(verify_failure(&mut f, &g, item).await.is_err(), "{key}");
        f.complete();
    }
    let mut transport = Fixture::default();
    transport.identity(&oid());
    transport.push("repos/o/r/actions/runs/1", run(1));
    verify_failure(&mut transport, &g, item).await.unwrap();
    transport.complete();
    assert_eq!(a.db.try_n("select count(*) from jobs", vec![]).unwrap(), 0);

    let ((a, g), _) = crate::coordination::tests::two_installations();
    let scan = ledger::reserve(&a.db, &g, now()).unwrap().unwrap();
    let mut operator = approved_api(&g, &[1], None);
    sync(&a, &g, &scan, &mut operator).await.unwrap();
    operator.complete();
    let pending = ledger::candidate(&a.db, &g, now()).unwrap().unwrap();
    assert_eq!(&pending.failure, item);
    let claim = a
        .coordinator
        .as_ref()
        .unwrap()
        .claim_action(&a.db, &g, 1, 1)
        .await
        .unwrap();
    let mut current = approved_api(&g, &[], Some(1));
    verify_failure(&mut current, &g, item).await.unwrap();
    current.complete();
    for fault in [
        "create trigger corrupt before insert on jobs begin select raise(ignore); end",
        "create trigger corrupt after insert on jobs begin update jobs set st='ready'; end",
        "create trigger corrupt before update of job on actions_failures begin select raise(ignore); end",
        "create trigger corrupt after update of job on actions_failures begin update actions_failures set payload='{}'; end",
        "create trigger corrupt after update of job on actions_failures begin update jobs set d='{}'; end",
        "create trigger corrupt after update of job on actions_failures begin update rp set on_=0; end",
    ]{
        a.db.0.lock().unwrap().execute_batch(fault).unwrap();
        assert!(ledger::enqueue(&a.db,&g,&pending,&claim,now()).is_err());
        assert_eq!(a.db.try_n("select count(*) from jobs",vec![]).unwrap(),0);
        assert_eq!(a.db.try_n("select count(*) from actions_failures where job is null",vec![]).unwrap(),1);
        a.db.run("drop trigger corrupt",vec![]);
    }
    let id = ledger::enqueue(&a.db, &g, &pending, &claim, now()).unwrap();
    let mut job = a.db.observe_retry(id).unwrap().job;
    assert!(job.ext() && job.valid_external_report());
    assert_eq!(job.st, "vet");
    assert_eq!(
        ledger::job_source(&a.db, &g, &job).unwrap().as_ref(),
        Some(item)
    );
    assert!(ledger::enqueue(&a.db, &g, &pending, &claim, now()).is_err());
    assert!(ledger::candidate(&a.db, &g, now()).unwrap().is_none());
    assert_eq!(a.db.try_n("select count(*) from jobs", vec![]).unwrap(), 1);
    job.d["body"] = json!("altered");
    assert_eq!(ledger::job_source(&a.db, &g, &job), Err(Error::Invalid));
    job.d = item.details();
    a.db.run("delete from actions_failures", vec![]);
    assert_eq!(ledger::job_source(&a.db, &g, &job), Err(Error::Revoked));
}

// The process fixture substitutes only the operator's GitHub replies. Its
// coordinator uses the private HTTPS client and an independent SQLite file.
pub(crate) async fn poll_in_process(a: &Ax, g: &Grant, run: i64, move_claim: Option<fn()>) -> bool {
    poll_with_expectation(a, g, run, move_claim, None).await
}

pub(crate) async fn access_denied_in_process(a: &Ax, g: &Grant, run: i64, expected: Error) {
    assert!(!poll_with_expectation(a, g, run, None, Some(expected)).await);
}

async fn poll_with_expectation(
    a: &Ax,
    g: &Grant,
    run: i64,
    move_claim: Option<fn()>,
    denial: Option<Error>,
) -> bool {
    let before = a.db.try_n("select count(*) from jobs", vec![]).unwrap();
    a.db.run("update actions_cursor set not_before=0", vec![]);
    let scan = ledger::reserve(&a.db, g, now()).unwrap().unwrap();
    let mut operator = approved_api(g, &[run], None);
    sync(a, g, &scan, &mut operator).await.unwrap();
    operator.complete();
    let mut calls = 0;
    let result = promote(a, g, || {
        calls += 1;
        let mut current = approved_api(g, &[], Some(run));
        current.after_last_get = move_claim;
        std::future::ready(Ok(current))
    })
    .await;
    let after = a.db.try_n("select count(*) from jobs", vec![]).unwrap();
    if let Some(expected) = denial.or_else(|| move_claim.map(|_| Error::Conflict)) {
        assert_eq!(calls, i64::from(move_claim.is_some()));
        assert_eq!(result, Err(expected));
        assert_eq!(before, after);
        assert_eq!(
            a.db.try_n(
                "select count(*) from actions_failures where run=? and job is null",
                vec![Box::new(run)]
            )
            .unwrap(),
            1
        );
        return false;
    }
    result.unwrap();
    assert_eq!(after - before, calls);
    assert!(matches!(calls, 0 | 1));
    if calls == 1 {
        let job =
            a.db.try_n(
                "select job from actions_failures where run=? and attempt=1",
                vec![Box::new(run)],
            )
            .unwrap();
        let work = a.db.observe_retry(job).unwrap().job;
        assert_eq!(work.st, "vet");
        assert!(work.valid_external_report());
        assert_eq!(
            ledger::job_source(&a.db, g, &work).unwrap().unwrap().run,
            run
        );
        crate::coordination::ensure_job(a, g, &work).await.unwrap();
    }
    calls == 1
}

fn approved_api(g: &Grant, observed: &[i64], confirmed: Option<i64>) -> Fixture {
    let owner = json!({"id":g.owner_id,"login":"croquete1"});
    let repository = json!({"id":g.repository_id,"full_name":g.full,"owner":owner,
        "default_branch":"main","private":true,"archived":false,"fork":false,"disabled":false});
    let head = |api: &mut Fixture| {
        api.push("user", owner.clone());
        api.push(&format!("repos/{}", g.full), repository.clone());
        api.push(&format!("repos/{}/branches/main",g.full),json!({"name":"main","commit":{
            "sha":oid(),"parents":[],"url":format!("https://api.github.com/repos/{}/commits/{}",g.full,oid()),
            "author":owner,"committer":owner,"commit":{"message":"owner update"}}}));
        api.push(
            &format!("repos/{}/commits/{}/pulls?per_page=100", g.full, oid()),
            json!([]),
        );
        api.push(
            &format!(
                "repos/{}/activity?ref=refs%2Fheads%2Fmain&direction=desc&per_page=1",
                g.full
            ),
            json!([{"id":47,"actor":owner,"ref":"refs/heads/main","before":"0".repeat(40),
                "after":oid(),"activity_type":"branch_creation"}]),
        );
    };
    let failed = |id: i64| {
        let mut row = run(id);
        row["repository"] = repository.clone();
        row["head_repository"] = repository.clone();
        row["actor"] = owner.clone();
        row["triggering_actor"] = owner.clone();
        row["url"] = json!(format!(
            "https://api.github.com/repos/{}/actions/runs/{id}",
            g.full
        ));
        row
    };
    let mut api = Fixture::default();
    head(&mut api);
    if let Some(id) = confirmed {
        api.push(&format!("repos/{}/actions/runs/{id}", g.full), failed(id));
    } else {
        let rows: Vec<_> = observed.iter().copied().map(failed).collect();
        for _ in 0..2 {
            api.push(&format!("repos/{}/actions/runs?event=push&status=failure&head_sha={}&branch=main&per_page=100&page=1",g.full,oid()),
                json!({"total_count":rows.len(),"workflow_runs":rows}));
        }
        head(&mut api);
    }
    api
}

#[tokio::test]
async fn two_installations_revalidate_and_admit_one_job_per_action_after_confirmation() {
    let ((a, g), (b, h)) = crate::coordination::tests::two_installations();
    for (app, grant, ids) in [(&a, &g, &[41][..]), (&b, &h, &[41, 42][..])] {
        let scan = ledger::reserve(&app.db, grant, now()).unwrap().unwrap();
        let mut api = approved_api(grant, ids, None);
        sync(app, grant, &scan, &mut api).await.unwrap();
        api.complete();
    }
    let mut reads = Vec::new();
    promote(&a, &g, || {
        reads.push(41);
        std::future::ready(Ok(approved_api(&g, &[], Some(41))))
    })
    .await
    .unwrap();
    promote(&b, &h, || {
        reads.push(42);
        std::future::ready(Ok(approved_api(&h, &[], Some(42))))
    })
    .await
    .unwrap();
    assert_eq!(reads, [41, 42]);
    for (app, grant, id) in [(&a, &g, 41), (&b, &h, 42)] {
        let ids = app.db.try_all("select id from jobs", vec![]).unwrap();
        assert_eq!(ids.len(), 1);
        let job = app
            .db
            .observe_retry(ids[0]["id"].as_i64().unwrap())
            .unwrap()
            .job;
        assert_eq!(job.st, "vet");
        assert_eq!(job.d["actions"]["run"], id);
        assert!(job.valid_external_report());
        let f = ledger::job_source(&app.db, grant, &job).unwrap().unwrap();
        assert_eq!(f.run, id);
        crate::coordination::ensure_job(app, grant, &job)
            .await
            .unwrap();
        let mut tampered = job.clone();
        tampered.d["after"] = json!(7);
        assert!(recorded_job(&app.db, grant, &tampered).is_err());
        app.db.run("delete from actions_failures", vec![]);
        tampered.d = serde_json::json!({"ext":{"src":"other"},"title":"build","body":"check"});
        assert!(tampered.valid_external_report());
        assert!(recorded_job(&app.db, grant, &tampered).is_err());
    }
}

#[tokio::test]
async fn late_rerun_after_coordination_never_enters_vet() {
    let ((a, g), _) = crate::coordination::tests::two_installations();
    let scan = ledger::reserve(&a.db, &g, now()).unwrap().unwrap();
    let mut api = approved_api(&g, &[41], None);
    sync(&a, &g, &scan, &mut api).await.unwrap();
    let result = promote(&a, &g, || {
        let mut changed = approved_api(&g, &[], Some(41));
        changed.replies.back_mut().unwrap().1.as_mut().unwrap()["run_attempt"] = json!(2);
        std::future::ready(Ok(changed))
    })
    .await;
    assert_eq!(result, Err(Error::Revoked));
    assert_eq!(a.db.n("select count(*) from jobs", vec![]), 0);
    assert_eq!(
        a.db.n(
            "select count(*) from actions_failures where run=41 and attempt=1 and job is null",
            vec![]
        ),
        1
    );
}

#[tokio::test]
async fn private_head_requires_the_actor_who_changed_the_exact_ref() {
    let ((a, g), _) = crate::coordination::tests::two_installations();
    for field in [
        "/actor/id",
        "/actor/login",
        "/ref",
        "/after",
        "/before",
        "/activity_type",
        "/id",
    ] {
        let mut f = approved_api(&g, &[], Some(41));
        f.replies.truncate(4);
        let mut row = json!({"actor":{"id":g.owner_id,"login":"croquete1"},"id":47,
            "ref":"refs/heads/main","before":"0".repeat(40),"after":oid(),"activity_type":"branch_creation"});
        *row.pointer_mut(field).unwrap() = match field {
            "/actor/id" => json!(g.owner_id + 1),
            "/actor/login" => json!("external"),
            "/ref" => json!("refs/heads/other"),
            "/after" | "/before" => json!("b".repeat(40)),
            "/activity_type" => json!("force_push"),
            _ => Value::Null,
        };
        f.push(
            &format!(
                "repos/{}/activity?ref=refs%2Fheads%2Fmain&direction=desc&per_page=1",
                g.full
            ),
            json!([row]),
        );
        assert!(head(&mut f, &g).await.is_err(), "{field}");
        f.complete();
        assert_eq!(a.db.n("select count(*) from jobs", vec![]), 0);
    }
}
