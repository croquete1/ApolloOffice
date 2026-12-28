//! Owner-only, outbound GitHub Actions polling. No log, artifact, step output
//! or workflow-supplied string is needed to reproduce a failed CI command.
use crate::app::Ax;
use crate::db::{now, Db};
use crate::github_http::{Api, Error, GitHub, Page, Result};
#[cfg(test)]
use crate::origin::trusted_commit;
use crate::origin::{branch_segment, head, positive, Head};
use crate::repository::Grant;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

mod ledger;
#[cfg(test)]
pub(crate) mod tests;

const PAGE: usize = 50;
const PAGE_LIMIT: usize = 8;
const POLL_GAP_MS: i64 = 300_000;
const FAILURE_PAUSE_MS: i64 = 600_000;
const MAX_CALLS: u32 = 2 * PAGE_LIMIT as u32 + 14;
const MAX_PROMOTIONS_PER_SCAN: usize = 3;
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
    // Keep the 400-run ceiling and both observations. Fewer pages leave
    // room in the same API budget for private branch activity checks.
    let size = if grant.private() { PAGE * 2 } else { PAGE };
    for page in 1..=(PAGE_LIMIT * PAGE / size) {
        let path=format!("repos/{}/actions/runs?event=push&status=failure&head_sha={}&branch={branch}&per_page={size}&page={page}",grant.full,head.sha);
        let row = api
            .get_page(
                &path,
                Page::Runs {
                    repository: grant.repository_id,
                    number: page,
                    size,
                },
            )
            .await?;
        let n = row["total_count"]
            .as_u64()
            .filter(|n| *n <= (PAGE * PAGE_LIMIT) as u64)
            .ok_or(Error::Invalid)? as usize;
        let batch = row["workflow_runs"].as_array().ok_or(Error::Invalid)?;
        if total.replace(n).is_some_and(|prior| prior != n)
            || batch.len() != (n - runs.len()).min(size)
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

struct Scoped<'a, T, F> {
    db: &'a Db,
    current: F,
    api: &'a mut T,
}

impl<T: Api + Send, F: Fn() -> Result<()> + Send + Sync> Api for Scoped<'_, T, F> {
    async fn request(
        &mut self,
        method: reqwest::Method,
        path: &str,
        data: Option<Value>,
        page: Page,
    ) -> Result<Value> {
        if method != reqwest::Method::GET || data.is_some() {
            return Err(Error::Revoked);
        }
        crate::origin::checked_read(self.api, self.db, path, page, &self.current).await
    }
}

fn polling(a: &Ax) -> Result<()> {
    active(a).then_some(()).ok_or(Error::Revoked)
}

async fn sync(a: &Ax, g: &Grant, scan: &ledger::Scan, api: &mut (impl Api + Send)) -> Result<()> {
    sync_with_clock(a, g, scan, api, now).await
}

async fn sync_with_clock(
    a: &Ax,
    g: &Grant,
    scan: &ledger::Scan,
    api: &mut (impl Api + Send),
    clock: impl Fn() -> i64 + Send + Sync,
) -> Result<()> {
    let (observed, failures) = inventory(
        &mut Scoped {
            db: &a.db,
            current: || {
                polling(a)?;
                scan.reserved(&a.db, g, clock())
            },
            api,
        },
        g,
    )
    .await?;
    let _guard = a.update_transition.lock().unwrap();
    if !active(a) {
        return Err(Error::Revoked);
    }
    ledger::record(&a.db, g, scan, &observed, &failures, clock())?;
    crate::app::chg();
    Ok(())
}

pub(crate) async fn once(a: &Ax) -> Result<()> {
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
    polling(a)?;
    scan.reserved(&a.db, &grant, now())?;
    quota_ready(&a.db)?;
    let mut transport = GitHub::operator(MAX_CALLS).await?;
    sync(a, &grant, &scan, &mut transport).await?;
    promote(a, &grant, || GitHub::operator(9)).await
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

// Reconstruct only from the canonical failure ledger. Never use titles
// supplied by old report producers or mutable worker state.
pub(crate) fn history_title(db: &Db, g: &Grant, id: i64) -> rusqlite::Result<Option<String>> {
    let c = db.0.lock().unwrap();
    ledger::source(&c, g, id)
        .map(|row| {
            row.map(|item| {
                item.details()["title"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
        })
        .map_err(|_| rusqlite::Error::InvalidQuery)
}

pub(crate) fn recorded_job(
    db: &Db,
    g: &Grant,
    j: &crate::db::Job,
) -> std::result::Result<(), String> {
    ledger::recorded_source(&db.0.lock().unwrap(), g, j)
        .map(|_| ())
        .map_err(|_| "Invalid recorded job origin".to_string())
}

pub(crate) fn check_in(
    c: &rusqlite::Connection,
    g: &Grant,
    job: &crate::db::Job,
) -> rusqlite::Result<()> {
    ledger::active_source(c, g, job)
        .map(|_| ())
        .map_err(|_| rusqlite::Error::InvalidQuery)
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
    let mut api = GitHub::operator(9)
        .await
        .map_err(|_| "Actions credential unavailable")?;
    let mut scoped = Scoped {
        db,
        api: &mut api,
        current: || {
            if ledger::job_source(db, g, j)?.as_ref() != Some(&f) || !g.current(db, Some(j.id)) {
                return Err(Error::Revoked);
            }
            Ok(())
        },
    };
    if let Err(reason) = verify_failure(&mut scoped, g, &f).await {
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
    for _ in 0..MAX_PROMOTIONS_PER_SCAN {
        if !active(a) {
            return Err(Error::Revoked);
        }
        quota_ready(&a.db)?;
        let Some(item) = ledger::candidate(&a.db, g, now())? else {
            break;
        };
        let f = &item.failure;
        let claim = match c.claim_action(&a.db, g, f.run, f.attempt).await {
            Ok(claim) => claim,
            Err(Error::Conflict) => continue,
            Err(error) => return Err(error),
        };
        item.pending(&a.db, g, &claim, now())?;
        quota_ready(&a.db)?;
        let mut api = operator().await?;
        verify_failure(
            &mut Scoped {
                db: &a.db,
                current: || {
                    polling(a)?;
                    item.pending(&a.db, g, &claim, now())
                },
                api: &mut api,
            },
            g,
            f,
        )
        .await?;
        if !active(a) {
            return Err(Error::Revoked);
        }
        item.pending(&a.db, g, &claim, now())?;
        c.recheck(&a.db, g, &claim).await?;
        let id = {
            let _guard = a.update_transition.lock().unwrap();
            if !active(a) {
                return Err(Error::Revoked);
            }
            ledger::enqueue(&a.db, g, &item, &claim, now())?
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
