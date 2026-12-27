//! Cross-check a typed GraphQL projection against the authorized REST detail.
use super::{Error, Grant, Result, Value};

pub(super) fn valid_node(s: &str) -> bool {
    !s.is_empty() && s.len() <= 1024 && s.bytes().all(|b| b.is_ascii_graphic())
}

pub(super) fn node(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| valid_node(s))
        .ok_or(Error::Invalid)
}

pub(super) fn database_id(value: &Value, id: i64) -> bool {
    id > 0 && (value.as_i64() == Some(id) || value.as_str().is_some_and(|s| s == id.to_string()))
}

pub(super) fn pull<'a>(data: &'a Value, grant: &Grant, pull: &Value) -> Result<&'a Value> {
    let state = match (pull["state"].as_str(), pull["merged"].as_bool()) {
        (Some("open"), Some(false)) => "OPEN",
        (Some("closed"), Some(false)) => "CLOSED",
        (Some("closed"), Some(true)) => "MERGED",
        _ => return Err(Error::Invalid),
    };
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
        || remote["state"] != state
        || remote["headRefOid"] != pull["head"]["sha"]
        || remote["baseRefOid"] != pull["base"]["sha"]
        || remote["updatedAt"] != pull["updated_at"]
    {
        return Err(Error::Revoked);
    }
    Ok(remote)
}
