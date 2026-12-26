//! Evidence shared by the independent Reviewer, the owner's preview and
//! private publication. Resolve HEAD once. Compare immutable objects only.
use super::{
    ci_snapshot, ci_tree_verified, git_observation, require_ci_snapshot, Ax, Job, CI_OBJECT_GUARD,
    R, X,
};
use crate::db::valid_git_sha;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(super) const PREVIEW_LIMIT: usize = 120_000;
pub(super) const REVIEW_LIMIT: usize = 60_000;
const LOG_LIMIT: usize = 60_000;
const RANGE_LIMIT: usize = 40_000;

fn invalid() -> X {
    X::Defer("Incomplete, oversized or changed review input; manual inspection required".into())
}

pub(super) fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) struct Input {
    pub(super) base: String,
    pub(super) head: String,
    pub(super) tree: String,
    pub(super) diff: String,
    pub(super) messages: String,
}

fn bounded(raw: &str, limit: usize) -> R<&str> {
    if raw.len() > limit
        || raw.trim().is_empty()
        || raw.contains(['\0', char::REPLACEMENT_CHARACTER])
    {
        return Err(invalid());
    }
    Ok(raw)
}

impl Input {
    fn parse(raw: &str, base: &str, limit: usize, private: bool) -> R<Self> {
        let mut fields = raw.split('\0');
        let mut next = || fields.next().ok_or_else(invalid);
        let before = super::parse_ci_snapshot(next()?)?;
        let observed = next()?.strip_suffix('\n').ok_or_else(invalid)?;
        let diff = next()?;
        let messages = next()?;
        let after = super::parse_ci_snapshot(next()?)?;
        if fields.next().is_some() || !valid_git_sha(base) || observed != base || before != after {
            return Err(invalid());
        }
        // Legacy local diagnostics may inspect a clean, unchanged checkout.
        // An empty range must have two complete, explicitly empty fields.
        if before.0 == base {
            if private || !diff.is_empty() || !messages.is_empty() {
                return Err(invalid());
            }
        } else {
            bounded(diff, limit)?;
            bounded(messages, LOG_LIMIT)?;
            if !diff.starts_with("diff --git ")
                || !diff.ends_with('\n')
                || diff.lines().any(|line| line == "GIT binary patch")
                || messages.lines().next() != Some(before.0.as_str())
                || !messages.ends_with('\n')
            {
                return Err(invalid());
            }
        }
        Ok(Self {
            base: base.to_owned(),
            head: before.0,
            tree: before.1,
            diff: diff.to_owned(),
            messages: messages.to_owned(),
        })
    }

    pub(super) async fn capture(a: &Ax, j: &Job, limit: usize) -> R<Self> {
        let base = j.s("base");
        if !valid_git_sha(&base) {
            return Err(invalid());
        }
        // Every command has its own exit check. The outer random boundaries
        // detect truncation by the transport, including an omitted prefix.
        let script = format!(
            r#"{CI_OBJECT_GUARD}
head=$(git rev-parse --verify 'HEAD^{{commit}}') || exit 1
git rev-parse "$head" "$head^{{tree}}" || exit 1
printf '\0' || exit 1
git rev-parse --verify '{base}^{{commit}}' || exit 1
printf '\0' || exit 1
git diff --no-color --no-ext-diff --no-textconv --no-renames --ignore-submodules=none --submodule=short --binary --full-index {base}.."$head" -- || exit 1
printf '\0' || exit 1
git log --no-color --no-decorate --no-show-signature --no-notes --encoding=none --format='%H%n%B' {base}.."$head" -- || exit 1
printf '\0' || exit 1
{CI_OBJECT_GUARD}
git rev-parse HEAD 'HEAD^{{tree}}'"#
        );
        let raw = git_observation(a, j, &script).await?;
        Self::parse(&raw, &base, limit, a.coordinator.is_some())
    }

    pub(super) fn receipt(&self) -> Value {
        json!({
            "version":1,"base":self.base,"head":self.head,"tree":self.tree,
            "diff_sha256":digest(&self.diff),"messages_sha256":digest(&self.messages)
        })
    }

    pub(super) fn require_ci(&self, j: &Job) -> R<()> {
        if j.d["base"] != self.base
            || !ci_tree_verified(&j.d, &self.tree)
            || j.d["ci_evidence"]["candidate"] != self.head
            || j.d["ci_evidence"]["exit"] != 0
            || j.d["ci_evidence"]["command"]
                .as_str()
                .is_none_or(|value| value.trim().is_empty())
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) async fn confirm(&self, a: &Ax, j: &Job) -> R<()> {
        super::kill(a, j)?;
        require_ci_snapshot(
            &(self.head.clone(), self.tree.clone()),
            &ci_snapshot(a, j).await?,
        )
    }

