//! Read an uncertain private effect with a single operator credential. A
//! match is evidence for its existing intent, never permission to send again.
use super::{
    identity, issue, positive, same_pull, Access, Api, Bound, Error, GitHub, Grant, Result, Value,
};
use crate::coordination::Receipt;
use crate::gh::OwnedRepository;

#[derive(Clone, Copy)]
pub(crate) enum Target<'a> {
    Pull,
    Comments,
    ClosedComments(&'a (dyn Fn(&Value) -> bool + Sync)),
}

pub(crate) struct Observation {
    pub repository: OwnedRepository,
    pub pull: Value,
    pub comments: Vec<Value>,
}

pub(crate) async fn observe(
    receipt: &Receipt<'_>,
    number: i64,
    target: Target<'_>,
) -> std::result::Result<Observation, String> {
    let db = receipt.db();
    if !receipt.for_pull(number) || !receipt.readable() {
        return Err("Private receipt unavailable".into());
    }
    crate::actions::quota_ready(db).map_err(|_| "GitHub requests suspended")?;
    let limit = match target {
        Target::Pull => 3,
        Target::Comments | Target::ClosedComments(_) => issue::MAX_PAGES + 4,
    };
    let api = GitHub::operator(limit)
        .await
        .map_err(|_| "GitHub credential unavailable")?;
    let mut bound = Bound {
        db,
        grant: receipt.grant(),
        access: Access::Receipt(receipt),
        api,
    };
    tokio::time::timeout(
        issue::INVENTORY_TIMEOUT,
        inventory(&mut bound, number, target),
    )
    .await
    .map_err(|_| "Receipt lookup timed out")?
    .map_err(|_| "Private receipt or target could not be verified".into())
}

pub(super) async fn pull(api: &mut impl Api, grant: &Grant, number: i64) -> Result<Value> {
    let row = api
        .get(&format!("repos/{}/pulls/{number}", grant.full))
        .await?;
    validate_pull(grant, number, &row)?;
    Ok(row)
}

pub(super) fn validate_pull(grant: &Grant, number: i64, row: &Value) -> Result<()> {
    let repo = &grant.full;
    let path = format!("repos/{repo}/pulls/{number}");
    if !grant.pull_request(row, number)
        || row["url"] != format!("https://api.github.com/{path}")
        || row["issue_url"] != format!("https://api.github.com/repos/{repo}/issues/{number}")
        || !matches!(row["state"].as_str(), Some("open" | "closed"))
        || !row["title"].is_string()
        || !matches!(row.get("body"), Some(Value::Null | Value::String(_)))
        || !row["merged"].is_boolean()
        || !row["updated_at"]
            .as_str()
            .is_some_and(|s| crate::clock::remote_time(s).is_ok())
    {
        return Err(Error::Revoked);
    }
    positive(&row["id"])?;
    for side in ["head", "base"] {
        super::branch_segment(row[side]["ref"].as_str().ok_or(Error::Invalid)?)?;
        super::oid(&row[side]["sha"])?;
    }
    Ok(())
}

pub(super) async fn inventory(
    api: &mut Bound<'_, GitHub>,
    number: i64,
    target: Target<'_>,
) -> Result<Observation> {
    let grant = api.grant;
    let repository = identity(api, grant).await?;
    let initial = pull(api, grant, number).await?;
    if matches!(target,Target::ClosedComments(valid) if !valid(&initial)) {
        return Err(Error::Revoked);
    }
    let comments = if !matches!(target, Target::Pull) {
        let rows = issue::pages(api, number, &initial).await?;
        let current = pull(api, grant, number).await?;
        if !same_pull(&initial, &current) {
            return Err(Error::Revoked);
        }
        rows
    } else {
        Vec::new()
    };
    Ok(Observation {
        repository,
        pull: initial,
        comments,
    })
}
