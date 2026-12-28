//! Exercise the real private publication path with an offline Docker checkout,
//! a temporary local Git server and two stores sharing one coordination fixture.
//! The only substitutions are transports, scoped to this test's future.
use super::*;
use std::cell::RefCell;
use std::path::{Path, PathBuf};

const REPO: &str = "croquete1/r";
const REMOTE: &str = "https://github.com/croquete1/r.git";
const TITLE: &str = "Correct the fixture";
const NUMBER: i64 = 17;

mod actions;
mod comments;
mod detection;
mod watcher;

#[derive(Clone, Copy, PartialEq)]
enum Topic {
    Owned,
    External,
    Moved,
}

struct Fixture {
    repo: PathBuf,
    base: String,
    parent: String,
    pushes: usize,
    creates: usize,
    comments: Vec<String>,
    delivery: Option<comments::Delivery>,
    branch: String,
    body: String,
    stale: bool,
    revoke_after: Option<AfterCall>,
    newer_attempt_after: Option<AfterCall>,
    issue_edit_after: Option<AfterCall>,
    issue_closed: std::cell::Cell<bool>,
    reopen_after_thread: bool,
    offline: bool,
    revoked: std::cell::Cell<bool>,
    lose_read: bool,
    wrong_pr: bool,
    topic: Topic,
    detection: Option<detection::Record>,
}

tokio::task_local! { static REMOTE_IO: RefCell<Fixture>; }

fn git(repo: &Path, args: &[&str]) -> String {
    git_output(repo, args).trim().into()
}

fn git_output(repo: &Path, args: &[&str]) -> String {
    let mut cmd = std::process::Command::new(crate::sh::tool("git"));
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(name);
        }
    }
    let out = cmd
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args(source::flags(false))
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "fixture git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

