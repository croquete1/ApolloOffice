//! Shared owner and object verification before reading or executing repository content.
use crate::github_http::{Api, Error, GitHub, Page, Result};
use crate::repository::Grant;
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod activity;
pub(crate) mod closure;
mod graphql;
mod issue;
pub(crate) mod merge;
pub(crate) mod publication;
mod receipt;
pub(crate) mod reviews;
pub(crate) use activity::oid;
pub(crate) use issue::{issue, thread};
pub(crate) use receipt::{observe, Target};

pub(crate) fn positive(v: &Value) -> Result<i64> {
    v.as_i64().filter(|n| *n > 0).ok_or(Error::Invalid)
}

pub(crate) fn branch_segment(value: &str) -> Result<String> {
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

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Head {
    pub(crate) branch: String,
    pub(crate) sha: String,
}

// GitHub signs web commits under its own committer identity. The author,
// push and triggering actor must still be the approved user.
pub(crate) fn trusted_commit(grant: &Grant, commit: &Value) -> bool {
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
        if grant.private() {
            activity::default_update(api, grant, target, commit, None).await?;
        }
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
    if !grant.pull_request(&detail, n)
        || detail["merge_commit_sha"] != *sha
        || detail["merged"] != true
        || !grant.owner(&detail["merged_by"])
        || detail["base"]["ref"] != target.branch
        || detail["head"]["sha"] != pr["head"]["sha"]
    {
        return Err(Error::Revoked);
    }
    members(api, grant, n, &detail).await?;
    if grant.private() {
        let base = activity::oid(&detail["base"]["sha"])?;
        let source = topic(grant, n, &detail)?;
        if source.branch == target.branch || detail["state"] != "closed" {
            return Err(Error::Revoked);
        }
        activity::topic(api, grant, &source, true).await?;
        activity::default_update(api, grant, target, commit, Some(base)).await?;
    }
    Ok(())
}

async fn members(api: &mut impl Api, grant: &Grant, n: i64, detail: &Value) -> Result<()> {
    let count = positive(&detail["commits"])?;
    if count > 100 {
        return Err(Error::Invalid);
    }
    let full = &grant.full;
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
        let trusted = if grant.private() {
            activity::oid(&member["sha"]).is_ok() && activity::author(grant, member)
        } else {
            trusted_commit(grant, member)
        };
        if !keys.insert(oid)
            || !trusted
            || member["url"] != format!("https://api.github.com/repos/{full}/commits/{oid}")
        {
            return Err(Error::Revoked);
        }
    }
    Ok(())
}

async fn identity(api: &mut impl Api, grant: &Grant) -> Result<crate::gh::OwnedRepository> {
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
    Ok(identity)
}

async fn branch(api: &mut impl Api, grant: &Grant, branch: String) -> Result<(Head, Value)> {
    let full = &grant.full;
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
    Ok((target, row))
}

pub(crate) async fn head(api: &mut impl Api, grant: &Grant) -> Result<Head> {
    let name = identity(api, grant).await?.default_branch;
    let (target, row) = branch(api, grant, name).await?;
    associated(api, grant, &target, &row["commit"]).await?;
    Ok(target)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    pub(crate) base: Head,
    pub(crate) topic: Option<Head>,
}

pub(crate) struct Verified {
    pub(crate) snapshot: Snapshot,
    pub(crate) pull: Option<Value>,
}

fn topic(grant: &Grant, number: i64, row: &Value) -> Result<Head> {
    if !grant.pull_request(row, number) {
        return Err(Error::Revoked);
    }
    let branch = row["head"]["ref"].as_str().ok_or(Error::Invalid)?;
    branch_segment(branch)?;
    Ok(Head {
        branch: branch.into(),
        sha: activity::oid(&row["head"]["sha"])?.to_owned(),
    })
}

pub(crate) fn same_target(before: &Value, after: &Value) -> bool {
    ["number", "state", "updated_at", "title", "body"]
        .into_iter()
        .all(|key| before.get(key).is_some() && before[key] == after[key])
        && ["head", "base"].into_iter().all(|side| {
            ["ref", "sha"]
                .into_iter()
                .all(|key| before[side][key].is_string() && before[side][key] == after[side][key])
        })
}

// The list API may only supply a subset of the detail object. When
// comparing two detail reads, preserve both field presence and value.
fn same_pull(before: &Value, after: &Value) -> bool {
    same_target(before, after)
        && [
            "id",
            "url",
            "html_url",
            "issue_url",
            "comments",
            "review_comments",
            "merged",
            "merged_at",
            "merged_by",
            "commits",
        ]
        .iter()
        .all(|key| before.get(*key) == after.get(*key))
}

