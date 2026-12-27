//! A provider's answer concerns the observed source and the current task.
//! Keep the confirmation local on restart, without reacquiring a missing lease.
use super::{vet_job_matches_observation, Ax, Grant, Job, VetJobObservation, VetReadyIntent, R, X};
use crate::coordination::Claim;
use crate::origin::Snapshot;
use rusqlite::{Connection, Error, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::borrow::Cow;

const RECEIPT: &str = "private_vet_receipt";

pub(super) enum Context<'a> {
    Report,
    Issue(&'a Value),
    IssueWithLinks(&'a Value, &'a [crate::gh::Rf]),
}

#[derive(Clone)]
pub(super) struct Authorization {
    grant: Grant,
    claim: Option<Claim>,
}

fn expired() -> X {
    X::Defer("Private Vet source or task ownership changed".into())
}

pub(super) fn observe(a: &Ax, job: &Job) -> R<Option<Box<Authorization>>> {
    if a.coordinator.is_none() {
        return Ok(None);
    }
    let grant = Grant::read(&a.db, &job.repo, Some(job.id)).map_err(X::Defer)?;
    if !grant.private() {
        return Err(expired());
    }
    Ok(Some(Box::new(Authorization { grant, claim: None })))
}

fn claim_in(c: &Connection, g: &Grant, j: &Job) -> Result<Claim> {
    Claim::for_job(c, g, j).map_err(|_| Error::InvalidQuery)
}

impl VetJobObservation {
    pub(super) fn grant(&self, a: &Ax) -> R<Grant> {
        let g = Grant::read(&a.db, &self.job.repo, Some(self.job.id)).map_err(X::Defer)?;
        if self.private.as_ref().map(|auth| &auth.grant) != g.private().then_some(&g) {
            return Err(expired());
        }
        Ok(g)
    }

    pub(super) fn check_in(&self, c: &Connection) -> Result<()> {
        let Some(approval) = &self.private else {
            if c.query_row(
                "select exists(select 1 from private_installation)",
                [],
                |r| r.get::<_, bool>(0),
            )? {
                return Err(Error::InvalidQuery);
            }
            return Ok(());
        };
        let g = &approval.grant;
        let j = &self.job;
        if !g.current_in(c, Some(j.id))? || !g.source_current(j) {
            return Err(Error::InvalidQuery);
        }
        crate::db::followup::check_in(c, g, j)?;
        crate::pipe::findings::check_in(c, g, j)?;
        crate::actions::check_in(c, g, j)?;
        if let Some(expected) = &approval.claim {
            if &claim_in(c, g, j)? != expected {
                return Err(Error::InvalidQuery);
            }
        }
        Ok(())
    }

    pub(super) async fn recheck<'a>(
        &'a self,
        a: &Ax,
        source: Option<&Snapshot>,
        context: Context<'_>,
    ) -> R<Cow<'a, Self>> {
        let Some(approval) = &self.private else {
            return if a.coordinator.is_none() && source.is_none() {
                Ok(Cow::Borrowed(self))
            } else {
                Err(expired())
            };
        };
        let g = &approval.grant;
        let j = &self.job;
        let coordinator = a.coordinator.as_ref().ok_or_else(expired)?;
        let claim = claim_in(&a.db.0.lock().unwrap(), g, j).map_err(|_| expired())?;
        if source.is_none() || g.source(&a.db, j).await.map_err(X::Defer)?.as_ref() != source {
            return Err(expired());
        }
        if let Context::IssueWithLinks(_, expected) = context {
            if crate::gh::live(crate::gh::refs(g, j.num).await.map_err(X::Defer)?) != expected {
                return Err(expired());
            }
        }
        if let Context::Issue(original) | Context::IssueWithLinks(original, _) = context {
            if &g.thread(&a.db, j).await.map_err(X::Defer)? != original {
                return Err(expired());
            }
        }
        coordinator
            .recheck(&a.db, g, &claim)
            .await
            .map_err(|_| expired())?;
        if a.hold("vet") || a.drain.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(expired());
        }
        let mut current = self.clone();
        current.private.as_mut().ok_or_else(expired)?.claim = Some(claim);
        let mut c = a.db.0.lock().unwrap();
        let tx = c.transaction().map_err(|_| expired())?;
        if !vet_job_matches_observation(&tx, &current).map_err(|_| expired())? {
            return Err(expired());
        }
        Ok(Cow::Owned(current))
    }

    // Only the pending intent carries this consistency check. It binds the
    // decision to an independently loaded grant and coordination receipt.
    fn fingerprint(
        &self,
        g: &Grant,
        claim: &Claim,
        intent: &VetReadyIntent,
        data: &Value,
    ) -> Result<Value> {
        let j = &self.job;
        let inputs = json!([
            "private-vet-v1",
            g.evidence(),
            claim.fingerprint().map_err(|_| Error::InvalidQuery)?,
            j.id,
            j.repo,
            j.num,
            j.kind,
            j.pr,
            j.title,
            j.url,
            j.why,
            self.raw_data,
            self.priority.to_bits(),
            j.t0,
            self.updated_at,
            intent.title,
            intent.why,
            data,
            intent.priority.to_bits(),
            intent.flow_target,
            intent.message,
            intent.created_at
        ]);
        Ok(Value::String(hex::encode(Sha256::digest(
            inputs.to_string(),
        ))))
    }

    pub(super) fn bind(&self, intent: &mut VetReadyIntent) -> R<()> {
        if let Some(auth) = &self.private {
            if intent.data.get(RECEIPT).is_some() {
                return Err(expired());
            }
            let claim = auth.claim.as_ref().ok_or_else(expired)?;
            intent.data[RECEIPT] = self
                .fingerprint(&auth.grant, claim, intent, &intent.data)
                .map_err(|_| expired())?;
        }
        Ok(())
    }

    pub(super) fn approved_data(&self, c: &Connection, intent: &VetReadyIntent) -> Result<String> {
        self.check_in(c)?;
        let Some(auth) = &self.private else {
            return Ok(intent.data.to_string());
        };
        let claim = claim_in(c, &auth.grant, &self.job)?;
        let mut data = intent.data.clone();
        let receipt = data
            .as_object_mut()
            .and_then(|o| o.remove(RECEIPT))
            .ok_or(Error::InvalidQuery)?;
        if receipt != self.fingerprint(&auth.grant, &claim, intent, &data)? {
            return Err(Error::InvalidQuery);
        }
        Ok(data.to_string())
    }
}
