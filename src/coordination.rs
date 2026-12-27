//! Distributed claims live in the private control repository. Only the exact
//! confirmed writer can advance a task. There is no expiry or force-push.
use crate::db::{Db, Job};
use crate::github_http::{Api, Error, GitHub, Page, Result};
use crate::repository::Grant;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod ledger;
mod operation;
mod profile;
mod remote;
#[cfg(test)]
pub(crate) mod tests;
pub(crate) use ledger::schema;
pub(crate) use operation::{
    dispatch_current, dispatch_current_in, recheck_dispatch, Dispatch, Operation, Receipt,
};

pub(crate) const OWNER: i64 = 16_768_315;
const ROOT: &str = "9ddeedddcaf585d2f83cc4e3c3f034d2b2ab27a3";
const TREE: &str = "6336234105541323438bbdd2c9fab080fd50742d";
const CONTROL: &str = "croquete1/ApolloOffice-coordination";
const LIMIT: u32 = 32;

pub(crate) struct Coordinator {
    instance: String,
    api: Backend,
}

#[derive(Clone)]
enum Backend {
    GitHub(GitHub),
    #[cfg(test)]
    Fixture(tests::Fixture),
}

pub(crate) fn identifier(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        && !s.bytes().all(|b| b == b'0')
}

#[cfg(windows)]
pub(crate) fn check_provisioning(db: &Db, instance: &str) -> Result<()> {
    let c = db.0.lock().unwrap();
    if !identifier(instance, 32) || ledger::observed_identity(&c)?.is_some_and(|id| id != instance)
    {
        return Err(Error::Revoked);
    }
    Ok(())
}

pub(crate) fn valid_credential(token: &str) -> bool {
    token.starts_with("github_pat_") && GitHub::valid_token(token)
}

