//! Private squash delivery and read-only recovery of its original intent.
use super::{
    closure::{self, Identity},
    guarded_request, identity, inspect, oid, operator, receipt,
    reviews::time,
    same_pull, Access, Api, Bound, Error, GitHub, Grant, Result, Value, SOURCE_REQUESTS,
};
use crate::app::Ax;
use crate::coordination::{Effect, Operation, Receipt};
use reqwest::Method;
use serde::{Deserialize, Serialize};

type Outcome<T> = std::result::Result<T, String>;
mod checks;
mod inputs;
mod threads;
pub(crate) mod update;
pub(crate) use threads::ThreadScan;

// Two source checks and policy observations. Each can read three feeds
// of checks, three of discussion and one thread connection. The cumulative
// byte limit also spans the PUT and the two independent confirmations.
const REQUESTS: u32 = 2 * (SOURCE_REQUESTS + 9 + 7 * super::issue::MAX_PAGES) + 4;

#[derive(Clone, Copy)]
pub(crate) struct Scope<'a> {
    pub(crate) number: i64,
    pub(crate) base: &'a str,
    pub(crate) base_sha: &'a str,
    pub(crate) head: &'a str,
}

impl Scope<'_> {
    pub(crate) fn operation(self, grant: &Grant, target: Option<&Target>) -> Outcome<Operation> {
        match target {
            Some(target) => Operation::bound_merge(grant, self, target),
            None => Operation::merge(grant, self.number, self.base, self.base_sha, self.head),
        }
    }

    fn matches(self, row: &Value) -> bool {
        row["number"] == self.number
            && row["base"]["ref"] == self.base
            && row["head"]["sha"] == self.head
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pull: Identity,
    proof: Proof,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Proof {
    Protected,
    Local { tree: String },
}

impl Target {
    pub(crate) fn valid(&self, base_sha: &str) -> bool {
        self.pull.valid()
            && self.pull.base_is(base_sha)
            && match &self.proof {
                Proof::Protected => true,
                Proof::Local { tree } => oid(&Value::String(tree.clone())).is_ok(),
            }
    }

    pub(crate) fn local(&self) -> bool {
        matches!(self.proof, Proof::Local { .. })
    }
}

pub(crate) struct Candidate<'a> {
    api: Bound<'a, GitHub>,
    number: i64,
    last: Option<(Value, Identity)>,
    evidence: Option<checks::Evidence>,
}

impl<'a> Candidate<'a> {
    pub(crate) async fn open(a: &'a Ax, grant: &'a Grant, number: i64) -> Outcome<Self> {
        if a.coordinator.is_none() || number <= 0 {
            return Err("Private merge scope unavailable".into());
        }
        let api = operator(&a.db, grant, None, REQUESTS).await?;
        Self::from_source(api, number)
    }

    pub(super) fn from_source(mut api: Bound<'a, GitHub>, number: i64) -> Outcome<Self> {
        if !matches!(api.access, Access::Active(None)) || !api.grant.private() {
            return Err("Private merge source unavailable".into());
        }
        api.api.limit_bytes(crate::sh::MAX_GH_STDOUT);
        Ok(Self {
            api,
            number,
            last: None,
            evidence: None,
        })
    }

    pub(crate) async fn pull(&mut self) -> Outcome<Value> {
        let grant = self.api.grant;
        let number = self.number;
        let prior = self.last.take();
        let row = inspect(&mut self.api, grant, Some(number))
            .await
            .ok()
            .and_then(|v| v.pull)
            .ok_or("Private merge source unavailable")?;
        let id = closure::validate(grant, number, &row).map_err(|_| "Invalid merge target")?;
        if row["state"] != "open"
            || row["merged"] != false
            || !row.get("merged_at").is_some_and(Value::is_null)
            || prior.is_some_and(|(before, original)| id != original || !same_pull(&before, &row))
        {
            return Err("Private merge target changed".into());
        }
        self.last = Some((row.clone(), id));
        Ok(row)
    }

    pub(crate) fn target(&self, local_tree: Option<&str>) -> Outcome<Target> {
        let (_, pull) = self.last.as_ref().ok_or("Missing verified merge target")?;
        Ok(Target {
            pull: pull.clone(),
            proof: match local_tree {
                Some(tree) => Proof::Local { tree: tree.into() },
                None => Proof::Protected,
            },
        })
    }

