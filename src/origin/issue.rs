//! Private issue reads use one credential per operation. Recheck the grant and
//! quota between pages, then confirm the same issue before admitting its text.
use super::{identity, operator, positive, Api, Bound, Error, GitHub, Grant, Page, Result, Value};
use crate::db::Db;
use crate::github_http::{Discussion, COMMENTS_PER_PAGE};
use std::time::Duration;

pub(super) const MAX_PAGES: u32 = 100;
pub(super) const INVENTORY_TIMEOUT: Duration = Duration::from_secs(180);

pub(super) async fn detail(api: &mut impl Api, grant: &Grant, number: i64) -> Result<Value> {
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
    let count = size(&initial["comments"])?;
    let receipt = matches!(api.access, super::Access::Receipt(_));
    let grant = api.grant;
    let mut nodes = std::collections::BTreeSet::new();
    visit(api, Discussion::Issues(issue), count, |row| {
        if receipt && !nodes.insert(super::publication::receipt_node(grant, issue, row)?.to_owned())
        {
            return Err(Error::Invalid);
        }
        Ok(true)
    })
    .await
}

pub(super) fn size(value: &Value) -> Result<usize> {
    value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n <= MAX_PAGES as usize * COMMENTS_PER_PAGE)
        .ok_or(Error::Invalid)
}

// The receipt observer needs generated replies as evidence. Active reads may
// validate these rows, but must never forward them as review instructions.
pub(super) async fn visit(
    api: &mut Bound<'_, GitHub>,
    feed: Discussion,
    count: usize,
    mut include: impl FnMut(&Value) -> Result<bool>,
) -> Result<Vec<Value>> {
    let grant = api.grant;
    let item = match feed {
        Discussion::Issues(n) | Discussion::Reviews(n) | Discussion::Inline(n) => n,
    };
    let last = count.div_ceil(COMMENTS_PER_PAGE).max(1);
    if last > MAX_PAGES as usize {
        return Err(Error::Invalid);
    }
    api.api.limit_bytes(crate::sh::MAX_GH_STDOUT);
    let route = format!(
        "repos/{}/{}?per_page={COMMENTS_PER_PAGE}",
        grant.full,
        feed.route()?
    );
    let mut comments = Vec::new();
    let mut previous = 0;
    for number in 1..=last {
        let response = if last == 1 {
            api.get(&route).await?
        } else {
            api.get_page(
                &format!("{route}&page={number}"),
                Page::Discussion {
                    repository: grant.repository_id,
                    feed,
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
        for row in rows {
            let id = positive(&row["id"])?;
            if !grant.owner(&row["user"]) {
                return Err(Error::Revoked);
            }
            // Issue and inline comments are ordered by ID. Reviews are
            // chronological and have their own duplicate and ordering check.
            if !matches!(feed, Discussion::Reviews(_)) && id <= previous {
                return Err(Error::Invalid);
            }
            previous = id;
            let human = grant
                .comment(&row, item, matches!(feed, Discussion::Issues(_)))
                .map_err(|_| Error::Invalid)?;
            if include(&row)? && (human || matches!(api.access, super::Access::Receipt(_))) {
                comments.push(row);
            }
        }
    }
    Ok(comments)
}
