//! The GitHub authorization and the object consumed by Git must agree.
//! Reconciliation of an already attempted publication uses a separate path.
use super::{bslug, check_review_checkout, rebase_base_matches, review_bound_head, Ax, Job, R, X};
use crate::origin::{branch_segment, Head, Snapshot, Verified};
use crate::repository::Grant;
use serde_json::{json, Value};

mod git;
#[cfg(test)]
mod tests;
pub(super) use git::{fetch, flags, remote, request, validate_mirror};

const STALE: &str = "Unverified or changed private source; preserve checkout for reconciliation";

fn changed() -> X {
    X::Defer(STALE.into())
}

pub(super) fn selected(source: &Snapshot) -> &Head {
    source.topic.as_ref().unwrap_or(&source.base)
}

fn recorded(j: &Job, source: &Snapshot) -> bool {
    let Some(stored) = j.d.get("private_source") else {
        return !["br", "base", "old", "pr_ci_checkpoint", "rebase_intent"]
            .iter()
            .any(|k| j.d.get(*k).is_some())
            && !super::has_staged_checkpoint(j)
            && j.st != "submit";
    };
    if stored != &json!(source) || j.d["mn"] != source.base.branch {
        return false;
    }
    let head = selected(source);
    if let Some(topic) = &source.topic {
        if j.d["old"] != topic.sha || j.d["br"] != topic.branch {
            return false;
        }
    } else if j.d["br"] != bslug(j) {
        return false;
    }
    // A prepared PR starts on the topic. Merge validation compares the
    // topic against the base; a completed rebase also advances its CI base.
    j.d["base"] == head.sha
        || (matches!(j.kind.as_str(), "mergecheck" | "rebase") && j.d["base"] == source.base.sha)
}

fn target_matches(j: &Job, source: &Snapshot, pr: Option<&Value>) -> bool {
    let base = &source.base;
    if matches!(j.kind.as_str(), "fix" | "hunt") {
        return source.topic.is_none()
            && j.d.get("at").is_none_or(|v| v == "" || v == &base.sha)
            && j.d
                .get("actions")
                .is_none_or(|v| v["sha"] == base.sha && v["branch"] == base.branch);
    }
    let (Some(topic), Some(row), Some(number)) = (&source.topic, pr, j.pr) else {
        return false;
    };
    if number <= 0
        || row["number"] != number
        || row["state"] != "open"
        || row["merged"] != false
        || j.d["branch"] != topic.branch
        || !j.s("head").eq_ignore_ascii_case(&j.repo)
        || check_review_checkout(j, &topic.sha).is_err()
        || rebase_base_matches(j, &base.branch, &base.sha).is_err()
    {
        return false;
    }
    match j.kind.as_str() {
        "review" => {
            let pair = (j.d.get("steward_base_ref"), j.d.get("steward_base_sha"));
            matches!(review_bound_head(j), Ok(Some(_)))
                && match pair {
                    (None, None) => j.d.get("steward_review_id").is_none(),
                    (Some(branch), Some(sha)) => branch == &base.branch && sha == &base.sha,
                    _ => false,
                }
        }
        "rebase" => matches!(review_bound_head(j), Ok(Some(_))),
        "mergecheck" => {
            row["draft"] == false
                && j.d["expected_head"] == topic.sha
                && j.d["expected_base"] == base.sha
        }
        _ => false,
    }
}

pub(crate) fn validate(j: &Job, verified: Verified) -> Result<Snapshot, String> {
    let mut source = verified.snapshot;
    // A follow-up fix can reference an earlier PR for context. It still
    // starts from the approved default branch, never from that PR's ref.
    if matches!(j.kind.as_str(), "fix" | "hunt") {
        source.topic = None;
    }
    if !target_matches(j, &source, verified.pull.as_ref()) || !recorded(j, &source) {
        return Err(STALE.into());
    }
    Ok(source)
}

pub(super) async fn load(a: &Ax, j: &Job) -> R<(Grant, Option<Snapshot>)> {
    crate::sh::private::verify_job(a, j).map_err(X::Defer)?;
    let grant = Grant::read(&a.db, &j.repo, Some(j.id)).map_err(X::Defer)?;
    if grant.private() != a.coordinator.is_some() {
        return Err(changed());
    }
    let snapshot = grant.source(&a.db, j).await.map_err(X::Defer)?;
    Ok((grant, snapshot))
}

pub(super) async fn refresh(a: &Ax, j: &Job, grant: &Grant, expected: Option<&Snapshot>) -> R<()> {
    super::kill(a, j)?;
    if grant.private() != a.coordinator.is_some()
        || grant.source(&a.db, j).await.map_err(X::Defer)?.as_ref() != expected
    {
        return Err(changed());
    }
    super::kill(a, j)
}

pub(super) async fn resumed(a: &Ax, j: &Job) -> R<Option<Snapshot>> {
    if a.coordinator.is_none() {
        if j.d.get("private_source").is_some()
            || j.d.get("private_grant").is_some()
            || j.d.get("private_worker").is_some()
        {
            return Err(changed());
        }
        return Ok(None);
    }
    if j.d.get("private_source").is_none() {
        return Err(changed());
    }
    let (_, source) = load(a, j).await?;
    Ok(source)
}

pub(super) fn check(actual: &str, expected: Option<&Head>) -> R<()> {
    if expected.is_some_and(|head| head.sha != actual) {
        return Err(changed());
    }
    Ok(())
}

pub(super) fn checkout(branch: &str, oid: &str) -> R<String> {
    if branch_segment(branch).is_err() || !crate::db::valid_git_sha(oid) {
        return Err(changed());
    }
    Ok(format!("git --no-replace-objects -c core.hooksPath=/dev/null checkout --no-recurse-submodules -q -B {} {} && git --no-replace-objects rev-parse --verify HEAD", super::q(branch), super::q(oid)))
}
