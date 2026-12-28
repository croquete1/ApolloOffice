//! Inventory of suites, their latest runs, and commit status contexts.
use crate::{
    github_http::{Api, CommitFeed, Error, Page, Result, COMMIT_PAGE_SIZE},
    origin::{issue, positive, Grant, Value},
    sh::CountedPages,
};
use std::collections::{BTreeMap, BTreeSet};

// GitHub's check-runs-by-ref endpoint only searches the newest 1,000 suites.
const SUITES_PER_REF: usize = 1_000;

async fn feed(api: &mut impl Api, grant: &Grant, head: &str, feed: CommitFeed) -> Result<Value> {
    let repo = &grant.full;
    let path = format!("repos/{repo}/commits/{head}/{}", feed.segment());
    let mut list = CountedPages::new(feed.field(), (feed == CommitFeed::Status).then_some(head));
    for number in 1..=issue::MAX_PAGES as usize {
        let page = api
            .get_page(
                &format!("{path}?per_page={COMMIT_PAGE_SIZE}&page={number}"),
                Page::Checks {
                    repository: grant.repository_id,
                    feed,
                    number,
                },
            )
            .await?;
        let count = issue::size(&page["total_count"])?;
        let rows = page[feed.field()].as_array().ok_or(Error::Invalid)?;
        let remaining = count
            .checked_sub((number - 1) * COMMIT_PAGE_SIZE)
            .ok_or(Error::Invalid)?;
        if rows.len() != remaining.min(COMMIT_PAGE_SIZE)
            || (feed == CommitFeed::Suites && count > SUITES_PER_REF)
            || (feed == CommitFeed::Status
                && (!grant.repository(&page["repository"])
                    || page["url"] != format!("https://api.github.com/{path}")))
        {
            return Err(Error::Invalid);
        }
        list.push(page).map_err(|_| Error::Invalid)?;
        if remaining <= COMMIT_PAGE_SIZE {
            return list
                .finish()
                .map(|(value, _)| value)
                .map_err(|_| Error::Invalid);
        }
    }
    Err(Error::Invalid)
}

fn source(row: &Value, repo: &str, head: &str, feed: CommitFeed) -> Result<(i64, i64)> {
    let id = positive(&row["id"])?;
    let segment = feed.segment();
    if row["head_sha"] != head
        || row["url"] != format!("https://api.github.com/repos/{repo}/{segment}/{id}")
        || row["status"] != "completed"
        || row["conclusion"] != "success"
    {
        return Err(Error::Revoked);
    }
    Ok((id, positive(&row["app"]["id"])?))
}

fn name(field: &Value) -> Result<&str> {
    field
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
        .ok_or(Error::Invalid)
}

// Preserve the observed identities across both reads. A missing run can
// never turn a previously populated feed into an approval with zero checks.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Evidence {
    suites: BTreeMap<i64, (i64, usize)>,
    runs: BTreeMap<i64, (i64, String)>,
    contexts: BTreeMap<i64, String>,
}

pub(super) async fn inventory(
    api: &mut impl Api,
    grant: &Grant,
    head: &str,
) -> Result<(Evidence, Value, Value)> {
    let mut evidence = Evidence::default();
    let suites = feed(api, grant, head, CommitFeed::Suites).await?;
    let repo = &grant.full;
    for row in suites["check_suites"].as_array().ok_or(Error::Invalid)? {
        let (id, app) = source(row, repo, head, CommitFeed::Suites)?;
        let count = issue::size(&row["latest_check_runs_count"])?;
        if !grant.repository(&row["repository"])
            || evidence.suites.insert(id, (app, count)).is_some()
        {
            return Err(Error::Revoked);
        }
    }
    let checks = feed(api, grant, head, CommitFeed::Runs).await?;
    let mut outstanding = evidence.suites.clone();
    for row in checks["check_runs"].as_array().ok_or(Error::Invalid)? {
        let (id, app) = source(row, repo, head, CommitFeed::Runs)?;
        let suite = positive(&row["check_suite"]["id"])?;
        let (expected, remaining) = outstanding.get_mut(&suite).ok_or(Error::Invalid)?;
        *remaining = remaining.checked_sub(1).ok_or(Error::Invalid)?;
        if *expected != app
            || evidence
                .runs
                .insert(id, (suite, name(&row["name"])?.into()))
                .is_some()
        {
            return Err(Error::Revoked);
        }
    }
    if outstanding.values().any(|(_, count)| *count != 0) {
        return Err(Error::Invalid);
    }
    let statuses = feed(api, grant, head, CommitFeed::Status).await?;
    let rows = statuses["statuses"].as_array().ok_or(Error::Invalid)?;
    if statuses["state"]
        != if rows.is_empty() {
            "pending"
        } else {
            "success"
        }
    {
        return Err(Error::Revoked);
    }
    let mut seen = BTreeSet::new();
    for row in rows {
        let id = positive(&row["id"])?;
        let context = name(&row["context"])?;
        if row["url"] != format!("https://api.github.com/repos/{repo}/statuses/{head}")
            || row["state"] != "success"
            || !seen.insert(context.to_lowercase())
            || evidence.contexts.insert(id, context.into()).is_some()
        {
            return Err(Error::Revoked);
        }
    }
    Ok((evidence, checks, statuses))
}
