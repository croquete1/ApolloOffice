//! Owner-only, outbound GitHub Actions polling. No log, artifact, step output
//! or workflow-supplied string is needed to reproduce a failed CI command.
use crate::app::Ax;
use crate::db::{now, Db};
use crate::github_http::{Api, Error, GitHub, Result};
use crate::repository::Grant;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

mod ledger;
#[cfg(test)]
mod tests;

const PAGE: usize = 50;
const PAGE_LIMIT: usize = 8;
const POLL_GAP_MS: i64 = 300_000;
const FAILURE_PAUSE_MS: i64 = 600_000;
const MAX_CALLS: u32 = 2 * PAGE_LIMIT as u32 + 14;
const SOURCE: &str = "GitHub Actions";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Failure {
    run: i64,
    attempt: i64,
    workflow: i64,
    sha: String,
    branch: String,
}

fn positive(v: &Value) -> Result<i64> {
    v.as_i64().filter(|n| *n > 0).ok_or(Error::Invalid)
}

fn branch_segment(value: &str) -> Result<String> {
    if value.is_empty()
        || value.len() > 255
        || value.starts_with('-')
        || value.contains("..")
        || value
            .split('/')
            .any(|p| p.is_empty() || p.starts_with('.') || p.ends_with('.') || p.ends_with(".lock"))
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return Err(Error::Invalid);
    }
    Ok(value.replace('/', "%2F"))
}