impl Fixture {
    fn new(a: &Ax) -> Self {
        let repo = a.dd.join("fixture repository");
        crate::service_file::directory(&repo, true).unwrap();
        git(&repo, &["init", "--template=", "--initial-branch=main"]);
        git(&repo, &["commit", "-qm", "initial", "--allow-empty"]);
        let parent = git(&repo, &["rev-parse", "HEAD"]);
        std::fs::write(repo.join("value"), "before\n").unwrap();
        git(&repo, &["add", "--", "value"]);
        git(&repo, &["commit", "-qm", "approved"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        Self {
            repo,
            base,
            parent,
            pushes: 0,
            creates: 0,
            comments: Vec::new(),
            delivery: None,
            branch: String::new(),
            body: String::new(),
            stale: false,
            revoke_after: None,
            newer_attempt_after: None,
            issue_edit_after: None,
            issue_closed: std::cell::Cell::new(false),
            reopen_after_thread: false,
            offline: false,
            revoked: std::cell::Cell::new(false),
            lose_read: true,
            wrong_pr: false,
            topic: Topic::Owned,
            detection: None,
        }
    }

    fn actor(&self) -> Value {
        json!({"login":"croquete1","id":crate::coordination::OWNER})
    }

    fn repository(&self) -> Value {
        json!({"id":42,"full_name":REPO,"default_branch":"main","private":true,"archived":false,
          "fork":false,"disabled":false,"permissions":{"push":true},"owner":self.actor()})
    }

    fn main_branch(&self) -> Value {
        json!({"name":"main","commit":{
                "sha":self.base,"parents":[{"sha":self.parent}],"author":self.actor(),
                "committer":self.actor(),"commit":{"message":"approved"},
                "url":format!("https://api.github.com/repos/{REPO}/commits/{}",self.base)}})
    }

    fn pull(&self) -> Value {
        assert_eq!(self.creates, 1);
        let remote_head = git(
            &self.repo,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{}", self.branch),
            ],
        );
        let mut row = json!({"id":51,"number":NUMBER,"html_url":submitted_pr_url(REPO,NUMBER),
            "url":format!("https://api.github.com/repos/{REPO}/pulls/{NUMBER}"),
            "issue_url":format!("https://api.github.com/repos/{REPO}/issues/{NUMBER}"),
            "comments":self.comments.len(),
            "user":self.actor(),"state":"open","title":TITLE,"body":self.body,
            "updated_at":"2026-12-27T00:00:00Z","merged":false,"commits":1,
            "head":{"ref":self.branch,"sha":remote_head,"repo":self.repository()},
            "base":{"ref":"main","sha":self.base,"repo":self.repository()}});
        if self.wrong_pr {
            row["head"]["repo"]["id"] = json!(999);
        }
        row
    }

    fn get(&self, path: &str) -> Value {
        if let Some(record) = &self.detection {
            if let Some(response) = record.read(self, path) {
                return response;
            }
        }
        assert!(
            !self.offline,
            "unexpected GitHub read during local recovery"
        );
        match path {
            "user" => self.actor(),
            "repos/croquete1/r" => self.repository(),
            "repos/croquete1/r/actions/runs/41" => self.failed_action(),
            p if p == format!("repos/{REPO}/actions/runs?event=push&status=failure&head_sha={}&branch=main&per_page=100&page=1",self.base) => {
                json!({"total_count":1,"workflow_runs":[self.failed_action()]})
            }
            "repos/croquete1/r/issues/3" => json!({"id":83,"user":self.actor(),"number":3,
                "state":if self.issue_closed.get(){"closed"}else{"open"},"assignees":[],"comments":0,"title":"Fixture issue",
                "body":if self.issue_edit_after.as_ref().is_some_and(AfterCall::reached) {"Revised result"} else {"Expected result"},"labels":[],
                "repository_url":"https://api.github.com/repos/croquete1/r",
                "html_url":"https://github.com/croquete1/r/issues/3"}),
            "repos/croquete1/r/issues/3/comments?per_page=100" => {
                if self.reopen_after_thread {
                    self.issue_closed.set(false);
                }
                json!([])
            }
            "repos/croquete1/r/issues?state=open&sort=created&direction=asc&per_page=100"
            | "repos/croquete1/r/issues/3/timeline?per_page=100"
            | "repos/croquete1/r/pulls?state=all&sort=created&direction=asc&per_page=100" => {
                json!([])
            }
            "repos/croquete1/r/branches/main" => self.main_branch(),
            "repos/croquete1/r/activity?ref=refs%2Fheads%2Fmain&direction=desc&per_page=1" => {
                let mut actor = self.actor();
                let changed = self.revoke_after.as_ref().is_some_and(AfterCall::reached);
                if changed {
                    self.revoked.set(true);
                }
                if self.stale || changed {
                    actor["id"] = json!(999);
                }
                json!([{"id":93,"actor":actor,"ref":"refs/heads/main","before":self.parent,
                    "after":self.base,"activity_type":"push"}])
            }
            p if p == format!("repos/{REPO}/commits/{}/pulls?per_page=100", self.base) => json!([]),
            p if !self.branch.is_empty()
                && p == format!(
                    "repos/{REPO}/activity?ref=refs%2Fheads%2F{}&direction=desc&per_page=100",
                    crate::origin::branch_segment(&self.branch).unwrap()
                ) =>
            {
                let reference = format!("refs/heads/{}", self.branch);
                let oid = git(&self.repo, &["rev-parse", "--verify", &reference]);
                let mut actor = self.actor();
                match self.topic {
                    Topic::External => actor["id"] = json!(999),
                    Topic::Moved => {
                        git(&self.repo, &["update-ref", &reference, &self.base, &oid]);
                    }
                    Topic::Owned => {}
                }
                json!([{"id":95,"actor":actor,"ref":reference,"before":"0".repeat(40),
                    "after":oid,"activity_type":"branch_creation"}])
            }
            "repos/croquete1/r/pulls?state=open&sort=created&direction=asc&per_page=100" => {
                if self.creates == 0 {
                    json!([])
                } else {
                    json!([self.pull()])
                }
            }
            "repos/croquete1/r/pulls/17" => self.pull(),
            "repos/croquete1/r/pulls/17/commits?per_page=100" => {
                let sha = self.pull()["head"]["sha"].as_str().unwrap().to_owned();
                json!([{"sha":sha,"author":self.actor(),"committer":self.actor(),
                    "commit":{"message":"approved"},"url":format!("https://api.github.com/repos/{REPO}/commits/{sha}")}])
            }
            "repos/croquete1/r/issues/comments/1"=> comments::row(self.actor(),1,&self.comments[0]),
            "repos/croquete1/r/issues/17/comments?per_page=100" => {
                let first = if self.delivery.as_ref().is_some_and(|d| d.outcome==comments::Outcome::OtherListing) {2} else {1};
                json!(self.comments.iter().enumerate()
                    .map(|(i,body)|comments::row(self.actor(), i64::try_from(i).unwrap()+first, body)).collect::<Vec<_>>())
            }
            _ => panic!("unexpected fixture read {path}"),
        }
    }
}

pub(crate) fn api(method: &reqwest::Method, path: &str, data: Option<&Value>) -> Option<Value> {
    REMOTE_IO
        .try_with(|cell| {
            if path == "repos/croquete1/r/issues/17/comments" {
                assert_eq!(method, &reqwest::Method::POST);
                return comments::post(&mut cell.borrow_mut(), data.expect("comment body"));
            }
            if method == reqwest::Method::PUT {
                return cell
                    .borrow_mut()
                    .detection
                    .as_mut()
                    .expect("unexpected PUT")
                    .integrate(path, data.expect("merge body"), false);
            }
            if method == reqwest::Method::PATCH {
                let mut f = cell.borrow_mut();
                let delivery = f.delivery.as_mut().expect("unexpected PATCH");
                delivery.closures += 1;
                let a = delivery.app.clone();
                assert_eq!(path, "repos/croquete1/r/pulls/17");
                assert_eq!(data, Some(&json!({"state":"closed"})));
                return f.detection.as_mut().unwrap().close(&a);
            }
            if path == "graphql" {
                assert_eq!(method, &reqwest::Method::POST);
                let body = data.expect("GraphQL payload");
                if body["query"]
                    .as_str()
                    .unwrap()
                    .starts_with("query ClosingEvent(")
                {
                    assert_eq!(
                        body["variables"],
                        json!({"owner":"croquete1","name":"r","number":3})
                    );
                    return cell.borrow().get("closed-by/3");
                }
                if body["query"]
                    .as_str()
                    .unwrap()
                    .starts_with("query CommentTarget(")
                {
                    return comments::view(&mut cell.borrow_mut(), body);
                }
                assert_eq!(
                    body["variables"],
                    json!({"owner":"croquete1","name":"r","number":17,"cursor":null})
                );
                let query = body["query"].as_str().unwrap();
                if query.starts_with("query MergeThreads(") {
                    return cell.borrow().get("threads/17");
                }
                assert!(query.starts_with("query ReviewPermissions("));
            } else {
                assert_eq!(method, &reqwest::Method::GET);
                assert!(data.is_none());
            }
            cell.borrow().get(path)
        })
        .ok()
}

pub(crate) fn cli(args: &[&str], input: Option<&str>) -> Option<Result<String, (String, bool)>> {
    REMOTE_IO.try_with(|cell| {
        let mut f=cell.borrow_mut();
        if matches!(args, ["api", ..] | ["pr","view",..]) {
            if let Some(record) = &mut f.detection {
                record.cli_reads += 1;
            }
        }
        assert!(!f.offline,"unexpected CLI during local recovery");
        match args {
            ["auth","token","--hostname","github.com"] => {
                if let Some(record) = &mut f.detection {
                    record.auth_requests += 1;
                }
                Ok(hex::encode(rand::random::<[u8;32]>()))
            }
            ["api","rate_limit","--jq",".rate.remaining"] => Ok("4200".into()),
            ["api","graphql","-f",query,"-F","owner=croquete1","-F","name=r","-F","number=17"] if query.contains("reviewThreads") => Ok(f.get("threads/17").to_string()),
            ["api","-X","PUT",path,"-f",sha] => {
                let data=json!({"expected_head_sha":sha.strip_prefix("expected_head_sha=").unwrap()});
                Ok(f.detection.as_mut().expect("unexpected PUT").integrate(path, &data, true).to_string())
            }
            ["api","-X","PUT",path,"-f","merge_method=squash","-f",sha] => {
                let data=json!({"merge_method":"squash","sha":sha.strip_prefix("sha=").unwrap()});
                Ok(f.detection.as_mut().expect("unexpected PUT").integrate(path, &data, true).to_string())
            }
            ["api","-X","PATCH",..]|["pr","list","-R",REPO,"--state","merged",..]=>panic!("private closure must use the authorized client"),
            ["pr","view","17","-R",REPO,"--json","number,state,headRefOid"] =>
                Ok(json!({"number":NUMBER,"state":"OPEN","headRefOid":f.pull()["head"]["sha"]}).to_string()),
            ["pr","view","17","-R",REPO,"--json","number,state,headRefOid,updatedAt,headRefName,headRepositoryOwner,headRepository,baseRefName,baseRefOid,reviewDecision"] =>
                Ok(f.get("pr-view/17/recheck").to_string()),
            ["pr","comment","17","-R",REPO,"--body-file","-"] => {
                f.comments.push(input.unwrap_or_default().into());
                Ok("comment".into())
            }
            ["api",path] | ["api","--paginate","-H","Accept: application/vnd.github+json",path] => Ok(f.get(path).to_string()),
            ["pr","create","-R",REPO,"--head",head,"--base","main","--title",TITLE,"--body-file","-"] => {
                assert_eq!(*head,f.branch);
                assert_eq!(input,Some(f.body.as_str()));
                assert_eq!((f.pushes,f.creates),(1,0));
                f.creates+=1;
                Err(("lost the PR response".into(),true))
            }
            _ => panic!("unexpected fixture CLI {args:?}"),
        }
    }).ok()
}

// After normal identity and refspec validation, replace the sole authorized
// transport. Every other destination stays forbidden by Git's protocol policy.
pub(super) fn git_transport(command: &mut [String], operation: &str) -> bool {
    REMOTE_IO
        .try_with(|cell| {
            let mut f = cell.borrow_mut();
            assert_eq!(command.iter().filter(|s| *s == REMOTE).count(), 1);
            assert_eq!(
                command
                    .iter()
                    .filter(|s| *s == "protocol.https.allow=always")
                    .count(),
                1
            );
            for arg in command {
                if arg == REMOTE {
                    *arg = f.repo.to_str().unwrap().into();
                }
                if arg == "protocol.https.allow=always" {
                    *arg = "protocol.file.allow=always".into();
                }
            }
            match operation {
                "push" => {
                    f.pushes += 1;
                    assert_eq!(f.pushes, 1);
                }
                "ls-remote" if f.pushes == 1 && f.lose_read => {
                    f.lose_read = false;
                    return false;
                }
                "ls-remote" | "fetch" => {}
                _ => panic!("unexpected private Git operation {operation}"),
            }
            true
        })
        .unwrap_or(true)
}

fn state(a: &Ax, j: &mut Job, st: &str) {
    a.db.jset(j.id, &[("d", j.d.clone()), ("st", json!(st))]);
    *j = a.db.try_jg(j.id).unwrap().unwrap();
    assert_eq!(j.st, st);
}

async fn retry_checked(a: &Ax, mut job: Job, provider: &Provider) -> Job {
    let id = job.id;
    let prior = provider.calls();
    job.d["va"] = json!(1);
    job.d["hint"] = json!("obsolete");
    state(a, &mut job, "drop");
    a.db.run(
        "insert into ses(id,exp) values('owner-test',?)",
        pa![now() + 60_000],
    );
    let request =
        |owner| approval::tests::send(a, "/api/act", Some(json!({"a":"requeue","id":id})), owner);
    assert_eq!(request(false).await.0.as_u16(), 401);
    REMOTE_IO.with(|io| io.borrow_mut().stale = true);
    let response = request(true).await;
    assert_eq!(response.0.as_u16(), 409, "{response:?}");
    assert_eq!(a.db.jg(id).unwrap().d, job.d);
    assert_eq!(a.db.jg(id).unwrap().st, "drop");
    assert_eq!(provider.calls(), prior);
    effects(0, 0);
    REMOTE_IO.with(|io| io.borrow_mut().stale = false);
    let response = request(true).await;
    assert_eq!(response.0.as_u16(), 200, "{response:?}");
    assert_eq!(request(true).await.0.as_u16(), 409);
    a.db.run("delete from ses where id='owner-test'", pa![]);
    let pending = a.db.jg(id).unwrap();
    assert_eq!(pending.st, "vet");
    assert_eq!(pending.d["private_worker"], job.d["private_worker"]);
    for key in [
        "va",
        "hint",
        "private_source",
        "private_grant",
        "br",
        "base",
    ] {
        assert!(pending.d.get(key).is_none(), "{key}");
    }
    assert!(crate::sh::private::binding(a, &pending).is_err());
    assert_eq!(provider.calls(), prior);

    provider.expected("#3 Fixture issue\nby croquete1\nlabels: \n\nExpected result");
    provider.answer("guard.json", &json!({"issue":{"inj":false}}));
    provider.answer(
        "vet.json",
        &json!({"ok":true,"why":"verified","cx":"simple","hint":"fresh"}),
    );
    crate::wk::exercise_private_vet(a, id).await.unwrap();
    let current = a.db.jg(id).unwrap();
    assert_eq!(current.st, "ready", "{}", current.why);
    assert_eq!(current.d["hint"], "fresh");
    assert_eq!(current.d["body"], "Expected result");
    assert_eq!(provider.calls(), prior + 2);
    assert!(!crate::wk::admit_vet(a, id));
    crate::sh::private::verify_job(a, &current).unwrap();
    effects(0, 0);
    current
}

fn fixture_issue(a: &Ax) -> Job {
    let id = a.db.jnew(
        REPO,
        3,
        "fix",
        "Fixture issue",
        "https://github.com/croquete1/r/issues/3",
        "ready",
        "",
        json!({"h":"local"}),
        None,
        0.0,
    );
    a.db.try_jg(id).unwrap().unwrap()
}

fn configured_app() -> (Ax, crate::routing::policy::tests::Fixture, Provider) {
    let ((a, _), _) = crate::coordination::tests::two_installations();
    with_provider(a)
}

fn with_provider(mut a: Ax) -> (Ax, crate::routing::policy::tests::Fixture, Provider) {
    crate::sh::private::tests::configure(&mut a, "local", None);
    let approval = approvals(&mut a);
    a.db.run(
        "update rp set trust='trusted',mode='ask',ci='bash test.sh'",
        pa![],
    );
    let provider = Provider::new(&a);
    (a, approval, provider)
}

#[tokio::test]
async fn private_manual_retry_checks_current_source_and_runs_guard_and_vet() {
    let _lock = crate::test_support::lock_provider_command_env().await;
    let (a, _approval, provider) = configured_app();
    REMOTE_IO
        .scope(RefCell::new(Fixture::new(&a)), async {
            assert_eq!(
                crate::coordination::claim_issue(&a, REPO, 3).await,
                Ok(true)
            );
            let mut job = fixture_issue(&a);
            let grant = crate::repository::Grant::for_job(&a.db, &job)
                .await
                .unwrap();
            job.d["private_worker"] = json!(crate::sh::private::reserve(&a, &job, &grant).unwrap());
            job.d["private_grant"] = grant.evidence();
            job.d["private_source"] =
                json!({"base":{"branch":"main","sha":"a".repeat(40)},"topic":null});
            job.d["base"] = json!("a".repeat(40));
            job.d["br"] = json!(bslug(&job));
            job.d["mn"] = json!("main");
            let done = Box::pin(retry_checked(&a, job, &provider)).await;
            let fresh = grant.source(&a.db, &done).await.unwrap().unwrap();
            REMOTE_IO.with(|io| assert_eq!(fresh.base.sha, io.borrow().base));
        })
        .await;
}

fn confirm_private_pause(a: &Ax, id: i64, started: i64) {
    let deadline =
        a.db.try_n("select retry_after from job_schedule where job=?", pa![id])
            .unwrap();
    assert!((started + 900_000..=now() + 900_000).contains(&deadline));
    assert!(!crate::wk::admit_vet(a, id));
    // Advance only this deadline in the test store before the next cycle.
    assert_eq!(
        a.db.0
            .lock()
            .unwrap()
            .execute(
                "update job_schedule set retry_after=0 where job=? and retry_after=?",
                rusqlite::params![id, deadline]
            )
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn issue_edits_suspend_guard_and_vet_decisions_before_more_work() {
    let _lock = crate::test_support::lock_provider_command_env().await;
    let (a, _approval, provider) = configured_app();
    REMOTE_IO
        .scope(RefCell::new(Fixture::new(&a)), async {
            assert_eq!(
                crate::coordination::claim_issue(&a, REPO, 3).await,
                Ok(true)
            );
            let mut job = fixture_issue(&a);
            state(&a, &mut job, "vet");
            provider.expected("#3 Fixture issue\nby croquete1\nlabels: \n\nExpected result");
            for (delta, reject) in [(1, false), (1, true), (2, false), (2, true)] {
                provider.answer(
                    "guard.json",
                    &json!({"issue":{"inj":reject && delta==1,"why":"fixture"}}),
                );
                provider.answer(
                    "vet.json",
                    &json!({"ok":!reject,"why":"fixture","cx":"simple","hint":"fresh"}),
                );
                let at = provider.calls() + delta;
                REMOTE_IO.with(|io| io.borrow_mut().issue_edit_after = Some(provider.after(at)));
                let started = now();
                let result = Box::pin(crate::wk::exercise_private_vet(&a, job.id)).await;
                assert_eq!(provider.calls(), at, "{result:?}");
                assert!(matches!(result, Err(X::Defer(_))), "{result:?}");
                let pending = a.db.try_jg(job.id).unwrap().unwrap();
                assert_eq!(pending.st, "vet");
                assert_eq!(pending.d, job.d);
                effects(0, 0);
                confirm_private_pause(&a, job.id, started);
            }
            REMOTE_IO.with(|io| io.borrow_mut().issue_edit_after = None);
            let before = provider.calls();
            Box::pin(crate::wk::exercise_private_vet(&a, job.id))
                .await
                .unwrap();
            let dropped = a.db.try_jg(job.id).unwrap().unwrap();
            assert_eq!(
                (dropped.st.as_str(), dropped.why.as_str()),
                ("drop", "Vet: fixture")
            );
            assert_eq!(provider.calls(), before + 2);
            effects(0, 0);
        })
        .await;
}

#[tokio::test]
async fn reopened_issue_cannot_be_dropped_using_an_earlier_observation() {
    let _lock = crate::test_support::lock_provider_command_env().await;
    let (a, _approval, provider) = configured_app();
    REMOTE_IO
        .scope(RefCell::new(Fixture::new(&a)), async {
            assert_eq!(
                crate::coordination::claim_issue(&a, REPO, 3).await,
                Ok(true)
            );
            let mut job = fixture_issue(&a);
            state(&a, &mut job, "vet");
            REMOTE_IO.with(|io| {
                let mut f = io.borrow_mut();
                f.issue_closed.set(true);
                f.reopen_after_thread = true;
            });
            let started = now();
            let result = Box::pin(crate::wk::exercise_private_vet(&a, job.id)).await;
            REMOTE_IO.with(|io| assert!(!io.borrow().issue_closed.get()));
            assert_eq!(
                a.db.try_jg(job.id).unwrap().unwrap().st,
                "vet",
                "{result:?}"
            );
            assert!(matches!(result, Err(X::Defer(_))));
            assert_eq!(provider.calls(), 0);
            confirm_private_pause(&a, job.id, started);
            REMOTE_IO.with(|io| {
                let mut f = io.borrow_mut();
                f.issue_closed.set(true);
                f.reopen_after_thread = false;
            });
            Box::pin(crate::wk::exercise_private_vet(&a, job.id))
                .await
                .unwrap();
            let closed = a.db.try_jg(job.id).unwrap().unwrap();
            assert_eq!(
                (closed.st.as_str(), closed.why.as_str()),
                ("drop", "issue closed")
            );
            assert_eq!(provider.calls(), 0);
            effects(0, 0);
        })
        .await;
}

async fn checked_checkout(a: &Ax, provider: &Provider) -> Job {
    let mut job = fixture_issue(a);
    let id = job.id;
    REMOTE_IO.with(|io| io.borrow_mut().stale = true);
    assert!(prep(a, &mut job).await.is_err());
    assert!(a.db.jg(id).unwrap().d.get("private_worker").is_none());
    REMOTE_IO.with(|io| io.borrow_mut().stale = false);
    prep(a, &mut job).await.unwrap();
    REMOTE_IO.with(|io| assert_eq!(job.d["base"], io.borrow().base));
    let original = job.d["private_source"].clone();
    job = Box::pin(retry_checked(a, job, provider)).await;
    prep(a, &mut job).await.unwrap();
    assert_eq!(job.d["private_source"], original);
    eprintln!("Private manual recovery confirmed fresh Guard, Vet and Docker checkout");
    state(a, &mut job, "fix");
    ok(a,&job,r#"set -e
printf '%s\n' 'if grep -qx after value; then echo "test fixture ... ok"; else echo "test fixture ... FAILED"; exit 1; fi' > test.sh
git add -- test.sh
git commit -qm test
printf 'after\n' > value
git add -- value
git commit -qm fix"#,60).await.unwrap();
    let report = json!({"tests":["fixture"],"test_cmd":"bash test.sh","title":TITLE});
    let result = verify(a, &mut job, &report).await.unwrap();
    assert!(result.is_empty(), "{result}");
    assert_eq!(job.d["proof"]["a_exit"], 1);
    assert_eq!(job.d["proof"]["b_exit"], 0);
    job.d["f"] = report;
    job.d["author"] = json!("cc:sonnet");
    job.d["ms"] = json!(["cc:sonnet", "codex:"]);
    state(a, &mut job, "ci");
    assert_eq!(ci0(a, &mut job).await.unwrap(), "");
    assert_eq!(job.d["ci_evidence"]["exit"], 0);
    assert_eq!(
        job.d["ci_evidence"]["candidate"],
        job.d["proof"]["fix_commit"]
    );
    job
}

async fn decide(a: &Ax, mut job: Job) -> Job {
    let capture = review_input::Input::capture(a, &job, review_input::REVIEW_LIMIT)
        .await
        .unwrap();
    // The test supplies the independent verdict without dispatching a provider.
    job.d["last_review"] = json!({"model":"codex:","verdict":{"ok":true},
        "input":capture.receipt(),"t":now()});
    state(a, &mut job, "review");
    gate(a, &mut job).await.unwrap();
    mkbody(a, &mut job).await.unwrap();
    assert_eq!(job.d["pt"], TITLE);
    assert_eq!(job.d["df"], capture.diff);
    publish_approval(a, &job, &job.d, "waiting for review").unwrap();
    clean(a, &job).await;
    let id = job.id;
    a.db.run(
        "insert into ses(id,exp) values('owner-test',?)",
        pa![now() + 60_000],
    );
    let (status, view) = approval::tests::send(a, &format!("/api/job?id={id}"), None, true).await;
    assert_eq!(status.as_u16(), 200);
    let body = format!("Reviewed fixture\n\n{}", fo(a, &job));
    let payload = json!({"a":"approve","id":id,"revision":view["revision"],"pt":TITLE,"pb":body});
    let (status, _) = approval::tests::send(a, "/api/act", Some(payload), true).await;
    assert_eq!(status.as_u16(), 200);
    let accepted = a.db.jg(id).unwrap();
    assert_eq!(accepted.st, "submit");
    approval::current(a, &accepted).unwrap();
    REMOTE_IO.with(|io| {
        let mut f = io.borrow_mut();
        f.branch = job.s("br");
        f.body = body;
    });
    accepted
}

fn effects(pushes: usize, creates: usize) {
    REMOTE_IO.with(|io| {
        let f = io.borrow();
        assert_eq!((f.pushes, f.creates), (pushes, creates));
    });
}

async fn recover(a: &Ax, job: Job) {
    let id = job.id;
    crate::coordination::tests::conflict_after_intent(a);
    let before = now();
    Box::pin(go(a, id, "local")).await;
    effects(0, 0);
    crate::coordination::tests::assert_not_sent(a);
    let unchanged = a.db.try_jg(id).unwrap().unwrap();
    assert_eq!(unchanged.st, "submit");
    assert_eq!(unchanged.d["private_approval"], job.d["private_approval"]);
    assert!(unchanged.d.get("fix_push_intent").is_none());
    assert!(load_submit_publication(&a.db, &unchanged)
        .unwrap()
        .is_none());
    let delay =
        a.db.one(
            "select retry_after,retry_reason from job_schedule where job=?",
            pa![id],
        )
        .unwrap();
    assert!(
        delay["retry_reason"]
            .as_str()
            .is_some_and(|s| s.contains("Shared operation intent unconfirmed")),
        "{delay}"
    );
    let due = delay["retry_after"].as_i64().unwrap();
    assert!(due >= before + 30_000);
    assert_eq!(
        a.db.0
            .lock()
            .unwrap()
            .execute(
                "update job_schedule set retry_after=0 where job=? and retry_after=?",
                rusqlite::params![id, due],
            )
            .unwrap(),
        1
    );
    let started = now();
    Box::pin(go(a, id, "local")).await;
    let retry =
        a.db.one(
            "select retry_after,retry_reason from job_schedule where job=?",
            pa![id],
        )
        .unwrap();
    assert!(
        retry["retry_reason"]
            .as_str()
            .is_some_and(|s| s.contains("Push confirmation unavailable")),
        "{retry}"
    );
    assert!(retry["retry_after"].as_i64().unwrap() >= started + 30_000);
    effects(1, 0);
    let mut resumed = a.db.jg(id).unwrap();
    assert_eq!(resumed.st, "submit");
    assert_eq!(resumed.d["deferred_checkpoint"], "submit");
    assert_eq!(resumed.d["private_approval"], job.d["private_approval"]);
    let intent = resumed.d["fix_push_intent"].clone();
    assert!(intent.is_object());
    assert_eq!(
        intent["publication"]["head_sha"],
        resumed.d["private_rewritten_head"]
    );
    REMOTE_IO.with(|io| {
        let f = io.borrow();
        let head = git(
            &f.repo,
            &["rev-parse", "--verify", &format!("refs/heads/{}", f.branch)],
        );
        assert_eq!(resumed.d["private_rewritten_head"], head);
        assert_eq!(
            resumed.d["ci_tree"],
            git(&f.repo, &["rev-parse", &format!("{head}^{{tree}}")])
        );
        assert_eq!(f.base, git(&f.repo, &["rev-parse", &format!("{head}^")]));
    });
    REMOTE_IO.with(|io| io.borrow_mut().stale = true);
    assert!(submit(a, &mut resumed).await.is_err());
    effects(1, 0);
    REMOTE_IO.with(|io| io.borrow_mut().stale = false);
    let intact = a.db.jg(id).unwrap();
    for (field, invalid) in [("body", "unapproved body"), ("title", "other title")] {
        let mut changed = intact.clone();
        changed.d["fix_push_intent"][field] = json!(invalid);
        state(a, &mut changed, "submit");
        let denial = submit(a, &mut changed).await;
        assert!(
            matches!(denial, Err(X::Defer(_))),
            "accepted changed {field}"
        );
        effects(1, 0);
        assert_eq!(a.db.jg(id).unwrap().d, changed.d);
    }
    a.db.jset(id, &[("d", intact.d.clone())]);
    for (topic, reason) in [
        (Topic::External, "branch activity"),
        (Topic::Moved, "topic unconfirmed"),
    ] {
        REMOTE_IO.with(|io| io.borrow_mut().topic = topic);
        let mut current = a.db.jg(id).unwrap();
        let result = submit(a, &mut current).await;
        assert!(
            matches!(&result,Err(X::Defer(m)) if m.contains(reason)),
            "{result:?}"
        );
        effects(1, 0);
        assert!(load_submit_publication(&a.db, &current).unwrap().is_none());
    }
    REMOTE_IO.with(|io| {
        let mut f = io.borrow_mut();
        let reference = format!("refs/heads/{}", f.branch);
        git(
            &f.repo,
            &[
                "update-ref",
                &reference,
                &intact.s("private_rewritten_head"),
                &f.base,
            ],
        );
        f.topic = Topic::Owned;
    });
    crate::coordination::tests::conflict_after_intent(a);
    let mut unconfirmed = a.db.jg(id).unwrap();
    let denied = submit(a, &mut unconfirmed).await;
    assert!(
        matches!(&denied,Err(X::Defer(m)) if m.contains("Shared operation intent unconfirmed")),
        "{denied:?}"
    );
    crate::coordination::tests::assert_not_sent(a);
    effects(1, 0);
    assert!(load_submit_publication(&a.db, &unconfirmed)
        .unwrap()
        .is_none());
    assert_eq!(a.db.jg(id).unwrap().d["fix_push_intent"], intent);
    let mut resumed = a.db.jg(id).unwrap();
    let response = submit(a, &mut resumed).await;
    assert!(
        matches!(&response,Err(X::Defer(m)) if m.contains("PR creation outcome uncertain")),
        "{response:?}"
    );
    effects(1, 1);
    REMOTE_IO.with(|io| io.borrow_mut().wrong_pr = true);
    let mut pending = a.db.jg(id).unwrap();
    assert!(submit(a, &mut pending).await.is_err());
    effects(1, 1);
    REMOTE_IO.with(|io| io.borrow_mut().wrong_pr = false);
    let mut pending = a.db.jg(id).unwrap();
    let (url, number) = submit(a, &mut pending).await.unwrap();
    assert_eq!(number, NUMBER);
    assert_eq!(url, submitted_pr_url(REPO, NUMBER));
    finish_submit_job(&a.db, &pending, &url, number).unwrap();
    assert_eq!(a.db.jg(id).unwrap().st, "done");
    effects(1, 1);
    eprintln!("Private publication fixture confirmed one Git push and one simulated PR creation");
}

struct AfterCall {
    marker: PathBuf,
    count: u64,
}

impl AfterCall {
    fn reached(&self) -> bool {
        call_count(&self.marker) >= self.count
    }
}

fn call_count(path: &Path) -> u64 {
    match std::fs::metadata(path) {
        Ok(meta) => meta.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => panic!("provider marker failed: {e}"),
    }
}

struct Provider {
    root: PathBuf,
    _program: crate::test_support::EnvVarGuard,
}

impl Provider {
    fn new(a: &Ax) -> Self {
        let root = a.dd.parent().unwrap().to_path_buf();
        let executable = root.join(format!("apollo-fixture{}", std::env::consts::EXE_SUFFIX));
        let status = std::process::Command::new("rustc")
            .args([
                "--edition=2021",
                "-Dwarnings",
                "--crate-name",
                "apollo_fixture",
            ])
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/pipe/private_flow/fixture.rs"
            ))
            .arg("-o")
            .arg(&executable)
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(crate::sh::protected_executable(&executable));
        let _program =
            crate::test_support::EnvVarGuard::set("APOLLO_OFFICE_CLAUDE", executable.as_os_str());
        a.db.try_ks(
            "set",
            &json!({"md":{"guard":"cc:sonnet","hunter":"cc:sonnet","vet":"cc:sonnet",
                "repro":"cc:sonnet","repro2":"cc:sonnet"}}),
        )
        .unwrap();
        assert_eq!(a.md("guard"), "cc:sonnet");
        assert_eq!(a.md("hunter"), "cc:sonnet");
        assert_eq!(a.md("vet"), "cc:sonnet");
        Self { root, _program }
    }

    fn answer(&self, file: &str, value: &Value) {
        let data = json!({"type":"result","subtype":"success","is_error":false,
            "result":value.to_string(),"total_cost_usd":0.0,
            "usage":{"input_tokens":10,"output_tokens":5,
                     "cache_creation_input_tokens":0,"cache_read_input_tokens":0}});
        std::fs::write(self.root.join(file), data.to_string()).unwrap();
    }

    fn expected(&self, text: &str) {
        std::fs::write(self.root.join("expected"), text).unwrap();
    }

    fn calls(&self) -> u64 {
        call_count(&self.root.join("calls"))
    }

    fn after(&self, count: u64) -> AfterCall {
        AfterCall {
            marker: self.root.join("calls"),
            count,
        }
    }
}

pub(crate) fn approvals(a: &mut Ax) -> crate::routing::policy::tests::Fixture {
    let approvals = crate::routing::policy::tests::Fixture::new(a);
    approvals.write(
        "policy.json",
        &json!({
            "version":1,"instance":a.coordinator.as_ref().unwrap().instance(),
            "expires_at":crate::db::now()/1000+3600,
            "providers":[{"provider":"cc","model":"sonnet","access":"subscription"}]
        }),
    );
    approvals
}

#[tokio::test]
async fn guard_integrity_checks_the_complete_batch_before_starting_a_private_cli() {
    let _lock = crate::test_support::lock_provider_command_env().await;
    let ((mut a, _), _) = crate::coordination::tests::two_installations();
    let _approval = approvals(&mut a);
    let provider = Provider::new(&a);
    let text = "é".repeat(1750);
    provider.expected(&text);
    provider.answer("guard.json", &json!({"h0":{"inj":false}}));
    REMOTE_IO
        .scope(RefCell::new(Fixture::new(&a)), async {
            let check = |items| crate::wk::guard_repo(&a, items, "scout", REPO);
            let mut batch: Vec<_> = (0..10).map(|k| (format!("h{k}"), text.clone())).collect();
            batch.push(("h10".into(), format!("{text}x")));
            assert!(matches!(check(batch).await, Err(X::Defer(_))));
            assert_eq!(provider.calls(), 0);
            provider.answer("guard.json", &json!({"other":{"inj":false}}));
            let good = vec![("h0".into(), text.clone())];
            assert!(matches!(check(good.clone()).await, Err(X::E(_))));
            assert_eq!(provider.calls(), 1);
            provider.answer("guard.json", &json!({"h0":{"inj":false}}));
            let result = check(good).await.unwrap();
            assert_eq!(result["h0"]["inj"], false);
            assert_eq!(provider.calls(), 2);
            effects(0, 0);
        })
        .await;
}

fn no_finding(a: &Ax, id: i64, provider: &Provider, calls: u64) {
    assert_eq!(provider.calls(), calls);
    let observed = a.db.try_jg(id).unwrap().unwrap();
    assert_eq!(observed.st, "hunt");
    assert!(observed.d.get("hunter_result").is_none());
    assert!(observed.d.get("hunter_child").is_none());
    assert!(a
        .db
        .try_all("select id from jobs where kind='fix' and num=0", vec![])
        .unwrap()
        .is_empty());
    effects(0, 0);
}

async fn delayed_preflight(a: &Ax, job: &mut Job, provider: &Provider) {
    // Capture setup at its first command, before any reads can fail. The
    // supervisor uses its normal 15 s deadline against a real child process.
    a.db.run(
        "update rp set setup=? where full=?",
        pa![
            r#"printf x >> "$HOME/setup-calls""#.to_string(),
            REPO.to_string()
        ],
    );
    let id = job.id;
    assert!(record_ci_admission(a, REPO, "local", "", id, &[], || {}).unwrap());
    let start = now();
    crate::sh::private::tests::STALL_PNPM
        .scope((), Box::pin(go(a, id, "local")))
        .await;
    *job = a.db.try_jg(id).unwrap().unwrap();
    assert_eq!(job.st, "ready", "{}", job.why);
    assert_eq!(job.d["ir"], 1);
    assert_eq!(job.d["deferred_checkpoint"], "restart");
    assert_eq!(job.h(), "local");
    crate::sh::private::verify_job(a, job).unwrap();
    let scope = job.d["private_worker"].clone();
    assert!(scope.is_string());
    for name in ["private_source", "private_grant", "base", "br", "rp", "rs"] {
        assert!(job.d.get(name).is_none(), "{name}");
    }
    let retry = a.db.try_n("select retry_after from job_schedule where job=? and retry_reason='Private preflight timed out checking pnpm'", pa![id]).unwrap();
    assert!((start + 30_000..=now() + 30_000).contains(&retry));
    assert_eq!(provider.calls(), 0);
    effects(0, 0);
    ok(a, job, r#"test ! -e "$HOME/setup-calls""#, 30)
        .await
        .unwrap();
    // Advance only this fixture's persisted deadline. Re-enter real admission
    // and preparation, with the original worker and a new source observation.
    a.db.run("update job_schedule set retry_after=1 where job=?", pa![id]);
    assert!(record_ci_admission(a, REPO, "local", "", id, &[], || {}).unwrap());
    Box::pin(prep(a, job)).await.unwrap();
    assert_eq!(job.d["private_worker"], scope);
    assert_eq!(
        ok(a, job, r#"cat "$HOME/setup-calls""#, 30).await.unwrap(),
        "x"
    );
    a.db.run("update rp set setup='' where full=?", pa![REPO.to_string()]);
    assert_eq!(provider.calls(), 0);
    effects(0, 0);
    eprintln!("Private preflight confirmed real pnpm deadline, pinned admission and one setup after recovery");
}

async fn discoveries(a: &Ax, provider: &Provider) {
    let row = json!({"title":"File mismatch","desc":"Unexpected value","where":"value","proof":"Comparison failed"});
    provider
        .expected("File mismatch\n\nUnexpected value\n\nWhere: value\nProof: Comparison failed");
    provider.answer("hunter.json", &json!({"finds":[row]}));
    provider.answer("guard.json", &json!({"h0":{"inj":false}}));

    let id = a.db.queue_hunter(REPO).unwrap().unwrap();
    let mut job = a.db.try_jg(id).unwrap().unwrap();
    job.d["h"] = json!("local");
    state(a, &mut job, "ready");
    let grant = crate::repository::Grant::for_job(&a.db, &job)
        .await
        .unwrap();
    crate::coordination::ensure_job(a, &grant, &job)
        .await
        .unwrap();
    Box::pin(delayed_preflight(a, &mut job, provider)).await;
    assert_eq!(provider.calls(), 0);

    // Keep the commit unchanged. Only the authenticated activity actor changes
    // after Hunter and, independently, after Guard has answered.
    for calls in [1, 3] {
        REMOTE_IO.with(|io| {
            let mut f = io.borrow_mut();
            f.revoke_after = Some(provider.after(calls));
            f.revoked.set(false);
        });
        let result = Box::pin(hunt(a, &mut job)).await;
        assert!(matches!(result, Err(X::Defer(_))), "{result:?}");
        REMOTE_IO.with(|io| {
            let mut f = io.borrow_mut();
            assert!(f.revoked.get());
            f.revoke_after = None;
        });
        no_finding(a, id, provider, calls);
    }

    let mut oversized = row.clone();
    oversized["proof"] = json!("é".repeat(1750));
    provider.answer("hunter.json", &json!({"finds":[oversized]}));
    assert!(
        matches!(Box::pin(hunt(a, &mut job)).await, Err(X::E(msg)) if msg.starts_with("Hunter:"))
    );
    no_finding(a, id, provider, 4);
    provider.answer("hunter.json", &json!({"finds":[row]}));
    provider.answer("guard.json", &json!({"h1":{"inj":false}}));
    assert!(
        matches!(Box::pin(hunt(a, &mut job)).await, Err(X::E(msg)) if msg.starts_with("Guard"))
    );
    no_finding(a, id, provider, 6);
    provider.answer("guard.json", &json!({"h0":{"inj":true}}));
    assert_eq!(Box::pin(hunt(a, &mut job)).await.unwrap(), 0);
    assert_eq!(provider.calls(), 8);
    assert!(finish_hunter_tx(a, &job, 0).unwrap());
    assert!(findings::history(&a.db, &grant).unwrap().is_empty());
    clean(a, &job).await;
    effects(0, 0);

    provider.answer("guard.json", &json!({"h0":{"inj":false}}));
    let next = a.db.queue_hunter(REPO).unwrap().unwrap();
    Box::pin(go(a, next, "local")).await;
    let parent = a.db.try_jg(next).unwrap().unwrap();
    assert_eq!(
        parent.st, "done",
        "Hunter state {}: {}",
        parent.st, parent.why
    );
    assert_eq!(parent.d["hunter_result"], 1);
    let child_id = parent.d["hunter_child"]["job"].as_i64().unwrap();
    let child = a.db.try_jg(child_id).unwrap().unwrap();
    assert_eq!(child.st, "vet");
    assert_eq!(
        child.d["body"],
        "Unexpected value\n\nWhere: value\nProof: Comparison failed"
    );
    findings::verify(&a.db, &grant, &child).unwrap();
    assert_eq!(provider.calls(), 10);
    Box::pin(go(a, next, "local")).await;
    assert_eq!(provider.calls(), 10);
    assert_eq!(findings::history(&a.db, &grant).unwrap().len(), 1);
    effects(0, 0);
    eprintln!(
        "Private Hunter confirmed source rechecks, exact Guard input and one durable finding"
    );
}

pub(crate) async fn publication(a: &Ax, peer: &Ax) {
    REMOTE_IO
        .scope(RefCell::new(Fixture::new(a)), async {
            assert_eq!(crate::coordination::claim_issue(a, REPO, 3).await, Ok(true));
            assert_eq!(
                crate::coordination::claim_issue(peer, REPO, 3).await,
                Ok(false)
            );
            assert_eq!(
                crate::coordination::claim_issue(peer, REPO, 4).await,
                Ok(true)
            );
            let _lock = crate::test_support::lock_provider_command_env().await;
            let provider = Provider::new(a);
            Box::pin(discoveries(a, &provider)).await;
            Box::pin(actions::checkout(a, &provider)).await;
            let checked = Box::pin(checked_checkout(a, &provider)).await;
            let approved = Box::pin(decide(a, checked)).await;
            effects(0, 0);
            Box::pin(recover(a, approved)).await;
        })
        .await;
}
