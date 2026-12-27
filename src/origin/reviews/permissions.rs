//! Cross-check each change-request permission against the owner's REST review.
use super::{Bound, Error, GitHub, Grant, Result, Value};
use crate::github_http::COMMENTS_PER_PAGE;
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct PusherScan {
    ids: std::collections::BTreeSet<String>,
    pub(crate) pushers: Vec<String>,
    cursors: std::collections::BTreeSet<String>,
    total: Option<u64>,
}
impl PusherScan {
    pub(crate) fn accept(
        &mut self,
        connection: &Value,
    ) -> std::result::Result<Option<String>, String> {
        let total = connection["totalCount"]
            .as_u64()
            .ok_or("missing review count")?;
        if total > 10_000 || self.total.is_some_and(|old| old != total) {
            return Err("review count changed or exceeded safe bounds".into());
        }
        self.total = Some(total);
        let nodes = connection["nodes"]
            .as_array()
            .ok_or("missing review nodes")?;
        for node in nodes {
            let id = node["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("missing review ID")?;
            if !self.ids.insert(id.to_string()) {
                return Err("repeated review ID".into());
            }
            if node["authorCanPushToRepository"]
                .as_bool()
                .ok_or("missing reviewer permission")?
            {
                self.pushers.push(id.to_string());
            }
        }
        match connection["pageInfo"]["hasNextPage"].as_bool() {
            Some(false) if self.ids.len() as u64 == total => Ok(None),
            Some(true) if !nodes.is_empty() && (self.ids.len() as u64) < total => {
                let cursor = connection["pageInfo"]["endCursor"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("missing review cursor")?;
                if !self.cursors.insert(cursor.to_string()) {
                    return Err("repeated review cursor".into());
                }
                Ok(Some(cursor.to_string()))
            }
            _ => Err("incomplete reviewer permission inventory".into()),
        }
    }
}

fn database_id(value: &Value, id: i64) -> bool {
    id > 0 && (value.as_i64() == Some(id) || value.as_str().is_some_and(|s| s == id.to_string()))
}

fn connection<'a>(
    data: &'a Value,
    grant: &Grant,
    pull: &Value,
    decision: Option<&str>,
) -> Result<&'a Value> {
    let repo = &data["data"]["repository"];
    let remote = &repo["pullRequest"];
    if data.get("errors").is_some()
        || !grant.owner(&data["data"]["viewer"])
        || !grant.owner(&repo["owner"])
        || !grant.owner(&remote["author"])
        || repo["nameWithOwner"] != grant.full
        || !database_id(&repo["fullDatabaseId"], grant.repository_id)
        || !database_id(&remote["fullDatabaseId"], super::positive(&pull["id"])?)
        || remote["number"] != pull["number"]
        || remote["state"] != "OPEN"
        || remote["headRefOid"] != pull["head"]["sha"]
        || remote["baseRefOid"] != pull["base"]["sha"]
        || remote["updatedAt"] != pull["updated_at"]
        || remote.get("reviewDecision") != Some(&serde_json::json!(decision))
    {
        return Err(Error::Revoked);
    }
    Ok(&remote["reviews"])
}

pub(super) async fn read(
    api: &mut Bound<'_, GitHub>,
    pull: &Value,
    view: &Value,
    requested: &BTreeMap<String, i64>,
) -> Result<Vec<String>> {
    if view["state"] == "MERGED" {
        return Ok(Vec::new());
    }
    let decision = match view.get("reviewDecision") {
        Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s))
            if matches!(
                s.as_str(),
                "APPROVED" | "REVIEW_REQUIRED" | "CHANGES_REQUESTED"
            ) =>
        {
            Some(s.as_str())
        }
        _ => return Err(Error::Invalid),
    };
    if requested.is_empty() {
        if decision == Some("CHANGES_REQUESTED") {
            return Err(Error::Revoked);
        }
        return Ok(Vec::new());
    }
    if !matches!(api.access, crate::origin::Access::Active(None)) {
        return Err(Error::Revoked);
    }
    let grant = api.grant;
    let db = api.db;
    let n = super::positive(&pull["number"])?;
    let mut scan = PusherScan::default();
    let mut cursor: Option<String> = None;
    loop {
        let response = crate::origin::guarded_request(
            db,
            || grant.current(db, None),
            || {
                api.api
                    .review_permissions(&grant.full, n, cursor.as_deref())
            },
        )
        .await?;
        let reviews = connection(&response, grant, pull, decision)?;
        let nodes = reviews["nodes"].as_array().ok_or(Error::Invalid)?;
        if reviews["totalCount"].as_u64() != Some(requested.len() as u64)
            || nodes.len() != (requested.len() - scan.ids.len()).min(COMMENTS_PER_PAGE)
        {
            return Err(Error::Invalid);
        }
        for row in nodes {
            let node = row["id"].as_str().ok_or(Error::Invalid)?;
            if row["state"] != "CHANGES_REQUESTED"
                || !grant.owner(&row["author"])
                || !requested
                    .get(node)
                    .is_some_and(|id| database_id(&row["fullDatabaseId"], *id))
                || row["authorCanPushToRepository"] != true
            {
                return Err(Error::Revoked);
            }
        }
        cursor = scan.accept(reviews).map_err(|_| Error::Invalid)?;
        if cursor.is_none() {
            return Ok(scan.pushers);
        }
    }
}