    pub(super) async fn range_diff(&self, a: &Ax, j: &Job) -> R<String> {
        let old = j.s("old");
        if !valid_git_sha(&old) {
            return Err(invalid());
        }
        let base = &self.base;
        let head = &self.head;
        // A rebase may drop a commit already present upstream. Deriving
        // the old range from the new commit count can omit that change.
        let script = format!(
            r#"{CI_OBJECT_GUARD}
ancestor=$(git merge-base --all {old} {base}) || exit 1
printf '%s\0' "$ancestor" || exit 1
[[ "$ancestor" =~ ^[0-9a-f]{{40}}$ ]] || exit 1
git range-diff --no-color --no-ext-diff --no-textconv "$ancestor"..{old} {base}..{head}"#
        );
        let raw = git_observation(a, j, &script).await?;
        let (ancestor, range) = raw.split_once('\0').ok_or_else(invalid)?;
        if !valid_git_sha(ancestor) {
            return Err(invalid());
        }
        Ok(bounded(range, RANGE_LIMIT)?.to_owned())
    }
}

pub(super) fn verdict(value: &Value) -> bool {
    let Some(ok) = value["ok"].as_bool() else {
        return false;
    };
    let issues = match value.get("issues") {
        None => &[][..],
        Some(Value::Array(rows)) => rows.as_slice(),
        _ => return false,
    };
    ok == issues.is_empty()
        && issues
            .iter()
            .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
        && value.get("text").is_none_or(|v| {
            ok && v.as_object().is_some_and(|fields| {
                fields.iter().all(|(name, entry)| {
                    matches!(name.as_str(), "title" | "cause" | "fix" | "untouched")
                        && entry.is_string()
                })
            })
        })
}

pub(super) fn independent(author: &str, reviewer: &str) -> bool {
    !author.trim().is_empty()
        && !reviewer.trim().is_empty()
        && crate::routing::independent_model(author, reviewer)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_complete_diff_on_the_same_git_objects_is_reviewable() {
        let base = "a".repeat(40);
        let head = "b".repeat(40);
        let tree = "c".repeat(40);
        let diff = "diff --git a/a b/a\n+candidate\n";
        let snapshot = format!("{head}\n{tree}\n");
        let body = format!("{snapshot}\0{base}\n\0{diff}\0{head}\ncommit message\n\0{snapshot}");
        let input = Input::parse(&body, &base, diff.len(), true).unwrap();
        assert_eq!(input.diff, diff);
        assert_eq!(input.receipt()["head"], head);
        assert!(Input::parse(&body, &base, diff.len() - 1, true).is_err());
        for malformed in [
            body.replace(&base, &tree),
            body.replacen(&head, &base, 1),
            body.replacen(&tree, &base, 1),
            body.replace(diff, ""),
            body.replace(diff, diff.trim_end()),
            body.replace("+candidate", "GIT binary patch"),
            body.replace("+candidate", "\u{fffd}"),
            body.replace("commit message", "msg\0extra"),
            body.replace(&format!("{head}\ncommit"), &format!("{tree}\ncommit")),
            format!("{body}\0extra"),
        ] {
            assert!(Input::parse(&malformed, &base, REVIEW_LIMIT, true).is_err());
        }
        let empty = format!("{snapshot}\0{head}\n\0\0\0{snapshot}");
        assert!(Input::parse(&empty, &head, REVIEW_LIMIT, false).is_ok());
        assert!(Input::parse(&empty, &head, REVIEW_LIMIT, true).is_err());
    }

    #[test]
    fn reviewer_verdict_must_be_consistent_and_independent() {
        for value in [
            json!({"ok":true}),
            json!({"ok":true,"text":{},"issues":[]}),
            json!({"ok":false,"issues":["preserve the existing file"]}),
        ] {
            assert!(verdict(&value));
        }
        for value in [
            json!({"ok":"true"}),
            json!({"ok":true,"issues":["unresolved"]}),
            json!({"ok":true,"issues":null}),
            json!({"ok":false,"issues":[" "]}),
            json!({"ok":false,"issues":["real",false]}),
            json!({"ok":false}),
            json!({"ok":true,"text":{"title":false}}),
            json!({"ok":true,"text":{"arbitrary":1}}),
        ] {
            assert!(!verdict(&value));
        }
        assert!(!independent("cc:sonnet", "claude-sonnet-5-5"));
        assert!(!independent("codex:", "codex:gpt-6"));
        assert!(!independent("", "codex:"));
        assert!(independent("cc:sonnet", "codex:"));
    }
}
