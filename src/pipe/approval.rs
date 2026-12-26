//! Bind the private owner's decision to one complete preview. A browser
//! revision identifies the displayed row. Authorization is always re-read
//! from the service database, including after writing the decision.
use super::review_input::{self, digest, Input};
use super::{publication_job_identity, Ax, Job, R, X};
use crate::{db::valid_git_sha, repository::Grant};
use rusqlite::{Connection, Error, Result};
use serde_json::{json, Value};

fn changed() -> X {
    X::Defer("Private review or approval changed; preserve checkout for reconciliation".into())
}

fn hex_field(value: &Value, len: usize) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == len
            && s.as_bytes()
                .iter()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}

fn complete(data: &Value) -> bool {
    let review = &data["last_review"];
    let proof = &review["input"];
    let Some(head) = proof["head"].as_str().filter(|s| valid_git_sha(s)) else {
        return false;
    };
    let Some(tree) = proof["tree"].as_str().filter(|s| valid_git_sha(s)) else {
        return false;
    };
    let Some(diff) = data["df"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= review_input::REVIEW_LIMIT)
    else {
        return false;
    };
    let Some(reviewer) = review["model"].as_str().filter(|s| !s.trim().is_empty()) else {
        return false;
    };
    data["base"]
        .as_str()
        .is_some_and(|base| valid_git_sha(base) && base != head)
        && data["pbase"] == data["base"]
        && !data["br"].as_str().unwrap_or("").trim().is_empty()
        && data["private_source"].is_object()
        && data["private_grant"].is_object()
        && hex_field(&data["private_worker"], 64)
        && hex_field(&data["private_preview"], 32)
        && proof["version"] == 1
        && proof["base"] == data["base"]
        && proof["diff_sha256"] == digest(diff)
        && hex_field(&proof["messages_sha256"], 64)
        && super::ci_tree_verified(data, tree)
        && data["ci_evidence"]["exit"] == 0
        && data["ci_evidence"]["candidate"] == head
        && review["verdict"]["ok"] == true
        && review_input::verdict(&review["verdict"])
        && review["t"]
            .as_i64()
            .is_some_and(|t| t >= data["ci_verified_at"].as_i64().unwrap_or(i64::MAX))
        && data["pt"].as_str().is_some_and(|s| !s.trim().is_empty())
        && data["pb"].as_str().is_some_and(|s| !s.trim().is_empty())
        && (data.get("author").is_none()
            || review_input::independent(data["author"].as_str().unwrap_or(""), reviewer))
}

fn binding(j: &Job, d: &Value, revision: &str) -> String {
    // Mutable retry, dispatch and rewrite receipts must not invalidate an
    // unchanged preview. Recompute all inputs that authorize a new effect.
    let fields = [
        "private_preview",
        "private_source",
        "private_grant",
        "private_worker",
        "h",
        "base",
        "pbase",
        "br",
        "old",
        "mn",
        "head",
        "author",
        "last_review",
        "ci_tree",
        "ci_verified_at",
        "ci_evidence",
        "proof",
        "f",
        "f0",
        "pt",
        "pb",
        "pb_footer",
        "df",
        "ms",
        "fx",
        "f",
    ];
    let data: Vec<_> = fields.iter().map(|name| &d[*name]).collect();
    digest(json!([revision, publication_job_identity(j), j.title, j.url, data]).to_string())
}

pub(crate) fn revision(j: &Job) -> Option<String> {
    (j.st == "approve"
        && complete(&j.d)
        && super::source::approval_bound(j, &j.d)
        && j.d["ap"] != true
        && j.d.get("private_approval").is_none())
    .then(|| {
        digest(
            json!([
                publication_job_identity(j),
                j.title,
                j.url,
                j.st,
                j.why,
                j.d
            ])
            .to_string(),
        )
    })
}

fn private(c: &Connection, d: &Value) -> Result<bool> {
    let installed: bool = c.query_row(
        "select exists(select 1 from private_installation)",
        [],
        |r| r.get(0),
    )?;
    if !installed
        && [
            "private_preview",
            "private_approval",
            "private_source",
            "private_worker",
            "private_grant",
        ]
        .iter()
        .any(|key| d.get(*key).is_some())
    {
        return Err(Error::InvalidQuery);
    }
    Ok(installed)
}

pub(super) fn allowed(c: &Connection, j: &Job, d: &Value) -> Result<bool> {
    if !private(c, d)? {
        return Ok(true);
    }
    if !complete(d)
        || !super::source::approval_bound(j, d)
        || !Grant::private_checkpoint(c, j, d)?
        || super::cancellation_requested_on(c, j.id)?
    {
        return Ok(false);
    }
    let automated_rebase = j.kind == "rebase" && d.get("author").is_none() && d["fx"] == "";
    if !automated_rebase && d["author"].as_str().is_none_or(|s| s.is_empty()) {
        return Ok(false);
    }
    let command: String =
        c.query_row("select ci from rp where full=? and on_=1", [&j.repo], |r| {
            r.get(0)
        })?;
    Ok(!command.trim().is_empty() && d["ci_evidence"]["command"] == command.trim())
}

