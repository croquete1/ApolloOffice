//! Branch-scoped serialization for Git pushes and subsequent PR creation.
//! An existing matching branch or PR does not imply a new remote effect.
use super::{publication_job_identity, submission_intent_current, Ax, Job, Value, R, X};
use crate::coordination::{self, Effect, Operation};
use crate::repository::Grant;
use serde_json::json;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Push,
    Create,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::Create => "create-pr",
        }
    }

    fn operation(self, grant: &Grant, j: &Job, p: &Value) -> R<Operation> {
        let field = |key: &str| {
            p[key]
                .as_str()
                .ok_or_else(|| X::Defer("Publication identity missing".into()))
        };
        let branch = field("branch")?;
        if j.repo != grant.full
            || field("head")? != j.repo
            || branch != j.s("br")
            || p["job"] != j.id
            || !crate::db::valid_git_sha(field("head_sha")?)
            || field("base_branch")? != j.s("mn")
        {
            return Err(X::Defer("Publication identity changed".into()));
        }
        Operation::branch(
            grant,
            branch,
            &[
                self.name(),
                &publication_job_identity(j).to_string(),
                field("head")?,
                branch,
                field("head_sha")?,
                field("base_branch")?,
                &j.s("base"),
                &j.s("publish_tree"),
            ],
        )
        .map_err(X::Defer)
    }

    pub(super) async fn reserve(
        self,
        a: &Ax,
        j: &Job,
        g: &Grant,
        p: &mut Value,
    ) -> R<Option<Effect>> {
        if a.coordinator.is_none() {
            return Ok(None);
        }
        submission_intent_current(a, j)?;
        coordination::ensure_job(a, g, j).await.map_err(X::Defer)?;
        let effect = self.operation(g, j, p)?.begin(a).await.map_err(X::Defer)?;
        let checked = async {
            g.verify_job(&a.db, j).await.map_err(X::Defer)?;
            super::check_human_review_remote(&a.db, j).await?;
            submission_intent_current(a, j)?;
            current(a, effect.as_ref())
        }
        .await;
        abort_on_error(a, effect.as_ref(), checked).await?;
        p["shared_operation"] = json!(self.name());
        Ok(effect)
    }

    pub(super) async fn confirm(self, a: &Ax, j: &Job, p: &Value) -> R<()> {
        let Some(marker) = p.get("shared_operation") else {
            // Legacy intent, or passive adoption of an existing target.
            return Ok(());
        };
        if marker != self.name() || a.coordinator.is_none() {
            return Err(X::Defer(
                "Shared publication receipt identity unavailable".into(),
            ));
        }
        let grant = Grant::for_receipt(&a.db, &j.repo)
            .map_err(|_| X::Defer("Publication binding unavailable".into()))?;
        let operation = self.operation(&grant, j, p)?;
        match self {
            Self::Push if j.kind == "fix" => {
                operation
                    .observed_push(a, &Self::Create.operation(&grant, j, p)?)
                    .await
            }
            _ => operation.observed(a).await,
        }
        .map_err(X::Defer)
    }
}

fn exact_branches(output: &str, base: &crate::origin::Head, topic: &crate::origin::Head) -> bool {
    let record = |h: &crate::origin::Head| format!("{}\trefs/heads/{}\n", h.sha, h.branch);
    let left = record(base);
    let right = record(topic);
    base.branch != topic.branch
        && (output == format!("{left}{right}") || output == format!("{right}{left}"))
}

pub(super) async fn verify_branches(a: &Ax, j: &Job, p: &Value) -> R<()> {
    let base = crate::origin::Head {
        branch: j.s("mn"),
        sha: j.s("base"),
    };
    let url = format!("{}{}.git", super::gitb(), j.repo);
    let main = format!("refs/heads/{}", base.branch);
    let valid = if a.coordinator.is_some() {
        let grant = Grant::read(&a.db, &j.repo, Some(j.id)).map_err(X::Defer)?;
        let topic = crate::origin::Head {
            branch: j.s("br"),
            sha: p["head_sha"].as_str().unwrap_or_default().into(),
        };
        crate::origin::published_topic(&a.db, &grant, j.id, &topic)
            .await
            .map_err(X::Defer)?;
        let name = format!("refs/heads/{}", topic.branch);
        let out = super::lg(
            a,
            &j.repo,
            &["ls-remote", "--refs", &url, &main, &name],
            true,
            120,
        )
        .await;
        out.c == 0 && exact_branches(&out.o, &base, &topic) && grant.current(&a.db, Some(j.id))
    } else {
        let remote = super::lok(a, &j.repo, &["ls-remote", "--refs", &url, &main], true, 120)
            .await
            .map_err(|error| {
                X::Defer(format!(
                    "Publication base verification unavailable: {error}"
                ))
            })?;
        super::remote_branch_sha(&remote, &base.branch)?.as_deref() == Some(base.sha.as_str())
    };
    if !valid {
        return Err(X::Defer("Publication base changed or topic unconfirmed; retain confirmed push for reconciliation".into()));
    }
    Ok(())
}

pub(super) fn current(a: &Ax, effect: Option<&Effect>) -> R<()> {
    if !coordination::dispatch_current(a, effect) {
        return Err(X::Defer("Shared publication authorization changed".into()));
    }
    Ok(())
}

// Call only before the target command has started.
pub(super) async fn abort_on_error<T>(a: &Ax, effect: Option<&Effect>, result: R<T>) -> R<T> {
    if result.is_err() {
        coordination::finish(a, effect.cloned(), false)
            .await
            .map_err(X::Defer)?;
    }
    result
}