    pub(crate) async fn squash(
        mut self,
        a: &Ax,
        scope: Scope<'_>,
        target: &Target,
        effect: &Effect,
        pending: impl Fn(&rusqlite::Transaction<'_>) -> rusqlite::Result<bool> + Sync,
    ) -> Outcome<Value> {
        let grant = self.api.grant;
        let db = self.api.db;
        let (row, id) = self.last.ok_or("Missing private merge observation")?;
        if !std::ptr::eq(db, &a.db)
            || !matches!(self.api.access, Access::Active(None))
            || self.number != scope.number
            || !scope.matches(&row)
            || !target.valid(scope.base_sha)
            || id != target.pull
        {
            return Err("Private merge binding unavailable".into());
        }
        let operation = scope.operation(grant, Some(target))?;
        let current = || !a.hold("watcher") && operation.authorizes(a, grant, effect, &pending);
        let path = format!("repos/{}/pulls/{}/merge", grant.full, self.number);
        let result = guarded_request(db, current, || {
            self.api.api.call(
                Method::PUT,
                &path,
                Some(serde_json::json!({"merge_method":"squash","sha":scope.head})),
            )
        })
        .await
        .map_err(|_| "Private merge delivery uncertain")?;
        let sha = oid(&result["sha"]).map_err(|_| "Missing private squash commit")?;
        if result["merged"] != true {
            return Err("Private merge was not confirmed".into());
        }
        let mut guarded = Bound {
            db,
            grant,
            api: self.api.api,
            access: Access::Dispatch(&current),
        };
        confirm(&mut guarded, scope, Some(target), Some(sha))
            .await
            .map_err(|_| "Invalid private squash readback".into())
    }
}

// Reconciliation has no mutation capability. Even a retired repository
// must match the saved operation, its original grant and the local ticket.
pub(crate) async fn recover(
    receipt: &Receipt<'_>,
    scope: Scope<'_>,
    target: Option<&Target>,
) -> Outcome<Value> {
    let grant = receipt.grant();
    let db = receipt.db();
    if !receipt.covers(&scope.operation(grant, target)?)
        || !receipt.readable()
        || target.is_some_and(|id| !id.valid(scope.base_sha))
    {
        return Err("Private merge receipt unavailable".into());
    }
    crate::actions::quota_ready(db).map_err(|_| "GitHub requests suspended")?;
    let api = GitHub::operator(4)
        .await
        .map_err(|_| "GitHub credential unavailable")?;
    let mut bound = Bound {
        db,
        grant,
        access: Access::Receipt(receipt),
        api,
    };
    identity(&mut bound, grant)
        .await
        .map_err(|_| "Private merge repository unavailable")?;
    confirm(&mut bound, scope, target, None)
        .await
        .map_err(|_| "Private merge remains uncertain. Do not retry.".into())
}

async fn confirm(
    api: &mut Bound<'_, GitHub>,
    scope: Scope<'_>,
    target: Option<&Target>,
    expected_sha: Option<&str>,
) -> Result<Value> {
    let grant = api.grant;
    let row = receipt::pull(api, grant, scope.number).await?;
    closure::validate(grant, scope.number, &row)?;
    let sha = oid(&row["merge_commit_sha"])?;
    if expected_sha.is_some_and(|expected| sha != expected)
        || sha == scope.base_sha
        || !scope.matches(&row)
        || row["state"] != "closed"
        || row["merged"] != true
        || !grant.owner(&row["merged_by"])
        || row["merged_by"]["type"] != "User"
        || time(&row["merged_at"])? < time(&row["created_at"])?
        || time(&row["merged_at"])? > time(&row["updated_at"])?
        || target.is_some_and(|id| !id.pull.same_pull(&row))
    {
        return Err(Error::Revoked);
    }
    // GitHub compares only the PR head during PUT. Its base may have
    // advanced. Attribution requires the actual squash's sole parent.
    let commit = api
        .get(&format!("repos/{}/git/commits/{sha}", grant.full))
        .await?;
    let parents = commit["parents"].as_array().ok_or(Error::Invalid)?;
    let tree = oid(&commit["tree"]["sha"])?;
    if commit["sha"] != sha
        || parents.len() != 1
        || oid(&parents[0]["sha"])? != scope.base_sha
        || matches!(target.map(|id| &id.proof), Some(Proof::Local { tree: tested }) if tree != tested)
    {
        return Err(Error::Revoked);
    }
    Ok(row)
}
