//! An operation has a stable resource key and a distinct payload fingerprint.
//! Reconciliation may close only that exact intent, even after revocation.
use super::{
    acquire_or_reserve, digest, ledger, remote, Api, Effect, Entry, Error, Grant, Phase, Result,
    Stage, Task, OWNER,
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

type Pending<'a> = dyn Fn(&rusqlite::Connection) -> rusqlite::Result<bool> + Sync + 'a;

// A receipt may outlive activation. It can read the original target and
// complete the exact shared intent, never reserve or dispatch a new effect.
pub(crate) struct Receipt<'a> {
    operation: &'a Operation,
    coordinator: &'a super::Coordinator,
    db: &'a Db,
    pending: &'a Pending<'a>,
}

impl Receipt<'_> {
    pub(crate) fn db(&self) -> &Db {
        self.db
    }

    pub(crate) fn grant(&self) -> &Grant {
        &self.operation.grant
    }

    pub(crate) fn for_pull(&self, number: i64) -> bool {
        Task::pull(self.grant(), number).is_ok_and(|task| task == self.operation.task)
    }

    pub(crate) fn covers(&self, requested: &Operation) -> bool {
        self.operation.grant == requested.grant
            && self.operation.task == requested.task
            && self.operation.fingerprint == requested.fingerprint
    }

    pub(super) fn stage(&self) -> Option<Stage> {
        let c = self.db.0.lock().unwrap();
        let instance = self.coordinator.instance();
        if !self.coordinator.bound_to(&c)
            || !self.grant().receipt_bound(&c, instance)
            || !(self.pending)(&c).ok()?
        {
            return None;
        }
        Some(self.operation.saved(&c, instance).ok()?.stage)
    }

    pub(crate) fn readable(&self) -> bool {
        self.stage().is_some_and(|stage| stage != Stage::Creating)
    }

    pub(crate) async fn observed(&self) -> Outcome<()> {
        let mut transport = self.coordinator.transport(self.db);
        transport.receipt = Some(self);
        self.operation
            .complete(&mut transport, self.db, self.coordinator.instance())
            .await
            .map_err(|_| "Shared receipt unavailable. Do not retry the delivery.".to_owned())
    }
}

// The synchronous reservation receives exactly the intent verified by
// admit. Rebuild the expected operation from the local transaction inputs.
pub(crate) struct Dispatch<'a> {
    pub(crate) db: &'a Db,
    effect: Option<&'a Effect>,
}

impl<'a> Dispatch<'a> {
    #[cfg(test)]
    pub(crate) fn local(db: &'a Db) -> Self {
        Self { db, effect: None }
    }

    pub(crate) fn snapshot(&self) -> Option<Effect> {
        self.effect.cloned()
    }

    pub(crate) fn current_in(
        &self,
        c: &rusqlite::Connection,
        repo: &str,
        expected: impl FnOnce(&Grant) -> Outcome<Operation>,
    ) -> bool {
        dispatch_current_in(c, self.effect)
            && self.effect.is_none_or(|effect| {
                effect.grant.full == repo
                    && expected(&effect.grant).is_ok_and(|op| op.matches(effect))
            })
    }
}

impl Operation {
    pub(crate) fn matches(&self, effect: &Effect) -> bool {
        self.grant == effect.grant
            && self.task.0 == effect.entry.record.task
            && effect.entry.record.operation.as_ref() == Some(&self.fingerprint)
    }

    // A prior admission cannot authorize another generation, payload or
    // target. Check the exact dispatch and its business receipt together.
    pub(crate) fn authorizes_pull(
        &self,
        a: &Ax,
        grant: &Grant,
        number: i64,
        effect: &Effect,
        pending: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<bool>,
    ) -> bool {
        Task::pull(grant, number).is_ok_and(|task| task == self.task)
            && self.authorizes(a, grant, effect, pending)
    }

    pub(crate) fn authorizes(
        &self,
        a: &Ax,
        grant: &Grant,
        effect: &Effect,
        pending: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<bool>,
    ) -> bool {
        if &self.grant != grant || !self.matches(effect) || !dispatch_active(a, Some(effect)) {
            return false;
        }
        let mut c = a.db.0.lock().unwrap();
        let Ok(tx) = c.transaction() else {
            return false;
        };
        let authorized = dispatch_current_in(&tx, Some(effect))
            && matches!(grant.current_in(&tx, None), Ok(true))
            && matches!(pending(&tx), Ok(true));
        authorized && tx.commit().is_ok()
    }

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

    // Keep the cross-machine exclusion key for this base. A target-aware
    // ticket must never be recoverable as a historical HEAD-only intent.
    pub(crate) fn bound_merge(
        grant: &Grant,
        scope: crate::origin::merge::Scope<'_>,
        target: &crate::origin::merge::Target,
    ) -> Outcome<Self> {
        if !target.valid(scope.base_sha) {
            return Err("Invalid merge target".into());
        }
        let binding = serde_json::to_string(target).map_err(|_| "Invalid merge target")?;
        let mut op = Self::merge(grant, scope.number, scope.base, scope.base_sha, scope.head)?;
        op.fingerprint = digest(&["squash-v2", &op.fingerprint, &binding]);
        Ok(op)
    }

