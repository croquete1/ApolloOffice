//! Private issue reads use one credential per operation. Recheck the grant and
//! quota between pages, then confirm the same issue before admitting its text.
use super::{identity, operator, positive, Api, Bound, Error, GitHub, Grant, Page, Result, Value};
use crate::db::Db;
use crate::github_http::COMMENTS_PER_PAGE;
use std::time::Duration;

pub(super) const MAX_PAGES: u32 = 100;
pub(super) const INVENTORY_TIMEOUT: Duration = Duration::from_secs(180);

async fn detail(api: &mut impl Api, grant: &Grant, number: i64) -> Result<Value> {
    let path = format!("repos/{}/issues/{number}", grant.full);
    let issue = api.get(&path).await?;
    if !grant.remote_issue(&issue, number)
        || issue
            .get("url")
            .is_some_and(|url| url != &format!("https://api.github.com/{path}"))
        || !matches!(issue["state"].as_str(), Some("open" | "closed"))
        || !issue["title"].is_string()
        || !matches!(issue.get("body"), Some(Value::String(_) | Value::Null))
        || !issue["labels"].is_array()
        || !issue["assignees"].is_array()
        || issue["comments"].as_u64().is_none()
    {
        return Err(Error::Revoked);
    }
    positive(&issue["id"])?;
    Ok(issue)
}

async fn start(api: &mut impl Api, grant: &Grant, number: i64) -> Result<Value> {
    identity(api, grant).await?;
    detail(api, grant, number).await
}

pub(crate) async fn issue(
    db: &Db,
    grant: &Grant,
    job: i64,
    number: i64,
) -> std::result::Result<Value, String> {
    if number <= 0 {
        return Err("Invalid issue number".into());
    }
    let mut bound = operator(db, grant, Some(job), 3).await?;
    start(&mut bound, grant, number)
        .await
        .map_err(|_| "Issue origin not authorized".into())
}

pub(crate) async fn thread(
    db: &Db,
    grant: &Grant,
    job: i64,
    number: i64,
) -> std::result::Result<(Value, Vec<Value>), String> {
    if number <= 0 {
        return Err("Invalid issue number".into());
    }
    let mut bound = operator(db, grant, Some(job), MAX_PAGES + 4).await?;
    tokio::time::timeout(INVENTORY_TIMEOUT, inventory(&mut bound, number))
        .await
        .map_err(|_| "Issue inventory timed out")?
        .map_err(|_| "Issue, comments or approval could not be verified".into())
}

pub(super) async fn inventory(
    api: &mut Bound<'_, GitHub>,
    issue: i64,
) -> Result<(Value, Vec<Value>)> {
    let grant = api.grant;
    let initial = start(api, grant, issue).await?;
    let comments = pages(api, issue, &initial).await?;
    if detail(api, grant, issue).await? != initial {
        return Err(Error::Revoked);
    }
    Ok((initial, comments))
}

pub(super) async fn pages(
    api: &mut Bound<'_, GitHub>,
    issue: i64,
    initial: &Value,
) -> Result<Vec<Value>> {
    let grant = api.grant;
    let count = initial["comments"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(Error::Invalid)?;
    let last = count.div_ceil(COMMENTS_PER_PAGE).max(1);
    if last > MAX_PAGES as usize {
        return Err(Error::Invalid);
    }
    api.api.limit_bytes(crate::sh::MAX_GH_STDOUT);
    let route = format!(
        "repos/{}/issues/{issue}/comments?per_page={COMMENTS_PER_PAGE}",
        grant.full
    );
    let mut comments = Vec::new();
    let mut previous = 0;
    for number in 1..=last {
        let response = if last == 1 {
            api.get(&route).await?
        } else {
            api.get_page(
                &format!("{route}&page={number}"),
                Page::IssueComments {
                    repository: grant.repository_id,
                    issue,
                    number,
                    last,
                },
            )
            .await?
        };
        let Value::Array(rows) = response else {
            return Err(Error::Invalid);
        };
        let expected = count - (number - 1) * COMMENTS_PER_PAGE;
        if rows.len() != expected.min(COMMENTS_PER_PAGE) {
            return Err(Error::Invalid);
        }
        // GitHub returns issue comments in ascending ID order. A duplicate
        // or a backwards step is an inconsistent inventory, even across pages.
        for row in rows {
            let id = positive(&row["id"])?;
            if id <= previous || !grant.owner(&row["user"]) {
                return Err(Error::Revoked);
            }
            previous = id;
            let human = grant
                .comment(&row, issue, true)
                .map_err(|_| Error::Invalid)?;
            // Generated replies are evidence of delivery only, never review input.
            if human || matches!(api.access, super::Access::Receipt(_)) {
                comments.push(row);
            }
        }
    }
    Ok(comments)
}