fn digest(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for piece in parts {
        hash.update((piece.len() as u64).to_be_bytes());
        hash.update(piece.as_bytes());
    }
    hex::encode(hash.finalize())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Task(String);

impl Task {
    pub(crate) fn new(grant: &Grant, kind: &str, key: &str) -> Self {
        Self(digest(&[
            "apollo-office-v1",
            &grant.repository_id.to_string(),
            kind,
            key,
        ]))
    }
    fn issue(grant: &Grant, number: i64) -> Result<Self> {
        if number <= 0 {
            return Err(Error::Invalid);
        }
        Ok(Self::new(grant, "issue", &number.to_string()))
    }

    pub(crate) fn pull(grant: &Grant, number: i64) -> Result<Self> {
        if number <= 0 {
            return Err(Error::Invalid);
        }
        Ok(Self::new(grant, "pull", &number.to_string()))
    }
    pub(crate) fn actions(grant: &Grant, run: i64, attempt: i64) -> Result<Self> {
        if run <= 0 || attempt <= 0 {
            return Err(Error::Invalid);
        }
        Ok(Self::new(grant, "actions", &format!("{run}/{attempt}")))
    }
    pub(crate) fn job(grant: &Grant, job: &Job) -> Result<Self> {
        if job.repo != grant.full || job.id <= 0 {
            return Err(Error::Invalid);
        }
        if let Some(item) = job.d.get("actions") {
            return Self::actions(
                grant,
                item["run"].as_i64().ok_or(Error::Invalid)?,
                item["attempt"].as_i64().ok_or(Error::Invalid)?,
            );
        }
        if job.kind == "fix" && job.num > 0 {
            return Self::issue(grant, job.num);
        }
        if let Some(n) = job.pr.or_else(|| job.d["after"].as_i64()) {
            return Self::pull(grant, n);
        }
        if job.kind == "hunt" {
            return Ok(Self::new(grant, "hunt", "discovery"));
        }
        if job.kind == "fix" && job.hunt() {
            return Ok(Self::new(
                grant,
                "finding",
                &digest(&[&job.s("title"), &job.s("body")]),
            ));
        }
        Err(Error::Revoked)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Creating,
    Publishing,
    Confirmed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Owned,
    Intent,
    Confirmed,
    NotSent,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    repo: i64,
    task: String,
    instance: String,
    nonce: String,
    seq: u64,
    phase: Phase,
    operation: Option<String>,
}

impl Record {
    fn message(&self) -> Result<String> {
        if self.version != 1
            || self.repo <= 0
            || self.repo == crate::gh::COORDINATION_REPOSITORY_ID
            || !identifier(&self.task, 64)
            || !identifier(&self.instance, 32)
            || !identifier(&self.nonce, 32)
            || match self.phase {
                Phase::Owned => self.seq != 0 || self.operation.is_some(),
                Phase::Intent => {
                    self.seq % 2 != 1
                        || !self.operation.as_deref().is_some_and(|s| identifier(s, 64))
                }
                Phase::Confirmed | Phase::NotSent => {
                    self.seq == 0
                        || !self.seq.is_multiple_of(2)
                        || !self.operation.as_deref().is_some_and(|s| identifier(s, 64))
                }
            }
        {
            return Err(Error::Invalid);
        }
        serde_json::to_string(self).map_err(|_| Error::Invalid)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    record: Record,
    parent: String,
    sha: Option<String>,
    stage: Stage,
}

impl Entry {
    fn initial(grant: &Grant, task: &Task, instance: &str) -> Self {
        Self {
            record: Record {
                version: 1,
                repo: grant.repository_id,
                task: task.0.clone(),
                instance: instance.into(),
                nonce: format!("{:032x}", rand::random::<u128>()),
                seq: 0,
                phase: Phase::Owned,
                operation: None,
            },
            stage: Stage::Creating,
            sha: None,
            parent: ROOT.into(),
        }
    }
    fn next(&self, phase: Phase, operation: &str) -> Result<Self> {
        let mut record = self.record.clone();
        record.seq = record.seq.checked_add(1).ok_or(Error::Invalid)?;
        record.phase = phase;
        record.operation = Some(operation.to_owned());
        let next = Self {
            record,
            stage: Stage::Creating,
            parent: self.sha.clone().ok_or(Error::Invalid)?,
            sha: None,
        };
        if !self.allows(&next) {
            return Err(Error::Invalid);
        }
        Ok(next)
    }
    fn raw(&self) -> Result<String> {
        self.record.message()?;
        if !identifier(&self.parent, 40)
            || (self.record.seq == 0) != (self.parent == ROOT)
            || match self.stage {
                Stage::Creating => self.sha.is_some(),
                _ => !self
                    .sha
                    .as_deref()
                    .is_some_and(|s| identifier(s, 40) && s != self.parent && s != ROOT),
            }
        {
            return Err(Error::Invalid);
        }
        serde_json::to_string(self).map_err(|_| Error::Invalid)
    }
    fn allows(&self, next: &Entry) -> bool {
        let a = &self.record;
        let b = &next.record;
        match (self.stage, next.stage) {
            (Stage::Creating, Stage::Publishing) => {
                a == b && self.parent == next.parent && self.sha.is_none() && next.sha.is_some()
            }
            (Stage::Publishing, Stage::Confirmed) => {
                a == b && self.parent == next.parent && self.sha == next.sha
            }
            (Stage::Confirmed, Stage::Creating) => {
                self.sha.as_ref() == Some(&next.parent)
                    && a.task == b.task
                    && a.instance == b.instance
                    && a.nonce == b.nonce
                    && a.repo == b.repo
                    && a.seq.checked_add(1) == Some(b.seq)
                    && match (a.phase, b.phase) {
                        (Phase::Owned | Phase::Confirmed | Phase::NotSent, Phase::Intent) => true,
                        (Phase::Intent, Phase::Confirmed | Phase::NotSent) => {
                            a.operation == b.operation
                        }
                        _ => false,
                    }
            }
            _ => false,
        }
    }
}

/// Only a confirmed snapshot can be used after checking a remote source.
/// A fresh acquire could accidentally replace the proof being checked.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Claim(Entry);

impl Claim {
    pub(crate) fn for_job(c: &rusqlite::Connection, g: &Grant, job: &Job) -> Result<Self> {
        let task = Task::job(g, job)?;
        let claim = Self(ledger::load(c, &task.0)?.ok_or(Error::Revoked)?);
        claim.check_in(c, g, &task)?;
        Ok(claim)
    }

    pub(crate) fn fingerprint(&self) -> Result<String> {
        Ok(digest(&["apollo-claim-v1", &self.0.raw()?]))
    }

    pub(crate) fn check_action(
        &self,
        db: &rusqlite::Connection,
        grant: &Grant,
        run: i64,
        attempt: i64,
    ) -> Result<()> {
        self.check_in(db, grant, &Task::actions(grant, run, attempt)?)
    }

    fn check_in(&self, db: &rusqlite::Connection, grant: &Grant, task: &Task) -> Result<()> {
        if self.0.stage != Stage::Confirmed
            || self.0.record.phase == Phase::Intent
            || self.0.record.task != task.0
        {
            return Err(Error::Conflict);
        }
        ledger::check(db, grant, &self.0, true)
    }
}

impl Coordinator {
    pub(crate) async fn claim_action(
        &self,
        db: &Db,
        grant: &Grant,
        run: i64,
        attempt: i64,
    ) -> Result<Claim> {
        let task = Task::actions(grant, run, attempt)?;
        self.acquire(db, grant, &task).await.map(Claim)
    }

    pub(crate) async fn recheck(&self, db: &Db, grant: &Grant, claim: &Claim) -> Result<()> {
        self.recheck_entry(db, grant, &claim.0).await
    }

    async fn recheck_entry(&self, db: &Db, grant: &Grant, entry: &Entry) -> Result<()> {
        if entry.record.instance != self.instance || entry.stage != Stage::Confirmed {
            return Err(Error::Revoked);
        }
        ledger::check(&db.0.lock().unwrap(), grant, entry, true)?;
        let mut api = self.transport(db);
        remote::repository(&mut api).await?;
        remote::verify(&mut api, entry).await?;
        ledger::check(&db.0.lock().unwrap(), grant, entry, true)
    }
}

#[derive(Clone)]
pub(crate) struct Effect {
    entry: Entry,
    grant: Grant,
}

// Both tokens charge the owner's API allowance. A durable pause applies to
// all instances of this client's transport, including recovery and readback.
struct Transport<'a> {
    api: Backend,
    db: &'a Db,
    receipt: Option<&'a Receipt<'a>>,
}

impl Transport<'_> {
    fn check(&self) -> Result<()> {
        if self
            .receipt
            .is_some_and(|receipt| receipt.stage().is_none())
        {
            return Err(Error::Revoked);
        }
        crate::actions::quota_ready(self.db)
    }
}

impl Api for Transport<'_> {
    async fn request(
        &mut self,
        method: reqwest::Method,
        path: &str,
        data: Option<serde_json::Value>,
        page: Page,
    ) -> Result<serde_json::Value> {
        if page != Page::Complete {
            return Err(Error::Invalid);
        }
        self.check()?;
        let result = match &mut self.api {
            Backend::GitHub(client) => client.call(method, path, data).await,
            #[cfg(test)]
            Backend::Fixture(client) => client.call(method, path, data).await,
        };
        if let Err(Error::Quota(until)) = result {
            crate::actions::pause(self.db, until)?;
        }
        if self.receipt.is_some() && result.is_ok() {
            self.check()?;
        }
        result
    }
}