pub(crate) fn approve(
    c: &Connection,
    id: i64,
    request: &Value,
    next: &mut Value,
) -> Result<Option<Job>> {
    if !private(c, next)? {
        return Ok(None);
    }
    let j = crate::db::Db::try_jg_on(c, id)?.ok_or(Error::InvalidQuery)?;
    if !allowed(c, &j, &j.d)?
        || ["pt", "pb"]
            .iter()
            .any(|name| request.get(*name).is_some_and(|v| !v.is_string()))
    {
        return Err(Error::InvalidQuery);
    }
    let revision = revision(&j).ok_or(Error::InvalidQuery)?;
    if request["revision"] != revision
        || !allowed(c, &j, next)?
        || next["pt"]
            .as_str()
            .is_none_or(|t| t.len() > 256 || t.chars().any(char::is_control))
        || next["pb"]
            .as_str()
            .is_none_or(|b| b.len() > 65_536 || b.contains('\0'))
    {
        return Err(Error::InvalidQuery);
    }
    next["private_approval"] = json!({"revision":revision,"binding":binding(&j,next,&revision)});
    Ok(Some(j))
}

pub(crate) fn retained(c: &Connection, before: Option<&Job>, next: &Value) -> Result<bool> {
    let Some(before) = before else {
        return Ok(!private(c, next)?);
    };
    let Some(after) = crate::db::Db::try_jg_on(c, before.id)? else {
        return Ok(false);
    };
    Ok(
        publication_job_identity(&after) == publication_job_identity(before)
            && after.title == before.title
            && after.url == before.url
            && after.st == "submit"
            && after.d == *next
            && allowed(c, &after, next)?,
    )
}

pub(super) async fn preview(a: &Ax, j: &Job, next: &mut Value) -> R<()> {
    let input = Input::capture(a, j, review_input::PREVIEW_LIMIT).await?;
    if a.coordinator.is_some() {
        input.require_ci(j)?;
        if j.d["last_review"]["input"] != input.receipt() || j.d.get("private_approval").is_some() {
            return Err(changed());
        }
        next["private_preview"] = json!(hex::encode(rand::random::<[u8; 16]>()));
    }
    next["df"] = json!(input.diff);
    next["pbase"] = json!(input.base);
    if a.coordinator.is_some()
        && !allowed(&a.db.0.lock().unwrap(), j, next).map_err(|_| changed())?
    {
        return Err(changed());
    }
    Ok(())
}

fn confirmed(j: &Job) -> bool {
    let d = &j.d;
    if d["ap"] != true {
        return d.get("private_approval").is_none();
    }
    let receipt = &d["private_approval"];
    let revision = &receipt["revision"];
    receipt.as_object().is_some_and(|obj| obj.len() == 2)
        && hex_field(revision, 64)
        && receipt["binding"] == binding(j, d, revision.as_str().unwrap_or_default())
}

pub(super) fn current(a: &Ax, j: &Job) -> R<()> {
    if a.coordinator.is_some()
        && (!confirmed(j)
            || super::needs_owner_approval(a, j)
            || !allowed(&a.db.0.lock().unwrap(), j, &j.d).map_err(|_| changed())?)
    {
        return Err(changed());
    }
    Ok(())
}

pub(super) fn candidate(a: &Ax, j: &Job, head: &str, tree: &str) -> R<()> {
    if a.coordinator.is_none() {
        return Ok(());
    }
    current(a, j)?;
    let reviewed = &j.d["last_review"]["input"];
    let expected = if j.d["sq"] == true {
        &j.d["private_rewritten_head"]
    } else {
        &reviewed["head"]
    };
    if !valid_git_sha(head) || expected != head || reviewed["tree"] != tree {
        return Err(changed());
    }
    Ok(())
}

pub(super) async fn before_rewrite(a: &Ax, j: &Job) -> R<()> {
    if a.coordinator.is_none() {
        return Ok(());
    }
    current(a, j)?;
    if j.d["sq"] != true && j.d.get("local_rewrite_intent").is_none() {
        let input = Input::capture(a, j, review_input::PREVIEW_LIMIT).await?;
        if j.d["last_review"]["input"] != input.receipt() {
            return Err(changed());
        }
    }
    Ok(())
}

// Confirmation of an earlier push is read-only. Creating a PR afterwards
// is a new effect, even when both were planned before the interruption.
pub(super) fn dispatch(a: &Ax, j: &Job, p: &Value, title: &str, body: &str) -> R<()> {
    if a.coordinator.is_none() {
        return Ok(());
    }
    crate::sh::private::verify_job(a, j).map_err(X::Defer)?;
    let head = p["head_sha"].as_str().ok_or_else(changed)?;
    candidate(a, j, head, &j.s("publish_tree"))?;
    if p["job"] != j.id
        || p["head"] != j.repo
        || p["branch"] != j.d["br"]
        || p["base_branch"] != j.d["mn"]
        || p["branch"] == p["base_branch"]
        || (j.kind == "fix"
            && (j.s("pt").trim() != title
                || j.d["pb"] != body
                || p["tests"] != j.d["f"]["tests"]
                || p["test_cmd"] != j.d["f"]["test_cmd"]))
    {
        return Err(changed());
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests;
