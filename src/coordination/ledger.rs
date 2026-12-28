//! The local receipt precedes each remote mutation. A missing receipt is
//! never sufficient to adopt a remote ref, even for the same installation.
use super::{Entry, Phase, Stage};
use crate::db::Db;
use crate::github_http::{Error, Result};
use crate::repository::Grant;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

pub(crate) fn schema(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "create table if not exists private_installation(
            slot integer primary key check(slot=1), instance text not null check(length(instance)=32)
        ) strict;
        create table if not exists coordination_state(
            task text primary key check(length(task)=64), receipt text not null
        ) strict;
        create table if not exists coordination_completed(
            task text not null check(length(task)=64),
            operation text not null check(length(operation)=64),
            receipt text not null,
            primary key(task,operation),
            foreign key(task) references coordination_state(task)
        ) strict;"
    )
}

fn instance(c: &Connection) -> Result<Option<String>> {
    Ok(c.query_row(
        "select instance from private_installation where slot=1",
        [],
        |row| row.get(0),
    )
    .optional()?)
}

pub(super) fn observed_identity(c: &Connection) -> Result<Option<String>> {
    let saved = instance(c)?;
    if saved.is_none() {
        let receipts: bool = c.query_row(
            "select exists(select 1 from coordination_state)
               or exists(select 1 from coordination_completed)",
            [],
            |r| r.get(0),
        )?;
        if receipts {
            return Err(Error::Storage);
        }
    }
    Ok(saved)
}

pub(super) fn bind(db: &Db, configured: Option<&str>) -> Result<()> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let saved = observed_identity(&tx)?;
    if saved.is_none() {
        if let Some(id) = configured {
            if !super::identifier(id, 32)
                || tx.execute(
                    "insert into private_installation(slot,instance) values(1,?)",
                    [id],
                )? != 1
            {
                return Err(Error::Storage);
            }
        }
    }
    if saved.as_deref().is_some_and(|id| Some(id) != configured) {
        return Err(Error::Revoked);
    }
    crate::session::revoke_tx(&tx, saved.is_none() && configured.is_some())?;
    if instance(&tx)?.as_deref() != configured {
        return Err(Error::Revoked);
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn load(c: &Connection, task: &str) -> Result<Option<Entry>> {
    let raw: Option<String> = c
        .query_row(
            "select receipt from coordination_state where task=?",
            [task],
            |r| r.get(0),
        )
        .optional()?;
    raw.map(|raw| {
        let entry: Entry = serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
        if entry.record.task != task || entry.raw()? != raw {
            return Err(Error::Storage);
        }
        Ok(entry)
    })
    .transpose()
}

pub(super) fn check(c: &Connection, grant: &Grant, entry: &Entry, active: bool) -> Result<()> {
    if grant.owner_id != super::OWNER
        || grant.repository_id != entry.record.repo
        || instance(c)?.as_ref() != Some(&entry.record.instance)
        || (active && !grant.current_in(c, None)?)
    {
        return Err(Error::Revoked);
    }
    if load(c, &entry.record.task)?.as_ref() != Some(entry) {
        return Err(Error::Storage);
    }
    if entry.stage == Stage::Confirmed && entry.record.phase == Phase::Confirmed {
        let op = entry.record.operation.as_deref().ok_or(Error::Storage)?;
        if completed(c, &entry.record.task, op)?.as_deref() != Some(&entry.raw()?) {
            return Err(Error::Storage);
        }
    }
    Ok(())
}

fn completed(c: &Connection, task: &str, operation: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "select receipt from coordination_completed where task=? and operation=?",
        params![task, operation],
        |r| r.get(0),
    )
    .optional()?)
}

// Read the immutable receipt and the current operation from the same
// connection. No later operation may stand in for a missing confirmation.
pub(super) fn previous_confirmation(
    c: &Connection,
    grant: &Grant,
    latest: &Entry,
    operation: &str,
) -> Result<Entry> {
    check(c, grant, latest, false)?;
    let task = &latest.record.task;
    let pending = latest.record.operation.as_deref().ok_or(Error::Conflict)?;
    if latest.record.phase != Phase::NotSent || completed(c, task, pending)?.is_some() {
        return Err(Error::Conflict);
    }
    let raw = completed(c, task, operation)?.ok_or(Error::Storage)?;
    let old: Entry = serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
    let mut expected = latest.record.clone();
    expected.seq = old.record.seq;
    expected.operation = Some(operation.to_owned());
    expected.phase = Phase::Confirmed;
    if old.stage != Stage::Confirmed
        || old.record != expected
        || old.raw()? != raw
        || old.record.seq >= latest.record.seq
    {
        return Err(Error::Storage);
    }
    Ok(old)
}

pub(super) fn write(
    db: &Db,
    grant: &Grant,
    old: Option<&Entry>,
    new: &Entry,
    active: bool,
) -> Result<()> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transition(&tx, grant, old, new, active)?;
    tx.commit()?;
    Ok(())
}

/// The confirmed initial claim and the reservation of its first operation
/// share the same verified remote tip. Never expose an intermediate receipt.
pub(super) fn reserve_first(
    db: &Db,
    grant: &Grant,
    observed: &Entry,
    operation: &str,
) -> Result<Entry> {
    if observed.stage != Stage::Publishing
        || observed.record.phase != Phase::Owned
        || observed.record.seq != 0
    {
        return Err(Error::Invalid);
    }
    let mut confirmed = observed.clone();
    confirmed.stage = Stage::Confirmed;
    let intent = confirmed.next(Phase::Intent, operation)?;
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transition(&tx, grant, Some(observed), &confirmed, true)?;
    transition(&tx, grant, Some(&confirmed), &intent, true)?;
    tx.commit()?;
    Ok(intent)
}

fn transition(
    tx: &Transaction<'_>,
    grant: &Grant,
    old: Option<&Entry>,
    new: &Entry,
    active: bool,
) -> Result<()> {
    let task = &new.record.task;
    let raw = new.raw()?;
    let changed = if let Some(prev) = old {
        check(tx, grant, prev, active)?;
        if !prev.allows(new) {
            return Err(Error::Invalid);
        }
        tx.execute(
            "update coordination_state set receipt=? where task=? and receipt=?",
            params![raw, task, prev.raw()?],
        )?
    } else {
        if new.stage != Stage::Creating
            || new.record.phase != Phase::Owned
            || !active
            || !grant.current_in(tx, None)?
            || instance(tx)?.as_ref() != Some(&new.record.instance)
        {
            return Err(Error::Revoked);
        }
        tx.execute(
            "insert into coordination_state(task,receipt) values(?,?)",
            params![task, raw],
        )?
    };
    if changed != 1 {
        return Err(Error::Storage);
    }
    if let Some(operation) = &new.record.operation {
        if new.stage == Stage::Confirmed && new.record.phase == Phase::Confirmed {
            if tx.execute(
                "insert into coordination_completed(task,operation,receipt) values(?,?,?)",
                params![task, operation, raw],
            )? != 1
            {
                return Err(Error::Storage);
            }
        } else if completed(tx, task, operation)?.is_some() {
            // A later operation on the same ref must not erase the first receipt.
            return Err(Error::Conflict);
        }
    }
    check(tx, grant, new, active)
}