impl Failure {
    fn raw(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|_| Error::Invalid)
    }

    fn details(&self) -> Value {
        let title = format!(
            "GitHub Actions workflow {} failed on {}",
            self.workflow, self.sha
        );
        let body=format!("Run {}, attempt {} failed on the default branch at commit {}. Reproduce the failure using the configured repository checks.",self.run,self.attempt,self.sha);
        json!({"actions":self,"title":title,"body":body,
            "ext":{"src":SOURCE,"fp":format!("actions:{}:{}",self.run,self.attempt)}})
    }

    fn valid(&self) -> bool {
        self.run > 0
            && self.attempt > 0
            && self.workflow > 0
            && crate::db::valid_git_sha(&self.sha)
            && branch_segment(&self.branch).is_ok()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Head {
    branch: String,
    sha: String,
}

// GitHub signs web commits under its own committer identity. The author,
// push and triggering actor must still be the approved user.
fn trusted_commit(grant: &Grant, commit: &Value) -> bool {
    let signer = &commit["committer"];
    let proof = &commit["commit"]["verification"];
    grant.owner(&commit["author"])
        && (grant.owner(signer)
            || (signer["login"] == "web-flow"
                && signer["id"] == 19864447
                && proof["verified"] == true
                && proof["reason"] == "valid"
                && ["signature", "payload"]
                    .iter()
                    .all(|field| proof[*field].as_str().is_some_and(|s| !s.is_empty()))))
}

async fn associated(
    api: &mut impl Api,
    grant: &Grant,
    target: &Head,
    commit: &Value,
) -> Result<()> {
    let full = &grant.full;
    let sha = &target.sha;
    let related = api
        .get(&format!("repos/{full}/commits/{sha}/pulls?per_page=100"))
        .await?;
    let rows = related.as_array().ok_or(Error::Invalid)?;
    let parents = commit["parents"].as_array().ok_or(Error::Invalid)?;
    if rows.is_empty() && parents.len() <= 1 {
        return Ok(());
    }
    let [pr] = rows.as_slice() else {
        return Err(Error::Revoked);
    };
    let n = positive(&pr["number"])?;
    if !grant.pull_request(pr, n) || pr["merge_commit_sha"] != *sha {
        return Err(Error::Revoked);
    }
    let detail = api.get(&format!("repos/{full}/pulls/{n}")).await?;
    let count = positive(&detail["commits"])?;
    if !grant.pull_request(&detail, n)
        || detail["merge_commit_sha"] != *sha
        || detail["merged"] != true
        || !grant.owner(&detail["merged_by"])
        || detail["base"]["ref"] != target.branch
        || detail["head"]["sha"] != pr["head"]["sha"]
        || count > 100
    {
        return Err(Error::Revoked);
    }
    let values = api
        .get(&format!("repos/{full}/pulls/{n}/commits?per_page=100"))
        .await?;
    let members = values.as_array().ok_or(Error::Invalid)?;
    let mut keys = std::collections::BTreeSet::new();
    if members.len() != count as usize
        || members
            .last()
            .is_none_or(|last| last["sha"] != detail["head"]["sha"])
    {
        return Err(Error::Invalid);
    }
    for member in members {
        let oid = member["sha"]
            .as_str()
            .filter(|s| crate::db::valid_git_sha(s))
            .ok_or(Error::Invalid)?;
        if !keys.insert(oid)
            || !trusted_commit(grant, member)
            || member["url"] != format!("https://api.github.com/repos/{full}/commits/{oid}")
        {
            return Err(Error::Revoked);
        }
    }
    Ok(())
}

async fn head(api: &mut impl Api, grant: &Grant) -> Result<Head> {
    let full = &grant.full;
    let user = api.get("user").await?;
    if !grant.owner(&user) {
        return Err(Error::Revoked);
    }
    let repo = api.get(&format!("repos/{full}")).await?;
    let identity = crate::gh::owned_repository(full, &user, &repo).map_err(|_| Error::Revoked)?;
    if !grant.matches(&identity) {
        return Err(Error::Revoked);
    }
    let branch = identity.default_branch;
    let encoded = branch_segment(&branch)?;
    let row = api.get(&format!("repos/{full}/branches/{encoded}")).await?;
    let sha = row["commit"]["sha"]
        .as_str()
        .filter(|s| crate::db::valid_git_sha(s))
        .ok_or(Error::Invalid)?;
    if row["name"] != branch
        || row["commit"]["url"] != format!("https://api.github.com/repos/{full}/commits/{sha}")
        || !trusted_commit(grant, &row["commit"])
    {
        return Err(Error::Revoked);
    }
    let target = Head {
        branch,
        sha: sha.into(),
    };
    associated(api, grant, &target, &row["commit"]).await?;
    Ok(target)
}

fn failure(row: &Value, grant: &Grant, head: &Head) -> Result<Option<Failure>> {
    let run = positive(&row["id"])?;
    if row["event"] != "push"
        || row["head_branch"] != head.branch
        || row["head_sha"] != head.sha
        || row["head_commit"]["id"] != head.sha
        || row["status"] != "completed"
        || row["conclusion"] != "failure"
        || !grant.repository(&row["repository"])
        || row["url"]
            != format!(
                "https://api.github.com/repos/{}/actions/runs/{run}",
                grant.full
            )
    {
        return Err(Error::Invalid);
    }
    let f = Failure {
        run,
        attempt: positive(&row["run_attempt"])?,
        workflow: positive(&row["workflow_id"])?,
        sha: head.sha.clone(),
        branch: head.branch.clone(),
    };
    let origin = &row["head_repository"];
    positive(&origin["id"])?;
    if !origin["full_name"]
        .as_str()
        .is_some_and(crate::repository::valid_name)
    {
        return Err(Error::Invalid);
    }
    for actor in [&row["actor"], &row["triggering_actor"], &origin["owner"]] {
        positive(&actor["id"])?;
        if !actor["login"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && !s.chars().any(char::is_control))
        {
            return Err(Error::Invalid);
        }
    }
    let linked = row["pull_requests"].as_array().ok_or(Error::Invalid)?;
    if !grant.repository(origin)
        || !grant.owner(&row["actor"])
        || !grant.owner(&row["triggering_actor"])
        || !linked.is_empty()
    {
        return Ok(None);
    }
    Ok(Some(f))
}

async fn list(
    api: &mut impl Api,
    grant: &Grant,
    head: &Head,
) -> Result<BTreeMap<i64, Option<Failure>>> {
    let mut total = None;
    let mut runs = BTreeMap::new();
    let branch = branch_segment(&head.branch)?;
    for page in 1..=PAGE_LIMIT {
        let path=format!("repos/{}/actions/runs?event=push&status=failure&head_sha={}&branch={branch}&per_page={PAGE}&page={page}",grant.full,head.sha);
        let row = api.get(&path).await?;
        let n = row["total_count"]
            .as_u64()
            .filter(|n| *n <= (PAGE * PAGE_LIMIT) as u64)
            .ok_or(Error::Invalid)? as usize;
        let batch = row["workflow_runs"].as_array().ok_or(Error::Invalid)?;
        if total.replace(n).is_some_and(|prior| prior != n)
            || batch.len() != (n - runs.len()).min(PAGE)
        {
            return Err(Error::Invalid);
        }
        for item in batch {
            let id = positive(&item["id"])?;
            if runs.insert(id, failure(item, grant, head)?).is_some() {
                return Err(Error::Invalid);
            }
        }
        if n == runs.len() {
            return Ok(runs);
        }
    }
    Err(Error::Invalid)
}

async fn inventory(api: &mut impl Api, grant: &Grant) -> Result<(Head, Vec<Failure>)> {
    let target = head(api, grant).await?;
    let first = list(api, grant, &target).await?;
    if list(api, grant, &target).await? != first || head(api, grant).await? != target {
        return Err(Error::Revoked);
    }
    Ok((target, first.into_values().flatten().collect()))
}

pub(crate) use ledger::schema;
pub(crate) use ledger::{pause, quota_ready};

fn active(a: &Ax) -> bool {
    a.actions_poll && !a.inbound_reports && !a.hold("scout") && !a.drain.load(Ordering::SeqCst)
}

struct Scoped<'a, T> {
    app: &'a Ax,
    grant: &'a Grant,
    api: &'a mut T,
}

impl<T: Api + Send> Api for Scoped<'_, T> {
    async fn call(
        &mut self,
        method: reqwest::Method,
        path: &str,
        data: Option<Value>,
    ) -> Result<Value> {
        if method != reqwest::Method::GET
            || data.is_some()
            || !active(self.app)
            || !self.grant.current(&self.app.db, None)
        {
            return Err(Error::Revoked);
        }
        self.api.get(path).await
    }
}

