//! One credential and one response budget per candidate, from the first
//! owner read through a single attempted PATCH and its independent readback.
use super::{
    graphql::{database_id, node, valid_node},
    guarded_request, inspect, issue, operator, positive, receipt,
    reviews::{owner, time},
    same_pull, Access, Api, Bound, Error, GitHub, Grant, Result, Value, SOURCE_REQUESTS,
};
use crate::app::Ax;
use crate::coordination::{Effect, Operation};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

type Outcome<T> = std::result::Result<T, String>;
pub(crate) const MAX_RESULTS: usize = 100;
// Two bounded selections, then one complete readback. The independent
// cumulative byte limit applies even when most responses are small.
const REQUESTS: u32 = 2 * ((MAX_RESULTS as u32 + 3) * SOURCE_REQUESTS + 8) + SOURCE_REQUESTS + 1;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    id: i64,
    node: String,
    repository_node: String,
    base_sha: String,
    head_ref: String,
}

impl Identity {
    pub(crate) fn valid(&self) -> bool {
        self.id > 0
            && valid_node(&self.node)
            && valid_node(&self.repository_node)
            && self.repository_node != self.node
            && crate::db::valid_git_sha(&self.base_sha)
            && super::branch_segment(&self.head_ref).is_ok()
    }

    pub(crate) fn matches(&self, row: &Value) -> bool {
        self.same_pull(row) && row["base"]["sha"] == self.base_sha
    }

    pub(super) fn base_is(&self, sha: &str) -> bool {
        self.base_sha == sha
    }

    // The base can advance when a squash is performed. The commit's
    // parent is the separate evidence of the original base in that case.
    pub(super) fn same_pull(&self, row: &Value) -> bool {
        self.valid()
            && row["id"] == self.id
            && row["node_id"] == self.node
            && row["base"]["repo"]["node_id"] == self.repository_node
            && row["head"]["repo"]["node_id"] == self.repository_node
            && row["head"]["ref"] == self.head_ref
    }

    pub(crate) fn confirms_closure(&self, row: &Value, updated: &str) -> bool {
        self.matches(row)
            && closed(row).is_ok()
            && owner(row).is_ok()
            && row["user"]["type"] == "User"
            && row["merged_by"].is_null()
            && matches!((time(&row["closed_at"]),crate::clock::remote_time(updated)),(Ok(at),Ok(before)) if at>=before)
    }

    fn from_pull(row: &Value) -> Result<Self> {
        let id = Self {
            id: positive(&row["id"])?,
            node: node(&row["node_id"])?.to_owned(),
            repository_node: node(&row["base"]["repo"]["node_id"])?.to_owned(),
            base_sha: row["base"]["sha"].as_str().ok_or(Error::Invalid)?.into(),
            head_ref: row["head"]["ref"].as_str().ok_or(Error::Invalid)?.into(),
        };
        if !id.matches(row) {
            return Err(Error::Invalid);
        }
        Ok(id)
    }
}

fn owned(grant: &Grant, row: &Value) -> Result<()> {
    owner(row)?;
    if !grant.owner(&row["user"]) || row["user"]["type"] != "User" {
        return Err(Error::Revoked);
    }
    Ok(())
}

fn closed(row: &Value) -> Result<()> {
    let at = time(&row["closed_at"])?;
    if row["state"] != "closed" || at > time(&row["updated_at"])? || at < time(&row["created_at"])?
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) fn validate(grant: &Grant, n: i64, row: &Value) -> Result<Identity> {
    receipt::validate_pull(grant, n, row)?;
    owned(grant, row)?;
    if row["html_url"] != format!("https://github.com/{}/pull/{n}", grant.full) {
        return Err(Error::Invalid);
    }
    if row["state"] == "closed" {
        closed(row)?;
    } else if !row.get("closed_at").is_some_and(Value::is_null)
        || time(&row["created_at"])? > time(&row["updated_at"])?
    {
        return Err(Error::Invalid);
    }
    Identity::from_pull(row)
}

