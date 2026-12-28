//! Pull-request discussion is one observation under one operator credential.
//! Recheck local authorization around each GET and reject partial inventories.
use super::{
    inspect, issue, oid, operator, positive, receipt, same_pull, Api, Bound, Error, GitHub, Grant,
    Page, Result, Value, SOURCE_REQUESTS,
};
use crate::clock::{remote_time, RemoteTime};
use crate::db::Db;
use crate::github_http::Discussion;
use std::collections::{BTreeMap, BTreeSet};

mod permissions;
pub(crate) use permissions::PusherScan;

fn expected_pull(grant: &Grant, n: i64, pull: &Value, view: &Value) -> bool {
    if view["state"] == "MERGED" {
        return crate::wk::merged_identity(grant, n, pull, view);
    }
    view["state"] == "OPEN"
        && pull["state"] == "open"
        && pull["merged"] == false
        && matches!(view.get("mergedAt"), Some(Value::Null))
        && pull["merged_at"].is_null()
        && view["number"] == n
        && grant.same_pr(pull, view)
        && view["updatedAt"] == pull["updated_at"]
        && view["title"] == pull["title"]
        && view["url"] == format!("https://github.com/{}/pull/{n}", grant.full)
        && view["url"] == pull["html_url"]
        && view["headRefOid"] == pull["head"]["sha"]
        && view["baseRefOid"] == pull["base"]["sha"]
        && view["headRefName"] == pull["head"]["ref"]
        && view["baseRefName"] == pull["base"]["ref"]
        && view["headRepositoryOwner"]["login"].is_string()
}

pub(super) fn time(value: &Value) -> Result<RemoteTime> {
    value
        .as_str()
        .and_then(|s| remote_time(s).ok())
        .ok_or(Error::Invalid)
}

pub(super) fn owner(row: &Value) -> Result<()> {
    // The caller independently checks the numerical ID and login.
    if row["author_association"] != "OWNER"
        || row["user"].get("type").is_some_and(|kind| kind != "User")
        || !row["performed_via_github_app"].is_null()
    {
        return Err(Error::Revoked);
    }
    Ok(())
}

pub(super) fn dated(row: &Value) -> Result<bool> {
    owner(row)?;
    if !row["body"].is_string() || time(&row["created_at"])? > time(&row["updated_at"])? {
        return Err(Error::Invalid);
    }
    Ok(true)
}

#[derive(Default)]
struct Reviews {
    submitted: BTreeMap<i64, bool>,
    requested: BTreeMap<String, i64>,
    nodes: BTreeSet<String>,
    last: Option<RemoteTime>,
    pending: bool,
}