async fn inspect(api: &mut impl Api, grant: &Grant, number: Option<i64>) -> Result<Verified> {
    let base = head(api, grant).await?;
    let Some(n) = number else {
        return Ok(Verified {
            snapshot: Snapshot { base, topic: None },
            pull: None,
        });
    };
    if n <= 0 {
        return Err(Error::Invalid);
    }
    let path = format!("repos/{}/pulls/{n}", grant.full);
    let initial = api.get(&path).await?;
    let source = topic(grant, n, &initial)?;
    let open = match initial["state"].as_str() {
        Some("open") if initial["merged"] == false => true,
        Some("closed")
            if initial["merged"] == false
                || (initial["merged"] == true && grant.owner(&initial["merged_by"])) =>
        {
            false
        }
        _ => return Err(Error::Revoked),
    };
    if initial["base"]["ref"] != base.branch
        || source.branch == base.branch
        || (open && initial["base"]["sha"] != base.sha)
        || activity::oid(&initial["base"]["sha"]).is_err()
        || !initial["title"].is_string()
        || !initial
            .get("body")
            .is_some_and(|b| b.is_null() || b.is_string())
        || !initial["updated_at"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    {
        return Err(Error::Revoked);
    }
    members(api, grant, n, &initial).await?;
    activity::topic(api, grant, &source, !open).await?;
    let current = api.get(&path).await?;
    if topic(grant, n, &current)? != source || !same_pull(&initial, &current) {
        return Err(Error::Revoked);
    }
    Ok(Verified {
        snapshot: Snapshot {
            base,
            topic: Some(source),
        },
        pull: Some(current),
    })
}

#[derive(Clone, Copy)]
enum Access<'a> {
    Active(Option<i64>),
    Dispatch(&'a (dyn Fn() -> bool + Sync)),
    Receipt(&'a crate::coordination::Receipt<'a>),
}

struct Bound<'a, T> {
    db: &'a crate::db::Db,
    grant: &'a Grant,
    access: Access<'a>,
    api: T,
}

impl<T: Api + Send> Api for Bound<'_, T> {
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
        guarded_read(&mut self.api, self.db, path, page, || match self.access {
            Access::Active(job) => self.grant.current(self.db, job),
            Access::Dispatch(authorized) => authorized(),
            Access::Receipt(receipt) => receipt.readable(),
        })
        .await
    }
}

pub(crate) async fn guarded_read(
    api: &mut (impl Api + Send),
    db: &crate::db::Db,
    path: &str,
    page: Page,
    current: impl Fn() -> bool + Send,
) -> Result<Value> {
    guarded_request(db, current, || api.get_page(path, page)).await
}

async fn guarded_request<F: std::future::Future<Output = Result<Value>> + Send>(
    db: &crate::db::Db,
    current: impl Fn() -> bool + Send,
    send: impl FnOnce() -> F + Send,
) -> Result<Value> {
    let result = checked_request(
        db,
        move || current().then_some(()).ok_or(Error::Revoked),
        send,
    )
    .await;
    if let Err(Error::Quota(until)) = result {
        crate::actions::pause(db, until)?;
    }
    result
}

// Polling and job verification persist rate limits in their callers. Both
// must recheck the same local authorization around each individual request.
pub(crate) async fn checked_read(
    api: &mut (impl Api + Send),
    db: &crate::db::Db,
    path: &str,
    page: Page,
    current: impl Fn() -> Result<()> + Send,
) -> Result<Value> {
    checked_request(db, current, || api.get_page(path, page)).await
}

async fn checked_request<F: std::future::Future<Output = Result<Value>> + Send>(
    db: &crate::db::Db,
    current: impl Fn() -> Result<()> + Send,
    send: impl FnOnce() -> F + Send,
) -> Result<Value> {
    current()?;
    crate::actions::quota_ready(db)?;
    let value = send().await?;
    current()?;
    crate::actions::quota_ready(db)?;
    Ok(value)
}

async fn operator<'a>(
    db: &'a crate::db::Db,
    grant: &'a Grant,
    job: Option<i64>,
    limit: u32,
) -> std::result::Result<Bound<'a, GitHub>, String> {
    if !grant.private() || !grant.current(db, job) {
        return Err("Private authorization unavailable".into());
    }
    crate::actions::quota_ready(db).map_err(|_| "GitHub requests suspended")?;
    let api = GitHub::operator(limit)
        .await
        .map_err(|_| "GitHub credential unavailable")?;
    Ok(Bound {
        db,
        grant,
        access: Access::Active(job),
        api,
    })
}

pub(crate) async fn verified_identity(
    db: &crate::db::Db,
    grant: &Grant,
    job: Option<i64>,
) -> std::result::Result<crate::gh::OwnedRepository, String> {
    let mut bound = operator(db, grant, job, 2).await?;
    identity(&mut bound, grant)
        .await
        .map_err(|_| "Repository identity or approval changed".into())
}

