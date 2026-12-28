//! An accepted update is still pending. Only immutable ancestry of a
//! newly observed branch can settle it, independently of who requested it.
use super::{
    closure, guarded_request, inspect, oid, receipt, same_pull, Access, Api, Ax, Bound, Candidate,
    Deserialize, Effect, Error, GitHub, Grant, Identity, Operation, Outcome, Receipt, Result,
    Serialize, Value, SOURCE_REQUESTS,
};
use crate::db::valid_git_sha as valid_sha;
use crate::origin::{activity, branch_segment};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pull: Identity,
    base_ref: String,
    local: bool,
}

impl Binding {
    pub(crate) fn valid(&self, base: &str) -> bool {
        self.local
            && self.pull.valid()
            && self.pull.base_is(base)
            && branch_segment(&self.base_ref).is_ok()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Scope<'a> {
    pub(crate) number: i64,
    pub(crate) head: &'a str,
    pub(crate) base: &'a str,
    pub(crate) target: Option<&'a Binding>,
}
impl Scope<'_> {
    pub(crate) fn operation(self, grant: &Grant) -> Outcome<Operation> {
        if self.number <= 0 || !valid_sha(self.head) || !valid_sha(self.base) {
            return Err("Invalid branch update scope".into());
        }
        let Some(target) = self.target else {
            // The original fingerprint can only match an existing legacy intent.
            return Operation::pull(grant, self.number, &["update-branch", self.head, self.base]);
        };
        if !target.valid(self.base) || self.head == self.base {
            return Err("Invalid branch update binding".into());
        }
        let binding = serde_json::to_string(target).map_err(|_| "Invalid update identity")?;
        Operation::pull(
            grant,
            self.number,
            &["update-branch-v2", self.head, self.base, &binding],
        )
    }
}

impl Candidate<'_> {
    pub(crate) fn update_target(&self) -> Outcome<Binding> {
        let (row, pull) = self.last.as_ref().ok_or("Missing verified PR")?;
        let base_ref = row["base"]["ref"]
            .as_str()
            .ok_or("Missing verified base")?
            .into();
        Ok(Binding {
            pull: pull.clone(),
            base_ref,
            local: true,
        })
    }

    pub(crate) async fn update_branch(
        mut self,
        a: &Ax,
        scope: Scope<'_>,
        effect: &Effect,
        pending: impl Fn(&rusqlite::Transaction<'_>) -> rusqlite::Result<bool> + Sync,
    ) -> Outcome<()> {
        let grant = self.api.grant;
        let db = self.api.db;
        let target = scope.target.ok_or("Missing private update target")?;
        let (row, id) = self.last.ok_or("Missing private update observation")?;
        if !std::ptr::eq(db, &a.db)
            || !matches!(self.api.access, Access::Active(None))
            || self.number != scope.number
            || row["number"] != scope.number
            || row["head"]["sha"] != scope.head
            || row["base"]["ref"] != target.base_ref
            || !target.pull.matches(&row)
            || id != target.pull
        {
            return Err("Private branch update target changed".into());
        }
        let operation = scope.operation(grant)?;
        guarded_request(
            db,
            || !a.hold("watcher") && operation.authorizes(a, grant, effect, &pending),
            || {
                self.api
                    .api
                    .update_branch(&grant.full, self.number, scope.head)
            },
        )
        .await
        .map_err(|_| "Private branch update delivery uncertain".into())
    }
}

// Require the comparison to identify the requested base and prove ancestry.
pub(crate) fn comparison_proves_ancestry(comparison: &Value, base: &str, head: &str) -> bool {
    valid_sha(base)
        && valid_sha(head)
        && comparison["base_commit"]["sha"] == base
        && comparison["merge_base_commit"]["sha"] == base
        && comparison["behind_by"].as_u64() == Some(0)
        && if base == head {
            comparison["status"] == "identical" && comparison["ahead_by"].as_u64() == Some(0)
        } else {
            comparison["status"] == "ahead"
                && comparison["ahead_by"].as_u64().is_some_and(|n| n > 0)
        }
}