impl Reviews {
    fn review(&mut self, row: &Value) -> Result<bool> {
        owner(row)?;
        let id = positive(&row["id"])?;
        let node = row["node_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
            .ok_or(Error::Invalid)?;
        if !self.nodes.insert(node.into())
            || !matches!(row.get("body"), Some(Value::String(_) | Value::Null))
        {
            return Err(Error::Invalid);
        }
        if !matches!(row.get("commit_id"), Some(Value::Null)) {
            oid(&row["commit_id"])?;
        }
        let visible = match row["state"].as_str() {
            Some("PENDING") if row["submitted_at"].is_null() => false,
            Some("APPROVED" | "CHANGES_REQUESTED" | "COMMENTED" | "DISMISSED") => {
                let at = time(&row["submitted_at"])?;
                if self.last.is_some_and(|last| last > at) {
                    return Err(Error::Invalid);
                }
                self.last = Some(at);
                true
            }
            _ => return Err(Error::Invalid),
        };
        if row["state"] == "CHANGES_REQUESTED" {
            self.requested.insert(node.to_string(), id);
        }
        self.pending |= !visible;
        if self.submitted.insert(id, visible).is_some() {
            return Err(Error::Invalid);
        }
        Ok(visible)
    }

    fn inline(&self, row: &Value) -> Result<bool> {
        dated(row)?;
        oid(&row["commit_id"])?;
        if !row["diff_hunk"].is_string()
            || !row["path"].as_str().is_some_and(|path| {
                !path.is_empty()
                    && !path.contains(char::is_control)
                    && !path.contains('\\')
                    && path
                        .split('/')
                        .all(|segment| !matches!(segment, "" | "." | ".."))
            })
        {
            return Err(Error::Invalid);
        }
        for field in ["line", "original_line"] {
            if !row[field].is_null() {
                positive(&row[field])?;
            }
        }
        match row.get("pull_request_review_id") {
            // A standalone legacy comment has no review. With pending drafts,
            // an unassociated comment cannot be safely assigned.
            Some(Value::Null) if !self.pending => Ok(true),
            Some(id) => self
                .submitted
                .get(&positive(id)?)
                .copied()
                .ok_or(Error::Invalid),
            None => Err(Error::Invalid),
        }
    }
}

async fn probe(api: &mut Bound<'_, GitHub>, n: i64) -> Result<(usize, Option<Value>)> {
    let path = format!("repos/{}/pulls/{n}/reviews?per_page=1", api.grant.full);
    let response = api
        .get_page(
            &path,
            Page::ReviewCount {
                repository: api.grant.repository_id,
                pull: n,
            },
        )
        .await?;
    // Only the HTTP validator constructs this pair. A pair on the wire is invalid.
    let (total, mut sample): (Value, Vec<Value>) =
        serde_json::from_value(response).map_err(|_| Error::Invalid)?;
    let count = issue::size(&total)?;
    if sample.len() != count.min(1) {
        return Err(Error::Invalid);
    }
    if let Some(first) = sample.first() {
        if !api.grant.owner(&first["user"]) {
            return Err(Error::Revoked);
        }
        api.grant
            .comment(first, n, false)
            .map_err(|_| Error::Invalid)?;
        Reviews::default().review(first)?;
    }
    Ok((count, sample.pop()))
}

pub(crate) struct Inventory {
    pub issues: Vec<Value>,
    pub reviews: Vec<Value>,
    pub inline: Vec<Value>,
    pub authorized: Vec<String>,
}

pub(crate) async fn read(
    db: &Db,
    grant: &Grant,
    number: i64,
    view: &Value,
) -> std::result::Result<Inventory, String> {
    if number <= 0 {
        return Err("Invalid private review number".into());
    }
    // Three REST feeds, the change-request permission connection, a
    // one-element count probe and the final pull confirmation.
    let mut api = operator(db, grant, None, SOURCE_REQUESTS + 4 * issue::MAX_PAGES + 2).await?;
    tokio::time::timeout(issue::INVENTORY_TIMEOUT, inventory(&mut api, number, view))
        .await
        .map_err(|_| "Private review lookup timed out")?
        .map_err(|_| "Private review inventory or authorization not verified".into())
}

struct DiscussionRows {
    issues: Vec<Value>,
    reviews: Vec<Value>,
    inline: Vec<Value>,
    index: Reviews,
}

async fn discussion(
    api: &mut Bound<'_, GitHub>,
    number: i64,
    pull: &Value,
) -> Result<DiscussionRows> {
    let inline_count = issue::size(&pull["review_comments"])?;
    let issue_count = issue::size(&pull["comments"])?;
    let issues = issue::visit(api, Discussion::Issues(number), issue_count, dated).await?;
    let (review_count, mut sample) = probe(api, number).await?;
    let mut index = Reviews::default();
    let reviews = issue::visit(api, Discussion::Reviews(number), review_count, |row| {
        if sample.take().is_some_and(|first| first != *row) {
            return Err(Error::Revoked);
        }
        index.review(row)
    })
    .await?;
    let inline = issue::visit(api, Discussion::Inline(number), inline_count, |row| {
        index.inline(row)
    })
    .await?;
    Ok(DiscussionRows {
        issues,
        reviews,
        inline,
        index,
    })
}

pub(super) async fn merge_reviews(
    api: &mut Bound<'_, GitHub>,
    number: i64,
    pull: &Value,
) -> Result<Value> {
    let DiscussionRows { reviews, index, .. } = discussion(api, number, pull).await?;
    // A draft or a filtered review cannot stand in for a complete inventory.
    if index.pending || index.submitted.len() != reviews.len() {
        return Err(Error::Revoked);
    }
    Ok(Value::Array(reviews))
}

pub(super) async fn inventory(
    api: &mut Bound<'_, GitHub>,
    number: i64,
    view: &Value,
) -> Result<Inventory> {
    api.api.limit_bytes(crate::sh::MAX_GH_STDOUT);
    let grant = api.grant;
    let pull = inspect(api, grant, Some(number))
        .await?
        .pull
        .ok_or(Error::Invalid)?;
    receipt::validate_pull(grant, number, &pull)?;
    if !expected_pull(grant, number, &pull, view) {
        return Err(Error::Revoked);
    }
    let DiscussionRows {
        issues,
        reviews,
        inline,
        index,
    } = discussion(api, number, &pull).await?;
    let authorized = permissions::read(api, &pull, view, &index.requested).await?;
    let current = receipt::pull(api, grant, number).await?;
    if !expected_pull(grant, number, &current, view) || !same_pull(&pull, &current) {
        return Err(Error::Revoked);
    }
    Ok(Inventory {
        issues,
        reviews,
        inline,
        authorized,
    })
}
