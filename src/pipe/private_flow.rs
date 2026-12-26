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
    branch: String,
    body: String,
    stale: bool,
    lose_read: bool,
    wrong_pr: bool,
    topic: Topic,
}

tokio::task_local! { static REMOTE_IO: RefCell<Fixture>; }

fn git(repo: &Path, args: &[&str]) -> String {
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
    String::from_utf8(out.stdout).unwrap().trim().into()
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
            branch: String::new(),
            body: String::new(),
            stale: false,
            lose_read: true,
            wrong_pr: false,
            topic: Topic::Owned,
        }
    }

    fn actor(&self) -> Value {
        json!({"login":"croquete1","id":crate::coordination::OWNER})
    }

    fn repository(&self) -> Value {
        json!({"id":42,"full_name":REPO,"default_branch":"main","private":true,"archived":false,
          "fork":false,"disabled":false,"permissions":{"push":true},"owner":self.actor()})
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
            "user":self.actor(),"state":"open","title":TITLE,"body":self.body,
            "head":{"ref":self.branch,"sha":remote_head,"repo":self.repository()},
            "base":{"ref":"main","sha":self.base,"repo":self.repository()}});
        if self.wrong_pr {
            row["head"]["repo"]["id"] = json!(999);
        }
        row
    }

    fn get(&self, path: &str) -> Value {
        match path {
            "user" => self.actor(),
            "repos/croquete1/r" => self.repository(),
            "repos/croquete1/r/issues/3" => json!({"id":83,"user":self.actor(),"number":3,
                "state":"open","assignees":[],"comments":0,"title":"Fixture issue","body":"Expected result","labels":[],
                "repository_url":"https://api.github.com/repos/croquete1/r",
                "html_url":"https://github.com/croquete1/r/issues/3"}),
            "repos/croquete1/r/issues/3/comments?per_page=100"
            | "repos/croquete1/r/issues/3/timeline?per_page=100"
            | "repos/croquete1/r/pulls?state=all&sort=created&direction=asc&per_page=100" => {
                json!([])
            }
            "repos/croquete1/r/branches/main" => json!({"name":"main","commit":{
                "sha":self.base,"parents":[{"sha":self.parent}],"author":self.actor(),
                "committer":self.actor(),"commit":{"message":"approved"},
                "url":format!("https://api.github.com/repos/{REPO}/commits/{}",self.base)}}),
            "repos/croquete1/r/activity?ref=refs%2Fheads%2Fmain&direction=desc&per_page=1" => {
                let mut actor = self.actor();
                if self.stale {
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
            _ => panic!("unexpected fixture read {path}"),
        }
    }
}

pub(crate) fn api(method: &reqwest::Method, path: &str, data: Option<&Value>) -> Option<Value> {
    REMOTE_IO
        .try_with(|cell| {
            assert_eq!(method, &reqwest::Method::GET);
            assert!(data.is_none());
            cell.borrow().get(path)
        })
        .ok()
}

pub(crate) fn cli(args: &[&str], input: Option<&str>) -> Option<Result<String, (String, bool)>> {
    REMOTE_IO.try_with(|cell| {
        let mut f=cell.borrow_mut();
        match args {
            ["auth","token","--hostname","github.com"] => Ok(hex::encode(rand::random::<[u8;32]>())),
            ["api","rate_limit","--jq",".rate.remaining"] => Ok("4200".into()),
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

async fn checked_checkout(a: &Ax) -> Job {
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
    let mut job = a.db.try_jg(id).unwrap().unwrap();
    REMOTE_IO.with(|io| io.borrow_mut().stale = true);
    assert!(prep(a, &mut job).await.is_err());
    assert!(a.db.jg(id).unwrap().d.get("private_worker").is_none());
    REMOTE_IO.with(|io| io.borrow_mut().stale = false);
    prep(a, &mut job).await.unwrap();
    REMOTE_IO.with(|io| assert_eq!(job.d["base"], io.borrow().base));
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
            let checked = Box::pin(checked_checkout(a)).await;
            let approved = Box::pin(decide(a, checked)).await;
            effects(0, 0);
            Box::pin(recover(a, approved)).await;
        })
        .await;
}