async fn ancestry(api: &mut impl Api, grant: &Grant, base: &str, head: &str) -> Result<Value> {
    let repo = &grant.full;
    let route = format!("repos/{repo}/compare/{base}...{head}");
    let result = api.get(&format!("{route}?per_page=100&page=1")).await?;
    let commits = result["commits"].as_array().ok_or(Error::Invalid)?;
    let count = commits.len() as u64;
    if result["url"] != format!("https://api.github.com/{route}")
        || !comparison_proves_ancestry(&result, base, head)
        || count > 100
        || result["total_commits"] != count
        || result["ahead_by"] != count
        || (base != head && commits.last().is_none_or(|row| row["sha"] != head))
    {
        return Err(Error::Invalid);
    }
    let mut seen = std::collections::BTreeSet::new();
    for row in commits {
        let id = oid(&row["sha"])?;
        if id == base
            || !seen.insert(id)
            || !activity::author(grant, row)
            || row["url"] != format!("https://api.github.com/repos/{repo}/commits/{id}")
        {
            return Err(Error::Revoked);
        }
    }
    Ok(result)
}

fn validate(grant: &Grant, scope: Scope<'_>, row: &Value) -> Result<Identity> {
    let id = closure::validate(grant, scope.number, row)?;
    if row["state"] != "open"
        || row["draft"] != false
        || row["merged"] != false
        || !row.get("merged_at").is_some_and(Value::is_null)
        || scope.target.is_some_and(|target| {
            !target.pull.same_pull(row) || row["base"]["ref"] != target.base_ref
        })
    {
        return Err(Error::Revoked);
    }
    Ok(id)
}

async fn confirm(
    api: &mut Bound<'_, GitHub>,
    scope: Scope<'_>,
    first: &Value,
    id: &Identity,
) -> Result<()> {
    let grant = api.grant;
    let current = receipt::pull(api, grant, scope.number).await?;
    if &validate(grant, scope, &current)? != id || !same_pull(first, &current) {
        return Err(Error::Revoked);
    }
    Ok(())
}

pub(crate) async fn recover(
    receipt: &Receipt<'_>,
    scope: Scope<'_>,
) -> Outcome<Option<(String, Value, Value)>> {
    const FAILURE: &str = "Private branch update remains uncertain. Do not retry.";
    let grant = receipt.grant();
    let db = receipt.db();
    if !receipt.covers(&scope.operation(grant)?) || !receipt.readable() {
        return Err("Original branch update authorization unavailable".into());
    }
    crate::actions::quota_ready(db).map_err(|_| "GitHub requests suspended")?;
    let mut api = GitHub::operator(SOURCE_REQUESTS + 4)
        .await
        .map_err(|_| "GitHub credential unavailable")?;
    api.limit_bytes(crate::sh::MAX_GH_STDOUT);
    let mut bound = Bound {
        db,
        grant,
        api,
        access: Access::Receipt(receipt),
    };
    let row = inspect(&mut bound, grant, Some(scope.number))
        .await
        .ok()
        .and_then(|v| v.pull)
        .ok_or(FAILURE)?;
    let id = validate(grant, scope, &row).map_err(|_| FAILURE)?;
    let head = oid(&row["head"]["sha"]).map_err(|_| FAILURE)?;
    if head == scope.head {
        return Ok(None);
    }
    let old = ancestry(&mut bound, grant, scope.head, head)
        .await
        .map_err(|_| FAILURE)?;
    let base = ancestry(&mut bound, grant, scope.base, head)
        .await
        .map_err(|_| FAILURE)?;
    confirm(&mut bound, scope, &row, &id)
        .await
        .map_err(|_| FAILURE)?;
    receipt.observed().await?;
    confirm(&mut bound, scope, &row, &id)
        .await
        .map_err(|_| FAILURE)?;
    Ok(Some((head.into(), old, base)))
}