pub(crate) struct Candidate<'a> {
    api: Bound<'a, GitHub>,
    base: &'a str,
    number: i64,
}

impl<'a> Candidate<'a> {
    pub(crate) async fn open(
        a: &'a Ax,
        grant: &'a Grant,
        base: &'a str,
        number: i64,
    ) -> Outcome<Self> {
        if a.coordinator.is_none()
            || !(1..=i32::MAX as i64).contains(&number)
            || super::branch_segment(base).is_err()
        {
            return Err("Private closure scope unavailable".into());
        }
        let api = operator(&a.db, grant, None, REQUESTS).await?;
        Self::from_source(api, base, number)
    }

    pub(super) fn from_source(
        mut api: Bound<'a, GitHub>,
        base: &'a str,
        number: i64,
    ) -> Outcome<Self> {
        if !matches!(api.access, Access::Active(None)) || !api.grant.private() {
            return Err("Private closure source unavailable".into());
        }
        api.api.limit_bytes(crate::sh::MAX_GH_STDOUT);
        Ok(Self { api, base, number })
    }

    pub(crate) async fn pull(&mut self, number: i64) -> Outcome<Value> {
        let grant = self.api.grant;
        let row = inspect(&mut self.api, grant, Some(number))
            .await
            .ok()
            .and_then(|v| v.pull)
            .ok_or("Private closure source unavailable")?;
        validate(grant, number, &row).map_err(|_| "Private closure source changed")?;
        if row["base"]["ref"] != self.base {
            return Err("Closure base changed".into());
        }
        Ok(row)
    }

    pub(crate) async fn issue(&mut self, number: i64) -> Outcome<Value> {
        let grant = self.api.grant;
        let row = issue::detail(&mut self.api, grant, number)
            .await
            .map_err(|_| "Closure issue unavailable")?;
        if owned(grant, &row).is_err()
            || node(&row["node_id"]).is_err()
            || row["url"]
                != format!(
                    "https://api.github.com/repos/{}/issues/{number}",
                    grant.full
                )
            || (row["state"] == "closed" && closed(&row).is_err())
        {
            return Err("Invalid closure issue".into());
        }
        Ok(row)
    }

    pub(crate) async fn search(&mut self, issue: i64) -> Outcome<Value> {
        let grant = self.api.grant;
        let db = self.api.db;
        let row = guarded_request(
            db,
            || grant.current(db, None),
            || {
                self.api
                    .api
                    .merged_candidates(&grant.full, self.base, issue)
            },
        )
        .await
        .map_err(|_| "Private replacement search unavailable")?;
        search_results(grant, row)
            .map_err(|_| "Invalid or incomplete private replacement search".into())
    }

    pub(crate) async fn confirm_hit(&mut self, hit: &Value, pull: &Value) -> Outcome<()> {
        if !search_match(hit, pull) {
            return Err("Private replacement changed after search".into());
        }
        let grant = self.api.grant;
        let number = positive(&pull["number"]).map_err(|_| "Invalid replacement number")?;
        let path = format!("repos/{}/issues/{number}", grant.full);
        // An issue search hit and a PR share their node and number but
        // belong to different numeric ID spaces.
        let issue = self
            .api
            .get(&path)
            .await
            .map_err(|_| "Replacement issue unavailable")?;
        if owned(grant, &issue).is_err()
            || !search_match(&issue, pull)
            || ["id", "repository_url", "state", "created_at"]
                .iter()
                .any(|k| issue[k] != hit[k])
        {
            return Err("Replacement issue identity changed".into());
        }
        Ok(())
    }

    pub(crate) async fn event(&mut self, issue: &Value, pr: &Value) -> Outcome<Option<Value>> {
        let grant = self.api.grant;
        let db = self.api.db;
        let n = positive(&issue["number"]).map_err(|_| "Invalid closure issue")?;
        let row = guarded_request(
            db,
            || grant.current(db, None),
            || self.api.api.closing_event(&grant.full, n),
        )
        .await
        .map_err(|_| "Private closing event unavailable")?;
        if !closed_by_pr(&row, &grant.full, issue, pr) {
            return Ok(None);
        }
        verify_event(grant, &row, issue, pr)
            .map_err(|_| "Private closing event did not confirm replacement")?;
        Ok(Some(row))
    }

