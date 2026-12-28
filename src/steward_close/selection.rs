//! Both transports enforce a single-issue scope and one verified replacement.
//! Private coordination requires a second, matching observation before reserve.
use super::{close_enabled, valid_merged_replacement, valid_open_target, CLOSED_BY_QUERY};
use crate::{
    app::Ax,
    origin::closure::{self, Candidate},
    repository::Grant,
    sh::ghj,
};
use serde_json::Value;
use std::collections::BTreeSet;

pub(super) struct Selection<'a> {
    pub a: &'a Ax,
    pub grant: &'a Grant,
    pub login: &'a str,
    pub base: &'a str,
    pub number: i64,
    pub head: &'a str,
    pub issues: &'a BTreeSet<String>,
    pub private: Option<Candidate<'a>>,
}

pub(super) struct Evidence {
    pub target: Value,
    pub replacement_number: i64,
    replacement: Value,
    issue: Value,
    event: Value,
}

impl Evidence {
    fn consistent(&self, current: &Self) -> bool {
        self.replacement_number == current.replacement_number
            && Candidate::consistent(&self.target, &current.target)
            && Candidate::consistent(&self.replacement, &current.replacement)
            && self.issue == current.issue
            && self.event == current.event
    }
}

impl Selection<'_> {
    async fn pull(&mut self, number: i64) -> Result<Value, String> {
        match &mut self.private {
            Some(client) => client.pull(number).await,
            None => self.grant.check_pr(&self.a.db, number).await,
        }
    }

    async fn issue(&mut self, number: i64) -> Result<Value, String> {
        match &mut self.private {
            Some(client) => client.issue(number).await,
            None => {
                ghj(
                    &["api", &format!("repos/{}/issues/{number}", self.grant.full)],
                    40,
                )
                .await
            }
        }
    }

    async fn search(&mut self, issue: i64) -> Result<Value, String> {
        if let Some(client) = &mut self.private {
            return client.search(issue).await;
        }
        let repo = self.grant.full.as_str();
        let login = self.login;
        let base = self.base;
        ghj(
            &[
                "pr",
                "list",
                "-R",
                repo,
                "--state",
                "merged",
                "--author",
                login,
                "--base",
                base,
                "--search",
                &format!("{issue} in:title,body"),
                "--limit",
                "100",
                "--json",
                "number",
            ],
            90,
        )
        .await
    }

    async fn event(
        &mut self,
        issue_now: &Value,
        replacement: &Value,
        issue: i64,
    ) -> Result<Option<Value>, String> {
        if let Some(client) = &mut self.private {
            return client.event(issue_now, replacement).await;
        }
        let repo = self.grant.full.as_str();
        let (owner, name) = repo.split_once('/').unwrap_or(("", ""));
        let event = ghj(
            &[
                "api",
                "graphql",
                "-f",
                CLOSED_BY_QUERY,
                "-F",
                &format!("o={owner}"),
                "-F",
                &format!("n={name}"),
                "-F",
                &format!("i={issue}"),
            ],
            40,
        )
        .await?;
        Ok(closure::closed_by_pr(&event, repo, issue_now, replacement).then_some(event))
    }

    async fn replacement(
        &mut self,
        issue: &str,
        issue_number: i64,
    ) -> Result<Option<(i64, Value)>, String> {
        let repo = self.grant.full.as_str();
        let merged = self.search(issue_number).await?;
        let hits = merged.as_array().ok_or("Malformed replacement search")?;
        if hits.len() >= closure::MAX_RESULTS {
            return Ok(None);
        }
        let mut selected = None;
        let mut checked = BTreeSet::new();
        for entry in hits {
            let n = entry["number"]
                .as_i64()
                .filter(|n| *n > 0 && *n != self.number)
                .ok_or("Invalid replacement PR number")?;
            if !checked.insert(n) {
                return Err("Duplicate replacement PR".into());
            }
            let candidate = self.pull(n).await?;
            if let Some(client) = &mut self.private {
                client.confirm_hit(entry, &candidate).await?;
            }
            if valid_merged_replacement(&candidate, n, repo, self.login, self.base, issue)
                && selected.replace((n, candidate)).is_some()
            {
                return Err("Multiple possible replacements".into());
            }
        }
        let Some((n, prior)) = selected else {
            return Ok(None);
        };
        let current = self.pull(n).await?;
        if !self.grant.owner(&current["merged_by"])
            || !valid_merged_replacement(&current, n, repo, self.login, self.base, issue)
            || (self.private.is_some() && !Candidate::consistent(&prior, &current))
        {
            return Ok(None);
        }
        Ok(Some((n, current)))
    }

    fn eligible(&self, target: &Value) -> bool {
        valid_open_target(
            target,
            self.number,
            &self.grant.full,
            self.login,
            self.base,
            self.issues,
        ) && target["head"]["sha"] == self.head
            && self.grant.current(&self.a.db, None)
    }

    pub(super) async fn select(
        &mut self,
        issue: &str,
        issue_number: i64,
    ) -> Result<Option<Evidence>, String> {
        let private = self.grant.private();
        let work = self.discover(issue, issue_number);
        if private {
            tokio::time::timeout(std::time::Duration::from_secs(180), work)
                .await
                .map_err(|_| "Private closure discovery timed out")?
        } else {
            work.await
        }
    }

    async fn discover(
        &mut self,
        issue: &str,
        issue_number: i64,
    ) -> Result<Option<Evidence>, String> {
        if self.grant.private() != self.private.is_some()
            || self.a.coordinator.is_some() != self.grant.private()
        {
            return Err("Closure transport mismatch".into());
        }
        let initial = self.pull(self.number).await?;
        if !self.eligible(&initial) {
            return Ok(None);
        }
        let prior = self.issue(issue_number).await?;
        if !self.grant.remote_issue(&prior, issue_number) || prior["state"] != "closed" {
            return Ok(None);
        }
        let Some((replacement_number, replacement)) = self.replacement(issue, issue_number).await?
        else {
            return Ok(None);
        };
        let current = self.issue(issue_number).await?;
        if !self.grant.remote_issue(&current, issue_number)
            || current["state"] != "closed"
            || (self.private.is_some() && prior != current)
        {
            return Ok(None);
        }
        let Some(event) = self.event(&current, &replacement, issue_number).await? else {
            return Ok(None);
        };
        let repo = &self.grant.full;

        if self.private.is_none()
            && self.grant.verify(&self.a.db, None).await?.default_branch != self.base
        {
            return Err("Default branch changed before closure".into());
        }
        let target = self.pull(self.number).await?;
        if !self.eligible(&target)
            || self.a.hold("watcher")
            || !close_enabled(self.a, repo)?
            || (self.private.is_some()
                && (!Candidate::consistent(&initial, &target)
                    || target["id"] == replacement["id"]
                    || target["node_id"] == replacement["node_id"]
                    || target["base"]["repo"]["node_id"] != replacement["base"]["repo"]["node_id"]))
        {
            return Ok(None);
        }
        Ok(Some(Evidence {
            target,
            replacement_number,
            replacement,
            issue: current,
            event,
        }))
    }

    pub(super) async fn recheck(
        &mut self,
        issue: &str,
        number: i64,
        prior: &Evidence,
    ) -> Result<bool, String> {
        if !self.grant.private() {
            return Ok(true);
        }
        Ok(self
            .select(issue, number)
            .await?
            .is_some_and(|current| prior.consistent(&current)))
    }
}
