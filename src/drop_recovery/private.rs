use super::{Ax, Grant, Job, Value, RECOVERY_INVALID};
use crate::{pipe::source, sh::private};

const PREPARATION: &[&str] = &[
    "br",
    "mn",
    "base",
    "repro",
    "staged_red",
    "staged_green",
    "staged_discard",
    "red_output",
    "private_grant",
    "private_source",
    "private_preview",
];

// A retry can prepare new work on the same isolated volume. It cannot
// adopt an unproven checkout, another approval or an unfinished publication.
pub(super) fn validate(a: &Ax, grant: &Grant, job: &Job) -> Result<(), &'static str> {
    let bound = job.d.get("private_worker").is_some();
    let prepared = PREPARATION.iter().any(|key| job.d.get(*key).is_some());
    if !grant.private() {
        return if bound
            || job.d.get("private_grant").is_some()
            || job.d.get("private_source").is_some()
        {
            Err(RECOVERY_INVALID)
        } else {
            Ok(())
        };
    }
    if !grant.source_current(job)
        || prepared && (!bound || !source::approval_bound(job, &job.d))
        || bound
            && job.d["private_worker"]
                != private::reserve(a, job, grant).map_err(|_| RECOVERY_INVALID)?
        || ["old", "pr_ci_checkpoint", "rebase_intent"]
            .iter()
            .any(|key| job.d.get(*key).is_some())
    {
        return Err(RECOVERY_INVALID);
    }
    Ok(())
}

pub(super) fn reset(job: &Job, next: &mut Value) {
    if let Some(fields) = next.as_object_mut() {
        for &key in PREPARATION.iter().chain(&[
            "author",
            "ms",
            "hint",
            "va",
            "gi",
            "deferred_checkpoint",
            "deferred_count",
            "deferred_progress",
            "adaptive_route",
        ]) {
            fields.remove(key);
        }
        if job.d.get("private_worker").is_some() {
            fields.insert("h".into(), job.d["h"].clone());
        }
    }
}

// Verify the replacement source without trusting the previous checkout.
// The live Vet and worker still repeat this check at their own boundaries.
pub(super) async fn head(a: &Ax, grant: &Grant, job: &Job) -> Result<String, String> {
    let mut next = job.clone();
    reset(job, &mut next.d);
    let source = grant.source(&a.db, &next).await?.ok_or(RECOVERY_INVALID)?;
    Ok(source.base.sha)
}