// Recovery may observe a closed PR, without authorizing another publication.
pub(crate) async fn recovery_pr(
    db: &crate::db::Db,
    grant: &Grant,
    job: i64,
    number: i64,
) -> std::result::Result<(), String> {
    if number <= 0 {
        return Err("Invalid PR number".into());
    }
    let mut bound = operator(db, grant, Some(job), 3).await?;
    identity(&mut bound, grant)
        .await
        .map_err(|_| "Recovery identity unavailable")?;
    let row = bound
        .get(&format!("repos/{}/pulls/{number}", grant.full))
        .await
        .map_err(|_| "Recovery PR unavailable")?;
    if !grant.pull_request(&row, number) {
        return Err("PR author or source is not the approved repository owner".into());
    }
    Ok(())
}

const SOURCE_REQUESTS: u32 = 12;

pub(crate) async fn verified(
    db: &crate::db::Db,
    grant: &Grant,
    job: Option<i64>,
    number: Option<i64>,
) -> std::result::Result<Verified, String> {
    let mut bound = operator(db, grant, job, SOURCE_REQUESTS).await?;
    inspect(&mut bound, grant, number)
        .await
        .map_err(|_| "Repository activity, commits or approval not verified".into())
}

// A pushed fix has no PR yet. Validate its actor history before requesting
// a new pull, including on recovery of an existing branch.
pub(crate) async fn published_topic(
    db: &crate::db::Db,
    grant: &Grant,
    job: i64,
    target: &Head,
) -> std::result::Result<(), String> {
    let mut bound = operator(db, grant, Some(job), 3).await?;
    let owner = identity(&mut bound, grant)
        .await
        .map_err(|_| "Publication identity unavailable")?;
    if owner.default_branch == target.branch || !crate::db::valid_git_sha(&target.sha) {
        return Err("Publication target changed".into());
    }
    activity::topic(&mut bound, grant, target, false)
        .await
        .map_err(|_| "Publication branch activity or approval not verified".into())
}

// GET /pulls/n/files follows a moving branch. Bind both ends of a private
// comparison before reading any file metadata or associated patches.
async fn comparison(api: &mut impl Api, grant: &Grant, detail: &Value) -> Result<Value> {
    let full = &grant.full;
    let n = positive(&detail["number"])?;
    let base = activity::oid(&detail["base"]["sha"])?;
    let head = activity::oid(&detail["head"]["sha"])?;
    let count = positive(&detail["commits"])?;
    let files = detail["changed_files"].as_u64().ok_or(Error::Invalid)?;
    if !grant.private()
        || !grant.pull_request(detail, n)
        || detail["state"] != "open"
        || count > 100
        || files > 300
        || base == head
    {
        return Err(Error::Invalid);
    }
    let route = format!("repos/{full}/compare/{base}...{head}");
    let result = api.get(&format!("{route}?per_page=100&page=1")).await?;
    let merge = activity::oid(&result["merge_base_commit"]["sha"])?;
    let behind = result["behind_by"].as_u64().ok_or(Error::Invalid)?;
    let rows = result["commits"].as_array().ok_or(Error::Invalid)?;
    let mut seen = std::collections::BTreeSet::new();
    if result["url"] != format!("https://api.github.com/{route}")
        || result["base_commit"]["sha"] != base
        || result["total_commits"] != count
        || result["ahead_by"] != count
        || rows.len() != count as usize
        || !matches!(
            (result["status"].as_str(), behind, merge == base),
            (Some("ahead"), 0, true) | (Some("diverged"), 1.., false)
        )
        || rows.last().is_none_or(|row| row["sha"] != head)
        || result["files"]
            .as_array()
            .is_none_or(|list| list.len() as u64 != files)
    {
        return Err(Error::Invalid);
    }
    for row in rows {
        let id = activity::oid(&row["sha"])?;
        if !seen.insert(id)
            || id == base
            || id == merge
            || !activity::author(grant, row)
            || row["url"] != format!("https://api.github.com/repos/{full}/commits/{id}")
        {
            return Err(Error::Revoked);
        }
    }
    Ok(result)
}

async fn compare(api: &mut impl Api, grant: &Grant, detail: &Value) -> Result<Vec<Value>> {
    let mut result = comparison(api, grant, detail).await?;
    match result["files"].take() {
        Value::Array(rows) => Ok(rows),
        _ => Err(Error::Invalid),
    }
}

pub(crate) async fn files(
    db: &crate::db::Db,
    grant: &Grant,
    detail: &Value,
) -> std::result::Result<Vec<Value>, String> {
    let mut api = operator(db, grant, None, 1).await?;
    compare(&mut api, grant, detail)
        .await
        .map_err(|_| "PR comparison incomplete or unverified".into())
}

#[cfg(test)]
mod tests;