impl Coordinator {
    pub(crate) fn instance(&self) -> &str {
        &self.instance
    }

    pub(crate) fn bound_to(&self, c: &rusqlite::Connection) -> bool {
        identifier(&self.instance, 32)
            && ledger::observed_identity(c)
                .is_ok_and(|value| value.as_deref() == Some(self.instance()))
    }

    fn transport<'a>(&self, db: &'a Db) -> Transport<'a> {
        Transport {
            api: self.api.clone(),
            db,
            receipt: None,
        }
    }

    pub(crate) async fn load() -> Result<Option<Self>> {
        profile::load().await
    }

    pub(crate) fn bind(db: &Db, profile: Option<&Self>) -> Result<()> {
        ledger::bind(db, profile.map(Self::instance))
    }

    async fn acquire(&self, db: &Db, grant: &Grant, task: &Task) -> Result<Entry> {
        let mut api = self.transport(db);
        acquire(&mut api, db, grant, task, &self.instance).await
    }

    pub(crate) async fn ensure(&self, db: &Db, grant: &Grant, task: &Task) -> Result<()> {
        self.acquire(db, grant, task).await.map(|_| ())
    }

    pub(crate) async fn begin(
        &self,
        db: &Db,
        grant: &Grant,
        task: &Task,
        operation: &[&str],
    ) -> Result<Effect> {
        let mutation = Operation::new(grant, task.clone(), operation)?;
        mutation
            .reserve(&mut self.transport(db), db, &self.instance)
            .await
    }

    pub(crate) async fn finish(&self, db: &Db, effect: Effect, sent: bool) -> Result<()> {
        let phase = if sent {
            Phase::Confirmed
        } else {
            Phase::NotSent
        };
        let operation = effect
            .entry
            .record
            .operation
            .as_deref()
            .ok_or(Error::Invalid)?;
        let next = effect.entry.next(phase, operation)?;
        let mut api = self.transport(db);
        remote::publish(
            &mut api,
            db,
            &effect.grant,
            Some(&effect.entry),
            next,
            false,
        )
        .await?;
        Ok(())
    }
}

async fn acquire(
    api: &mut (impl Api + Send),
    db: &Db,
    grant: &Grant,
    task: &Task,
    instance: &str,
) -> Result<Entry> {
    acquire_or_reserve(api, db, grant, task, instance, None).await
}

