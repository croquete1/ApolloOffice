//! Durable identity for queued updates, including repositories whose
//! permission to create new work was revoked after the original request.
use super::{reconcile_branch_update, update, valid_merge_activation, Ax, BTreeSet, Value};
use rusqlite::{Connection, Error, Result};

pub(super) fn binding(record: &Value, number: i64) -> Result<Option<update::Binding>> {
    if number <= 0 {
        return Err(Error::InvalidQuery);
    }
    let fields = ["v", "number", "target", "nonce"];
    if fields.iter().all(|field| record.get(field).is_none()) {
        return Ok(None);
    }
    let status = record["status"].as_str().ok_or(Error::InvalidQuery)?;
    let observed = status == "observed";
    let target: update::Binding =
        serde_json::from_value(record["target"].clone()).map_err(|_| Error::InvalidQuery)?;
    if record["v"] != 2
        || record["number"] != number
        || record["head"] == record["base"]
        || !record["nonce"].as_str().is_some_and(valid_merge_activation)
        || !record["merge_activation"]
            .as_str()
            .is_some_and(valid_merge_activation)
        || !target.valid(record["base"].as_str().ok_or(Error::InvalidQuery)?)
        || !matches!(status, "attempted" | "accepted" | "uncertain" | "observed")
        || record.as_object().is_none_or(|obj| {
            obj.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "v" | "number"
                        | "target"
                        | "nonce"
                        | "at"
                        | "merge_activation"
                        | "status"
                        | "head"
                        | "base"
                        | "observed_head"
                        | "observed_at"
                        | "error"
                )
            })
        })
        || record.get("observed_head").is_some() != observed
        || record.get("observed_at").is_some() != observed
        || (status == "uncertain" && record.get("error").is_none())
        || record
            .get("error")
            .is_some_and(|e| !matches!(status, "uncertain" | "observed") || !e.is_string())
    {
        return Err(Error::InvalidQuery);
    }
    Ok(Some(target))
}

pub(super) fn current(c: &Connection, repo: &str, number: i64, raw: &str) -> Result<bool> {
    c.query_row(
        "select exists(select 1 from kv where k=? and v=?)",
        rusqlite::params![format!("steward:update:{repo}#{number}"), raw],
        |r| r.get(0),
    )
}

fn pending(c: &Connection, repo: &str) -> Result<BTreeSet<i64>> {
    let prefix = format!("steward:update:{repo}#");
    let mut statement = c.prepare(
        "select k,v from kv where k glob 'steward:update:*'
        and substr(k,1,length(?1))=?1 order by k",
    )?;
    let mut numbers = BTreeSet::new();
    let mut rows = statement.query([&prefix])?;
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let number = key
            .strip_prefix(&prefix)
            .and_then(|n| n.parse::<i64>().ok())
            .filter(|n| *n > 0 && key == format!("{prefix}{n}"))
            .ok_or(Error::InvalidQuery)?;
        let raw: String = row.get(1)?;
        let (record, _) = super::decode_branch_update(&raw, number)?;
        if super::unsettled(&record) {
            numbers.insert(number);
        }
    }
    Ok(numbers)
}

pub(super) async fn reconcile(
    a: &Ax,
    repo: &str,
) -> std::result::Result<BTreeSet<i64>, (Option<i64>, String)> {
    let numbers = pending(&a.db.0.lock().unwrap(), repo)
        .map_err(|_| (None, "Invalid branch update inventory".to_owned()))?;
    for &number in &numbers {
        if a.hold("watcher") || a.drain.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        reconcile_branch_update(a, repo, number)
            .await
            .map_err(|error| (Some(number), error))?;
    }
    Ok(numbers)
}
