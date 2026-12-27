//! GitHub repository activity ties the ref update to the authenticated actor.
//! Commit author and committer fields alone can be supplied by a Git client.
use super::{branch_segment, positive, trusted_commit, Head};
use crate::github_http::{Api, Error, Page, Result};
use crate::repository::Grant;
use serde_json::Value;

pub(crate) fn oid(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| {
            crate::db::valid_git_sha(s)
                && s.bytes().any(|b| b != b'0')
                && !s.bytes().any(|b| b.is_ascii_uppercase())
        })
        .ok_or(Error::Invalid)
}

pub(super) fn author(grant: &Grant, commit: &Value) -> bool {
    let Some(message) = commit["commit"]["message"].as_str() else {
        return false;
    };
    crate::prov::known_authorship(message) && trusted_commit(grant, commit)
}

struct Activity {
    action: String,
    before: Option<String>,
}

async fn latest(api: &mut impl Api, grant: &Grant, target: &Head) -> Result<Activity> {
    let branch = branch_segment(&target.branch)?;
    let records = api
        .get_page(
            &format!(
                "repos/{}/activity?ref=refs%2Fheads%2F{branch}&direction=desc&per_page=1",
                grant.full
            ),
            Page::Activity(grant.repository_id),
        )
        .await?;
    let [row] = records.as_array().ok_or(Error::Invalid)?.as_slice() else {
        return Err(Error::Invalid);
    };
    positive(&row["id"])?;
    if !grant.owner(&row["actor"])
        || row["ref"] != format!("refs/heads/{}", target.branch)
        || oid(&row["after"])? != target.sha
    {
        return Err(Error::Revoked);
    }
    let action = row["activity_type"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_string();
    let before = if action == "branch_creation" && row["before"] == "0".repeat(40) {
        None
    } else {
        let old = oid(&row["before"])?;
        if old == target.sha {
            return Err(Error::Invalid);
        }
        Some(old.to_owned())
    };
    Ok(Activity { action, before })
}

pub(super) async fn topic(
    api: &mut impl Api,
    grant: &Grant,
    target: &Head,
    closed: bool,
) -> Result<()> {
    let branch = branch_segment(&target.branch)?;
    let records = api
        .get_page(
            &format!(
                "repos/{}/activity?ref=refs%2Fheads%2F{branch}&direction=desc&per_page=100",
                grant.full
            ),
            Page::Activity(grant.repository_id),
        )
        .await?;
    let entries = records
        .as_array()
        .filter(|rows| rows.len() <= 100)
        .ok_or(Error::Invalid)?;
    let reference = format!("refs/heads/{}", target.branch);
    let mut want = target.sha.as_str();
    let mut newer = None;
    let zero = "0".repeat(40);
    for (index, row) in entries.iter().enumerate() {
        let id = positive(&row["id"])?;
        if newer.replace(id).is_some_and(|last| last <= id)
            || !grant.owner(&row["actor"])
            || row["ref"] != reference
        {
            return Err(Error::Revoked);
        }
        if index == 0
            && closed
            && row["activity_type"] == "branch_deletion"
            && row["before"] == want
            && row["after"] == zero
        {
            continue;
        }
        if oid(&row["after"])? != want {
            return Err(Error::Revoked);
        }
        match row["activity_type"].as_str() {
            Some("branch_creation") if row["before"] == zero => return Ok(()),
            Some("push" | "force_push") if row["before"] != want => want = oid(&row["before"])?,
            _ => return Err(Error::Revoked),
        }
    }
    // Neither reaching the page limit nor a partial history proves creation.
    Err(Error::Invalid)
}

fn parent(row: &Value) -> Result<Option<&str>> {
    match row["parents"].as_array().ok_or(Error::Invalid)?.as_slice() {
        [] => Ok(None),
        [p] => Ok(Some(oid(&p["sha"])?)),
        _ => Err(Error::Revoked),
    }
}

pub(super) async fn default_update(
    api: &mut impl Api,
    grant: &Grant,
    target: &Head,
    commit: &Value,
    merge_base: Option<&str>,
) -> Result<()> {
    if !author(grant, commit) {
        return Err(Error::Revoked);
    }
    let entry = latest(api, grant, target).await?;
    let previous = entry.before.as_deref();
    if let Some(base) = merge_base {
        // A rebase-merge need not have the same last parent as a squash.
        return if entry.action == "pr_merge" && previous == Some(base) {
            Ok(())
        } else {
            Err(Error::Revoked)
        };
    }
    if entry.action == "branch_creation" && previous.is_none() && parent(commit)?.is_none() {
        return Ok(());
    }
    if entry.action != "push" || previous.is_none() {
        return Err(Error::Revoked);
    }
    if parent(commit)? == previous {
        return Ok(());
    }
    // The list endpoint gives commit metadata only. Never fetch the file
    // patches returned by the compare endpoint before validating provenance.
    let rows = api
        .get_page(
            &format!(
                "repos/{}/commits?sha={}&per_page=100",
                grant.full, target.sha
            ),
            Page::Commits(grant.repository_id),
        )
        .await?;
    let rows = rows.as_array().ok_or(Error::Invalid)?;
    if rows.len() > 100 {
        return Err(Error::Invalid);
    }
    let mut want = target.sha.as_str();
    let mut seen = std::collections::BTreeSet::new();
    for row in rows {
        if oid(&row["sha"])? != want
            || !seen.insert(want)
            || row["url"] != format!("https://api.github.com/repos/{}/commits/{want}", grant.full)
            || !author(grant, row)
        {
            return Err(Error::Revoked);
        }
        let next = parent(row)?.ok_or(Error::Invalid)?;
        if seen.len() == 1 && Some(next) != parent(commit)? {
            return Err(Error::Invalid);
        }
        if Some(next) == previous {
            return Ok(());
        }
        want = next;
    }
    Err(Error::Invalid)
}
