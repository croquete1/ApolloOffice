//! An operation has a stable resource key and a distinct payload fingerprint.
//! Reconciliation may close only that exact intent, even after revocation.
use super::{
    acquire, digest, ledger, remote, Api, Effect, Entry, Error, Grant, Phase, Result, Stage, Task,
    OWNER,
};
use crate::app::Ax;
use crate::db::Db;
use std::sync::atomic::Ordering;

type Outcome<T> = std::result::Result<T, String>;

pub(crate) struct Operation {
    task: Task,
    grant: Grant,
    fingerprint: String,
}

impl Operation {
    pub(super) fn new(grant: &Grant, task: Task, parts: &[&str]) -> Result<Self> {
        if parts.is_empty() || parts.iter().any(|part| part.is_empty()) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            task,
            grant: grant.clone(),
            fingerprint: digest(parts),
        })
    }

    pub(crate) fn merge(
        grant: &Grant,
        number: i64,
        base: &str,
        sha: &str,
        head: &str,
    ) -> Outcome<Self> {
        if number <= 0
            || base.is_empty()
            || !crate::db::valid_git_sha(sha)
            || !crate::db::valid_git_sha(head)
        {
            return Err("Invalid merge identity".into());
        }
        let key = digest(&[base, sha]);
        Self::new(
            grant,
            Task::new(grant, "merge-base", &key),
            &["squash", &number.to_string(), base, sha, head],
        )
        .map_err(|_| "Invalid merge identity".into())
    }

    pub(crate) fn pull(grant: &Grant, number: i64, parts: &[&str]) -> Outcome<Self> {
        Task::pull(grant, number)
            .and_then(|task| Self::new(grant, task, parts))
            .map_err(|_| "Invalid PR operation identity".into())
    }

    pub(crate) fn branch(grant: &Grant, branch: &str, parts: &[&str]) -> Outcome<Self> {
        if branch.is_empty() || branch.trim() != branch || branch.chars().any(char::is_control) {
            return Err("Invalid publication branch".into());
        }
        Self::new(grant, Task::new(grant, "branch", branch), parts)
            .map_err(|_| "Invalid publication operation identity".into())
    }

    pub(super) async fn reserve(
        &self,
        api: &mut (impl Api + Send),
        db: &Db,
        instance: &str,
    ) -> Result<Effect> {
        let prior = acquire(api, db, &self.grant, &self.task, instance).await?;
        let next = prior.next(Phase::Intent, &self.fingerprint)?;
        let entry = remote::publish(api, db, &self.grant, Some(&prior), next, true).await?;
        Ok(Effect {
            entry,
            grant: self.grant.clone(),
        })
    }

    pub(crate) async fn begin(&self, a: &Ax) -> Outcome<Option<Effect>> {
        let Some(c) = a.coordinator.as_ref() else {
            return Ok(None);
        };
        if a.drain.load(Ordering::SeqCst) {
            return Err("Work suspended during coordination".into());
        }
        self.reserve(&mut c.transport(&a.db), &a.db, &c.instance)
            .await
            .map(Some)
            .map_err(|_| "Shared operation reservation unavailable".into())
    }

    // The future must only validate and reserve locally. Run final reads
    // after the shared intent and never retry a dispatched target command.
    pub(crate) async fn admit<T>(
        &self,
        a: &Ax,
        prepare: impl std::future::Future<Output = Outcome<Option<T>>>,
    ) -> Outcome<Option<T>> {
        let effect = self.begin(a).await?;
        let prepared = prepare.await;
        if matches!(&prepared, Ok(Some(_))) && dispatch_current(a, effect.as_ref()) {
            return prepared;
        }
        super::finish(a, effect, false).await?;
        match prepared {
            Ok(Some(_)) => Err("Shared operation authorization changed".into()),
            other => other,
        }
    }

    // Only call after obtaining independent, positive evidence at the target.
    // No target write (or claim of a missing task) is allowed on this path.
    pub(super) async fn complete(
        &self,
        api: &mut (impl Api + Send),
        db: &Db,
        instance: &str,
    ) -> Result<()> {
        let saved = ledger::load(&db.0.lock().unwrap(), &self.task.0)?.ok_or(Error::Storage)?;
        if self.grant.owner_id != OWNER
            || saved.record.instance != instance
            || saved.record.operation.as_deref() != Some(&self.fingerprint)
            || saved.stage == Stage::Creating
            || !matches!(saved.record.phase, Phase::Confirmed | Phase::Intent)
        {
            return Err(Error::Conflict);
        }
        ledger::check(&db.0.lock().unwrap(), &self.grant, &saved, false)?;
        remote::repository(api).await?;
        remote::verify(api, &saved).await?;
        let confirmed = remote::confirm(db, &self.grant, saved, false)?;
        if confirmed.record.phase == Phase::Intent {
            let next = confirmed.next(Phase::Confirmed, &self.fingerprint)?;
            remote::publish(api, db, &self.grant, Some(&confirmed), next, false).await?;
        }
        Ok(())
    }

    pub(crate) async fn observed(&self, a: &Ax) -> Outcome<()> {
        let Some(c) = a.coordinator.as_ref() else {
            return Ok(());
        };
        self.complete(&mut c.transport(&a.db), &a.db, &c.instance)
            .await
            .map_err(|_| {
                "Shared operation confirmation unavailable. Do not retry the delivery.".into()
            })
    }

    async fn confirm_before_retry(
        &self,
        api: &mut (impl Api + Send),
        db: &Db,
        instance: &str,
        next: &Operation,
    ) -> Result<()> {
        let saved = ledger::load(&db.0.lock().unwrap(), &self.task.0)?.ok_or(Error::Storage)?;
        if saved.record.phase != Phase::NotSent {
            return self.complete(api, db, instance).await;
        }
        if self.task.0 != next.task.0
            || self.grant != next.grant
            || saved.record.instance != instance
            || saved.record.operation.as_deref() != Some(&next.fingerprint)
            || saved.stage == Stage::Creating
        {
            return Err(Error::Conflict);
        }
        let prior = |latest: &Entry| {
            ledger::previous_confirmation(
                &db.0.lock().unwrap(),
                &self.grant,
                latest,
                &self.fingerprint,
            )
        };
        let original = prior(&saved)?;
        remote::repository(api).await?;
        remote::verify_unsent_history(api, &original, &saved).await?;
        let confirmed = remote::confirm(db, &self.grant, saved, false)?;
        if prior(&confirmed)? != original {
            return Err(Error::Storage);
        }
        Ok(())
    }

    pub(crate) async fn observed_push(&self, a: &Ax, creation: &Operation) -> Outcome<()> {
        let c = a
            .coordinator
            .as_ref()
            .ok_or("Private coordination unavailable")?;
        self.confirm_before_retry(&mut c.transport(&a.db), &a.db, &c.instance, creation)
            .await
            .map_err(|_| "Shared push confirmation unavailable. Do not retry the delivery.".into())
    }
}

pub(crate) fn dispatch_current(a: &Ax, effect: Option<&Effect>) -> bool {
    match (a.coordinator.as_ref(), effect) {
        (None, None) => true,
        (Some(c), Some(effect)) => {
            let Entry { record, stage, .. } = &effect.entry;
            !a.drain.load(Ordering::SeqCst)
                && *stage == Stage::Confirmed
                && record.phase == Phase::Intent
                && record.instance == c.instance
                && ledger::check(&a.db.0.lock().unwrap(), &effect.grant, &effect.entry, true)
                    .is_ok()
        }
        _ => false,
    }
}