    pub(crate) fn target(&self, row: &Value) -> Outcome<Identity> {
        validate(self.api.grant, self.number, row)
            .map_err(|_| "Private closure target unavailable".into())
    }

    pub(crate) fn consistent(before: &Value, after: &Value) -> bool {
        same_pull(before, after)
            && before["node_id"] == after["node_id"]
            && before["created_at"] == after["created_at"]
            && before["closed_at"] == after["closed_at"]
            && before["base"]["repo"]["node_id"] == after["base"]["repo"]["node_id"]
    }

    pub(crate) async fn close(
        mut self,
        a: &Ax,
        operation: &Operation,
        effect: &Effect,
        observed: &Value,
        pending: impl Fn(&rusqlite::Transaction<'_>) -> rusqlite::Result<bool> + Sync,
    ) -> Outcome<Value> {
        let grant = self.api.grant;
        let db = self.api.db;
        let n = self.number;
        if !std::ptr::eq(db, &a.db)
            || !matches!(self.api.access, Access::Active(None))
            || observed["state"] != "open"
            || observed["merged"] != false
            || observed["base"]["ref"] != self.base
        {
            return Err("Private closure binding unavailable".into());
        }
        let target = self.target(observed)?;
        let current =
            || !a.hold("watcher") && operation.authorizes_pull(a, grant, n, effect, &pending);
        let path = format!("repos/{}/pulls/{n}", grant.full);
        let result = guarded_request(db, current, || {
            self.api.api.call(
                Method::PATCH,
                &path,
                Some(serde_json::json!({"state":"closed"})),
            )
        })
        .await
        .map_err(|_| "Private closure delivery uncertain")?;
        confirm(grant, n, observed, &target, &result)
            .map_err(|_| "Invalid private closure response")?;
        let mut guarded = Bound {
            db,
            grant,
            api: self.api.api,
            access: Access::Dispatch(&current),
        };
        let checked = inspect(&mut guarded, grant, Some(n))
            .await
            .ok()
            .and_then(|v| v.pull)
            .ok_or("Private closure readback unavailable")?;
        confirm(grant, n, observed, &target, &checked)
            .map_err(|_| "Invalid private closure readback")?;
        if !Self::consistent(&result, &checked) {
            return Err("Private closure changed during readback".into());
        }
        Ok(checked)
    }
}

fn confirm(grant: &Grant, n: i64, observed: &Value, target: &Identity, row: &Value) -> Result<()> {
    if validate(grant, n, row)? != *target
        || row["state"] != "closed"
        || row["merged"] != false
        || !row.get("merged_at").is_some_and(Value::is_null)
        || !target.confirms_closure(row, observed["updated_at"].as_str().ok_or(Error::Invalid)?)
        || [
            "title",
            "body",
            "created_at",
            "comments",
            "review_comments",
            "commits",
        ]
        .iter()
        .any(|k| row[k] != observed[k])
        || ["head", "base"].iter().any(|side| {
            ["ref", "sha"]
                .iter()
                .any(|k| row[side][k] != observed[side][k])
        })
    {
        return Err(Error::Revoked);
    }
    Ok(())
}

fn search_match(hit: &Value, pr: &Value) -> bool {
    hit["number"] == pr["number"]
        && hit["node_id"] == pr["node_id"]
        && hit["url"] == pr["issue_url"]
        && hit["pull_request"]["url"] == pr["url"]
        && hit["pull_request"]["merged_at"] == pr["merged_at"]
        && hit["closed_at"] == pr["closed_at"]
        && hit["updated_at"] == pr["updated_at"]
        && hit["html_url"] == pr["html_url"]
        && hit["created_at"] == pr["created_at"]
}

fn search_results(grant: &Grant, mut row: Value) -> Result<Value> {
    let hits = row["items"].as_array().ok_or(Error::Invalid)?;
    if row["incomplete_results"] != false
        || row["total_count"].as_u64() != Some(hits.len() as u64)
        || hits.len() >= MAX_RESULTS
    {
        return Err(Error::Invalid);
    }
    let repo = &grant.full;
    let mut ids = BTreeSet::new();
    let mut nodes = BTreeSet::new();
    let mut numbers = BTreeSet::new();
    for hit in hits {
        let number = positive(&hit["number"])?;
        owned(grant, hit)?;
        closed(hit)?;
        if !numbers.insert(number)
            || !ids.insert(positive(&hit["id"])?)
            || !nodes.insert(node(&hit["node_id"])?)
            || number > i32::MAX as i64
            || hit["repository_url"] != format!("https://api.github.com/repos/{repo}")
            || hit["html_url"] != format!("https://github.com/{repo}/pull/{number}")
            || hit["url"] != format!("https://api.github.com/repos/{repo}/issues/{number}")
            || hit["pull_request"]["url"]
                != format!("https://api.github.com/repos/{repo}/pulls/{number}")
            || time(&hit["pull_request"]["merged_at"])? > time(&hit["updated_at"])?
        {
            return Err(Error::Invalid);
        }
    }
    Ok(row["items"].take())
}

/// Match the last event to the REST objects, including their global IDs.
/// A copied name or a number shared by two repositories is not proof.
pub(crate) fn closed_by_pr(response: &Value, repo: &str, issue: &Value, pr: &Value) -> bool {
    let repository = &response["data"]["repository"];
    let remote_issue = &repository["issue"];
    let timeline = &remote_issue["timelineItems"];
    let matches_node = |node: &Value, expected: &Value| {
        expected["node_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && node["id"] == id)
    };
    let same_repo = |node: &Value| {
        matches_node(node, &pr["base"]["repo"])
            && node["nameWithOwner"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(repo))
    };
    response.get("errors").is_none()
        && same_repo(repository)
        && matches_node(remote_issue, issue)
        && remote_issue["number"] == issue["number"]
        && remote_issue["closed"] == true
        && timeline["pageInfo"]["hasNextPage"] == false
        && timeline["nodes"].as_array().is_some_and(|events| {
            let [event] = events.as_slice() else {
                return false;
            };
            let closer = &event["closer"];
            closer["__typename"] == "PullRequest"
                && matches_node(closer, pr)
                && closer["number"] == pr["number"]
                && closer["merged"] == true
                && same_repo(&closer["repository"])
        })
}

fn verify_event(grant: &Grant, row: &Value, issue: &Value, pr: &Value) -> Result<()> {
    let repo = &row["data"]["repository"];
    let remote = &repo["issue"];
    let timeline = &remote["timelineItems"];
    let events = timeline["nodes"].as_array().ok_or(Error::Invalid)?;
    let [last] = events.as_slice() else {
        return Err(Error::Invalid);
    };
    let closer = &last["closer"];
    node(&last["id"])?;
    if !grant.owner(&row["data"]["viewer"])
        || !grant.owner(&repo["owner"])
        || !database_id(&repo["fullDatabaseId"], grant.repository_id)
        || repo["nameWithOwner"] != grant.full
        || !database_id(&remote["fullDatabaseId"], positive(&issue["id"])?)
        || !grant.owner(&remote["author"])
        || remote["closedAt"] != issue["closed_at"]
        || remote["updatedAt"] != issue["updated_at"]
        || !grant.owner(&last["actor"])
        || last["createdAt"] != issue["closed_at"]
        || !database_id(&closer["repository"]["fullDatabaseId"], grant.repository_id)
        || closer["repository"]["nameWithOwner"] != grant.full
        || !database_id(&closer["fullDatabaseId"], positive(&pr["id"])?)
        || closer["headRefOid"] != pr["head"]["sha"]
        || closer["baseRefOid"] != pr["base"]["sha"]
        || closer["mergedAt"] != pr["merged_at"]
    {
        return Err(Error::Revoked);
    }
    Ok(())
}