async fn sync(a: &Ax, g: &Grant, scan: &ledger::Scan, api: &mut (impl Api + Send)) -> Result<()> {
    if !active(a) || !g.current(&a.db, None) {
        return Err(Error::Revoked);
    }
    let (observed, failures) = inventory(
        &mut Scoped {
            app: a,
            grant: g,
            api,
        },
        g,
    )
    .await?;
    let _guard = a.update_transition.lock().unwrap();
    if !active(a) {
        return Err(Error::Revoked);
    }
    ledger::record(&a.db, g, scan, &observed, &failures, now())?;
    crate::app::chg();
    Ok(())
}

async fn once(a: &Ax) -> Result<()> {
    if !active(a) {
        return Ok(());
    }
    let Some(repo) = ledger::next(&a.db, now())? else {
        return Ok(());
    };
    let grant = Grant::read(&a.db, &repo, None).map_err(|_| Error::Revoked)?;
    let scan = {
        let _guard = a.update_transition.lock().unwrap();
        if !active(a) {
            return Ok(());
        }
        ledger::reserve(&a.db, &grant, now())?
    };
    let Some(scan) = scan else {
        return Ok(());
    };
    let mut transport = GitHub::operator(MAX_CALLS).await?;
    sync(a, &grant, &scan, &mut transport).await?;
    promote(a, &grant, || GitHub::operator(8)).await
}

pub(crate) async fn poll(a: Ax) {
    loop {
        if let Err(error) = once(&a).await {
            if let Error::Quota(until) = error {
                if ledger::pause(&a.db, until).is_err() {
                    a.say(
                        "scout",
                        "GitHub Actions paused. Could not record API quota.",
                        None,
                    );
                    return;
                }
            }
            a.say(
                "scout",
                &format!("GitHub Actions scan deferred ({error:?})"),
                None,
            );
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

pub(crate) fn status(db: &Db, repo: &str) -> Result<Value> {
    let grant = Grant::read(db, repo, None).map_err(|_| Error::Revoked)?;
    ledger::status(db, &grant)
}

async fn verify_failure(api: &mut impl Api, g: &Grant, item: &Failure) -> Result<()> {
    let path = format!("repos/{}/actions/runs/{}", g.full, item.run);
    let observed = head(api, g).await?;
    if item.sha != observed.sha
        || item.branch != observed.branch
        || failure(&api.get(&path).await?, g, &observed)?.as_ref() != Some(item)
    {
        return Err(Error::Revoked);
    }
    Ok(())
}

pub(crate) fn recorded_job(
    db: &Db,
    g: &Grant,
    j: &crate::db::Job,
) -> std::result::Result<(), String> {
    ledger::job_source(db, g, j)
        .map(|_| ())
        .map_err(|_| "Invalid recorded job origin".to_string())
}

pub(crate) async fn verify_job(
    db: &Db,
    g: &Grant,
    j: &crate::db::Job,
) -> std::result::Result<(), String> {
    let Some(f) = ledger::job_source(db, g, j).map_err(|_| "Actions job origin unavailable")?
    else {
        return Ok(());
    };
    quota_ready(db).map_err(|_| "Actions requests suspended")?;
    let mut api = GitHub::operator(8)
        .await
        .map_err(|_| "Actions credential unavailable")?;
    if let Err(reason) = verify_failure(&mut api, g, &f).await {
        if let Error::Quota(until) = reason {
            ledger::pause(db, until).map_err(|_| "Actions quota storage unavailable")?;
        }
        return Err("Actions failure no longer verified".into());
    }
    if ledger::job_source(db, g, j).as_ref() != Ok(&Some(f)) || !g.current(db, Some(j.id)) {
        return Err("Actions source changed".into());
    }
    Ok(())
}

async fn promote<T: Api + Send, F: std::future::Future<Output = Result<T>>>(
    a: &Ax,
    g: &Grant,
    mut operator: impl FnMut() -> F,
) -> Result<()> {
    // Standalone polling is observation only. Private work additionally
    // needs a confirmed claim before it can enter the normal Guard/Vet path.
    let Some(c) = a.coordinator.as_ref() else {
        return Ok(());
    };
    for f in ledger::candidates(&a.db, g, now())? {
        if !active(a) {
            return Err(Error::Revoked);
        }
        let task = crate::coordination::Task::actions(g, f.run, f.attempt)?;
        match c.ensure(&a.db, g, &task).await {
            Ok(()) => {}
            Err(Error::Conflict) => continue,
            Err(error) => return Err(error),
        }
        quota_ready(&a.db)?;
        let mut api = operator().await?;
        verify_failure(
            &mut Scoped {
                app: a,
                grant: g,
                api: &mut api,
            },
            g,
            &f,
        )
        .await?;
        let id = {
            let _guard = a.update_transition.lock().unwrap();
            if !active(a) {
                return Err(Error::Revoked);
            }
            ledger::enqueue(&a.db, g, &f, now())?
        };
        a.say(
            "scout",
            &format!(
                "{} Actions run {} attempt {} queued for vetting",
                g.full, f.run, f.attempt
            ),
            Some(id),
        );
        crate::app::chg();
        crate::app::schedule_wake();
    }
    Ok(())
}