async fn acquire_or_reserve(
    api: &mut (impl Api + Send),
    db: &Db,
    grant: &Grant,
    task: &Task,
    instance: &str,
    intent: Option<&str>,
) -> Result<Entry> {
    if grant.owner_id != OWNER || !grant.current(db, None) || !identifier(instance, 32) {
        return Err(Error::Revoked);
    }
    let previous = ledger::load(&db.0.lock().unwrap(), &task.0)?;
    let Some(entry) = previous else {
        let first = Entry::initial(grant, task, instance);
        return match intent {
            Some(operation) => remote::publish_first_intent(api, db, grant, first, operation).await,
            None => remote::publish(api, db, grant, None, first, true).await,
        };
    };
    if entry.record.instance != instance || entry.stage == Stage::Creating {
        return Err(Error::Revoked);
    }
    ledger::check(&db.0.lock().unwrap(), grant, &entry, true)?;
    remote::repository(api).await?;
    remote::verify(api, &entry).await?;
    let confirmed = remote::confirm(db, grant, entry, true)?;
    if confirmed.record.phase == Phase::Intent {
        return Err(Error::Conflict);
    }
    if let Some(operation) = intent {
        let next = confirmed.next(Phase::Intent, operation)?;
        return remote::publish(api, db, grant, Some(&confirmed), next, true).await;
    }
    Ok(confirmed)
}

pub(crate) async fn ensure_job(
    a: &crate::app::Ax,
    grant: &Grant,
    job: &Job,
) -> std::result::Result<(), String> {
    let Some(coordinator) = a.coordinator.as_ref() else {
        return Ok(());
    };
    let task = Task::job(grant, job).map_err(|_| "Unknown coordinated job origin")?;
    coordinator
        .ensure(&a.db, grant, &task)
        .await
        .map_err(|_| "Task ownership unconfirmed".to_owned())?;
    if !grant.current(&a.db, Some(job.id)) || a.drain.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("Work suspended during task coordination".into());
    }
    Ok(())
}

pub(crate) async fn claim_issue(a: &crate::app::Ax, repo: &str, number: i64) -> Result<bool> {
    let Some(c) = a.coordinator.as_ref() else {
        return Ok(true);
    };
    let grant = Grant::read(&a.db, repo, None).map_err(|_| Error::Revoked)?;
    let task = Task::issue(&grant, number)?;
    if a.hold("scout") || a.drain.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(Error::Revoked);
    }
    match c.ensure(&a.db, &grant, &task).await {
        Ok(()) if grant.current(&a.db, None) => Ok(true),
        Ok(()) => Err(Error::Revoked),
        Err(Error::Conflict) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(crate) async fn ensure_pull(
    a: &crate::app::Ax,
    grant: &Grant,
    number: i64,
    branch: Option<&str>,
) -> std::result::Result<(), String> {
    let Some(c) = a.coordinator.as_ref() else {
        return Ok(());
    };
    if a.drain.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("Work suspended during coordination".into());
    }
    let pull = Task::pull(grant, number).map_err(|_| "Invalid PR identity")?;
    c.ensure(&a.db, grant, &pull)
        .await
        .map_err(|_| "PR ownership unconfirmed")?;
    if let Some(name) = branch {
        if name.is_empty() || name.trim() != name || name.chars().any(char::is_control) {
            return Err("Invalid publication branch".into());
        }
        c.ensure(&a.db, grant, &Task::new(grant, "branch", name))
            .await
            .map_err(|_| "Branch ownership unconfirmed")?;
    }
    if !grant.current(&a.db, None) || a.drain.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("Repository authorization changed".into());
    }
    Ok(())
}

pub(crate) async fn begin(
    a: &crate::app::Ax,
    grant: &Grant,
    task: &Task,
    operation: &[&str],
) -> std::result::Result<Option<Effect>, String> {
    let Some(coordinator) = a.coordinator.as_ref() else {
        return Ok(None);
    };
    if a.drain.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("Work suspended during coordination".into());
    }
    coordinator
        .begin(&a.db, grant, task, operation)
        .await
        .map(Some)
        .map_err(|_| "Shared operation reservation unavailable".into())
}

pub(crate) async fn finish(
    a: &crate::app::Ax,
    effect: Option<Effect>,
    sent: bool,
) -> std::result::Result<(), String> {
    match (a.coordinator.as_ref(), effect) {
        (Some(c), Some(effect)) => c
            .finish(&a.db, effect, sent)
            .await
            .map_err(|_| "Shared operation receipt unavailable. Verify before retrying.".into()),
        (None, None) => Ok(()),
        _ => Err("Coordination receipt missing".into()),
    }
}