    pub(crate) fn reply(grant: &Grant, row: &serde_json::Value) -> Outcome<Self> {
        let number = row["num"].as_i64().ok_or("Missing reply target")?;
        let part = |key: &str| row[key].as_str().ok_or("Incomplete reply identity");
        if part("repo")? != grant.full {
            return Err("Reply repository changed".into());
        }
        Self::pull(
            grant,
            number,
            &[
                "watcher-comment",
                part("id")?,
                part("author")?,
                part("source_head")?,
                part("body")?,
            ],
        )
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
        let entry = acquire_or_reserve(
            api,
            db,
            &self.grant,
            &self.task,
            instance,
            Some(&self.fingerprint),
        )
        .await?;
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

    // A target read can outlive our observation of the shared ref. Validate
    // the intent again before making any local reservation for the command.
    pub(crate) async fn admit<T>(
        &self,
        a: &Ax,
        verify: impl std::future::Future<Output = Outcome<bool>>,
        reserve: impl FnOnce(Dispatch<'_>) -> Outcome<Option<T>>,
    ) -> Outcome<Option<T>> {
        let effect = self.begin(a).await?;
        let prepared = async {
            if !verify.await? {
                return Ok(None);
            }
            recheck_dispatch(a, effect.as_ref()).await?;
            reserve(Dispatch {
                db: &a.db,
                effect: effect.as_ref(),
            })
        }
        .await;
        if matches!(&prepared, Ok(Some(_))) && dispatch_current(a, effect.as_ref()) {
            return prepared;
        }
        super::finish(a, effect, false).await?;
        match prepared {
            Ok(Some(_)) => Err("Shared operation authorization changed".into()),
            other => other,
        }
    }

    pub(crate) fn receipt<'a>(
        &'a self,
        a: &'a Ax,
        pending: &'a Pending<'a>,
    ) -> Outcome<Receipt<'a>> {
        let coordinator = a
            .coordinator
            .as_ref()
            .ok_or("Private installation unavailable")?;
        Ok(Receipt {
            operation: self,
            coordinator,
            db: &a.db,
            pending,
        })
    }

    fn saved(&self, c: &rusqlite::Connection, instance: &str) -> Result<Entry> {
        let saved = ledger::load(c, &self.task.0)?.ok_or(Error::Storage)?;
        if self.grant.owner_id != OWNER
            || saved.record.instance != instance
            || saved.record.operation.as_deref() != Some(&self.fingerprint)
            || !matches!(saved.record.phase, Phase::Confirmed | Phase::Intent)
        {
            return Err(Error::Conflict);
        }
        ledger::check(c, &self.grant, &saved, false)?;
        Ok(saved)
    }

    fn ready(&self, c: &rusqlite::Connection, instance: &str) -> Result<Entry> {
        let saved = self.saved(c, instance)?;
        if saved.stage == Stage::Creating {
            return Err(Error::Conflict);
        }
        Ok(saved)
    }

    // Only call after obtaining independent, positive evidence at the target.
    // No target write (or claim of a missing task) is allowed on this path.
    pub(super) async fn complete(
        &self,
        api: &mut (impl Api + Send),
        db: &Db,
        instance: &str,
    ) -> Result<()> {
        let saved = self.ready(&db.0.lock().unwrap(), instance)?;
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

fn dispatch_active(a: &Ax, effect: Option<&Effect>) -> bool {
    match (a.coordinator.as_ref(), effect) {
        (None, None) => true,
        (Some(c), Some(e)) => {
            !a.drain.load(Ordering::SeqCst) && e.entry.record.instance == c.instance
        }
        _ => false,
    }
}

pub(crate) fn dispatch_current(a: &Ax, effect: Option<&Effect>) -> bool {
    dispatch_active(a, effect) && dispatch_current_in(&a.db.0.lock().unwrap(), effect)
}

pub(crate) fn dispatch_current_in(db: &rusqlite::Connection, effect: Option<&Effect>) -> bool {
    let Some(effect) = effect else {
        return matches!(ledger::observed_identity(db), Ok(None));
    };
    effect.entry.stage == Stage::Confirmed
        && effect.entry.record.phase == Phase::Intent
        && ledger::check(db, &effect.grant, &effect.entry, true).is_ok()
}

pub(crate) async fn recheck_dispatch(a: &Ax, effect: Option<&Effect>) -> Outcome<()> {
    if !dispatch_current(a, effect) {
        return Err("Shared operation authorization changed".into());
    }
    if let (Some(c), Some(effect)) = (a.coordinator.as_ref(), effect) {
        c.recheck_entry(&a.db, &effect.grant, &effect.entry)
            .await
            .map_err(|_| "Shared operation intent unconfirmed")?;
        if a.drain.load(Ordering::SeqCst) {
            return Err("Work suspended during coordination".into());
        }
    }
    Ok(())
}
