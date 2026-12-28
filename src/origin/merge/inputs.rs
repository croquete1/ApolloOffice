//! Read every merge input through the same bounded operator client.
//! The caller cannot supply a different repository, branch or commit.
use super::{
    checks, identity, oid, threads, Api, Bound, Candidate, GitHub, Outcome, Result, Value,
};
use crate::origin::{branch, branch_segment, comparison, issue, reviews};
use std::collections::BTreeMap;

async fn inventory<T>(
    read: impl std::future::Future<Output = Result<T>>,
    failure: &'static str,
) -> Outcome<T> {
    tokio::time::timeout(issue::INVENTORY_TIMEOUT, read)
        .await
        .map_err(|_| "Private merge inventory timed out")?
        .map_err(|_| failure.into())
}

#[derive(PartialEq, Eq)]
struct Change<'a> {
    sha: &'a str,
    status: &'a str,
    previous: Option<&'a str>,
}

fn changes(files: &Value) -> Outcome<BTreeMap<&str, Change<'_>>> {
    let mut keys = BTreeMap::new();
    for row in files.as_array().ok_or("Missing PR files")? {
        let path = row["filename"].as_str().ok_or("Missing PR filename")?;
        let change = Change {
            sha: oid(&row["sha"]).map_err(|_| "Invalid PR blob")?,
            status: row["status"].as_str().ok_or("Invalid PR file status")?,
            previous: match row.get("previous_filename") {
                None | Some(Value::Null) => None,
                Some(value) => Some(value.as_str().ok_or("Invalid prior filename")?),
            },
        };
        if keys.insert(path, change).is_some() {
            return Err("Repeated PR file".into());
        }
    }
    Ok(keys)
}

impl<'a> Candidate<'a> {
    fn inputs(&mut self) -> Outcome<(&mut Bound<'a, GitHub>, &Value)> {
        let (row, _) = self
            .last
            .as_ref()
            .ok_or("Missing private merge observation")?;
        Ok((&mut self.api, row))
    }

    pub(crate) fn matches_listing(&self, listed: &Value) -> bool {
        self.last.as_ref().is_some_and(|(pull, _)| {
            self.api.grant.same_pr(pull, listed)
                && listed["number"] == self.number
                && listed["baseRefName"] == pull["base"]["ref"]
                && listed["baseRefOid"] == pull["base"]["sha"]
                && listed["headRefOid"] == pull["head"]["sha"]
                && listed["updatedAt"] == pull["updated_at"]
                && listed["title"] == pull["title"]
                && listed["url"] == pull["html_url"]
                && listed["isDraft"] == pull["draft"]
        })
    }

    pub(crate) fn login(&self) -> Outcome<String> {
        self.last
            .as_ref()
            .and_then(|(row, _)| row["user"]["login"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| "Missing verified owner".into())
    }

    pub(crate) async fn default_branch(&mut self) -> Outcome<String> {
        let grant = self.api.grant;
        identity(&mut self.api, grant)
            .await
            .map(|repo| repo.default_branch)
            .map_err(|_| "Private repository unavailable".into())
    }

    pub(crate) async fn branch(&mut self) -> Outcome<Value> {
        let (api, row) = self.inputs()?;
        let name = row["base"]["ref"].as_str().ok_or("Missing merge base")?;
        let (target, info) = branch(api, api.grant, name.into())
            .await
            .map_err(|_| "Private branch unavailable")?;
        if row["base"]["sha"] != target.sha || !info["protected"].is_boolean() {
            return Err("Private branch changed".into());
        }
        Ok(info)
    }

    pub(crate) async fn protection(&mut self) -> Outcome<Value> {
        let (api, row) = self.inputs()?;
        let name = branch_segment(row["base"]["ref"].as_str().ok_or("Missing base")?)
            .map_err(|_| "Invalid base")?;
        let path = format!("repos/{}/branches/{name}/protection", api.grant.full);
        let rules = api
            .get(&path)
            .await
            .map_err(|_| "Private branch protection unavailable")?;
        if rules["url"] != format!("https://api.github.com/{path}")
            || rules["required_status_checks"]["url"]
                != format!("https://api.github.com/{path}/required_status_checks")
            || rules["required_status_checks"]["strict"] != true
        {
            return Err("Private branch protection not confirmed".into());
        }
        Ok(rules)
    }

    pub(crate) async fn files(&mut self) -> Outcome<Value> {
        let path = format!(
            "repos/{}/pulls/{}/files?per_page=100",
            self.api.grant.full, self.number
        );
        let (api, row) = self.inputs()?;
        let files = api
            .get(&path)
            .await
            .map_err(|_| "Private PR files unavailable")?;
        let pinned = comparison(api, api.grant, row)
            .await
            .map_err(|_| "PR comparison not verified")?;
        if changes(&files)? != changes(&pinned["files"])? {
            return Err("Private PR file comparison changed".into());
        }
        Ok(files)
    }

    pub(crate) async fn checks(&mut self) -> Outcome<(Value, Value)> {
        let (api, row) = self.inputs()?;
        let head = oid(&row["head"]["sha"]).map_err(|_| "Invalid check target")?;
        let (current, checks, statuses) = inventory(
            checks::inventory(api, api.grant, head),
            "Private CI inventory not verified",
        )
        .await?;
        if self
            .evidence
            .as_ref()
            .is_some_and(|prior| prior != &current)
        {
            return Err("Private CI inventory changed".into());
        }
        self.evidence = Some(current);
        Ok((checks, statuses))
    }

    pub(crate) async fn reviews(&mut self) -> Outcome<Value> {
        let number = self.number;
        let (api, row) = self.inputs()?;
        inventory(
            reviews::merge_reviews(api, number, row),
            "Private discussion not verified",
        )
        .await
    }

    pub(crate) async fn threads(&mut self, listed: &Value) -> Outcome<()> {
        let decision = listed
            .get("reviewDecision")
            .ok_or("Missing review decision")?;
        let (api, row) = self.inputs()?;
        inventory(
            threads::resolved(api, row, decision),
            "Private review threads not verified",
        )
        .await
    }

    pub(crate) async fn commit(&mut self) -> Outcome<Value> {
        let (api, row) = self.inputs()?;
        let grant = api.grant;
        let head = oid(&row["head"]["sha"]).map_err(|_| "Invalid commit target")?;
        let path = format!("repos/{}/git/commits/{head}", grant.full);
        let commit = api
            .get(&path)
            .await
            .map_err(|_| "Private commit unavailable")?;
        let tree = oid(&commit["tree"]["sha"]).map_err(|_| "Invalid commit tree")?;
        if commit["sha"] != head
            || commit["url"] != format!("https://api.github.com/{path}")
            || commit["tree"]["url"]
                != format!(
                    "https://api.github.com/repos/{}/git/trees/{tree}",
                    grant.full
                )
        {
            return Err("Private commit identity changed".into());
        }
        Ok(commit)
    }

    pub(crate) async fn ancestry(&mut self) -> Outcome<Value> {
        let (api, row) = self.inputs()?;
        comparison(api, api.grant, row)
            .await
            .map_err(|_| "Private PR ancestry not verified".into())
    }
}
