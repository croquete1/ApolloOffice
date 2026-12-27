//! Numeric identity, registration and operator decisions for a private repo.
use super::{observe, snapshot, Activation, Grant};
use crate::coordination::{Coordinator, OWNER};
use crate::db::Db;
use crate::gh::{self, OwnedRepository};
use crate::github_http::{Error, GitHub, Page, Result};
use crate::origin;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};

const IDENTITY_REQUESTS: u32 = 2;
pub(crate) struct Operator<'a> {
    pub(crate) coordinator: &'a Coordinator,
    pub(crate) session: &'a crate::session::Session,
    pub(crate) tunnel: Option<&'a tokio::sync::watch::Receiver<bool>>,
}

impl Operator<'_> {
    fn bound_to(&self, c: &Connection) -> bool {
        self.coordinator.bound_to(c) && self.session.dashboard_active(c, self.tunnel)
    }
}

pub(crate) fn allowed_name(full: &str) -> bool {
    super::valid_name(full)
        && !gh::reserved_repository(full)
        && full
            .split_once('/')
            .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case("croquete1"))
}

pub(crate) async fn identity(
    db: &Db,
    profile: &Operator<'_>,
    full: &str,
) -> Result<OwnedRepository> {
    read_identity(db, profile, full, None).await
}

async fn read_identity(
    db: &Db,
    profile: &Operator<'_>,
    full: &str,
    selected: Option<&Selection>,
) -> Result<OwnedRepository> {
    let current = || match selected {
        Some(s) => s.current(db, profile),
        None => profile.bound_to(&db.0.lock().unwrap()),
    };
    if !allowed_name(full) || !current() {
        return Err(Error::Revoked);
    }
    crate::actions::quota_ready(db)?;
    let mut api = GitHub::operator(IDENTITY_REQUESTS).await?;
    let user = origin::guarded_read(&mut api, db, "user", Page::Complete, current).await?;
    if user["id"] != OWNER || user["login"] != "croquete1" {
        return Err(Error::Revoked);
    }
    let repo = origin::guarded_read(
        &mut api,
        db,
        &format!("repos/{full}"),
        Page::Complete,
        current,
    )
    .await?;
    gh::owned_repository(full, &user, &repo).map_err(|_| Error::Revoked)
}

#[derive(Clone, Eq, PartialEq)]
pub(super) struct Selection {
    full: String,
    generation: String,
    pub(super) repository_id: Option<i64>,
    active: bool,
}

impl Selection {
    fn load(c: &Connection, profile: &Operator<'_>, full: &str) -> Result<Self> {
        if !super::valid_name(full) || !profile.bound_to(c) {
            return Err(Error::Revoked);
        }
        let generation = observe(c, full)?;
        let enabled: i64 = c.query_row(
            "select on_ from rp where full=?1 collate binary
             and (select count(*) from rp where full=?1 collate nocase)=1
             and not exists(select 1 from repository_bindings where owner_id<>?2)",
            params![full, OWNER],
            |row| row.get(0),
        )?;
        let repository_id = match enabled {
            1 => Some(
                snapshot(c, full, None)?
                    .filter(Grant::private)
                    .ok_or(Error::Revoked)?
                    .repository_id,
            ),
            0 => c
                .query_row(
                    "select repository_id,approved from repository_bindings where full=?1",
                    [full],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                )
                .optional()?
                .map(|(id, approved)| {
                    if id <= 0 || id == gh::COORDINATION_REPOSITORY_ID || approved != 0 {
                        Err(Error::Revoked)
                    } else {
                        Ok(id)
                    }
                })
                .transpose()?,
            _ => return Err(Error::Invalid),
        };
        if !allowed_name(full) && repository_id.is_some() {
            return Err(Error::Revoked);
        }
        Ok(Self {
            full: full.into(),
            generation,
            repository_id,
            active: enabled == 1,
        })
    }

    pub(super) fn from_request(
        db: &Db,
        profile: &Operator<'_>,
        full: &str,
        body: &Value,
    ) -> Result<Self> {
        // Old backups could contain paused, unbound names outside the
        // account. Permit their local removal without granting any reads.
        if !allowed_name(full) && body["op"] != "del" {
            return Err(Error::Revoked);
        }
        let selected = Self::load(&db.0.lock().unwrap(), profile, full)?;
        if body["generation"].as_str() != Some(selected.generation.as_str()) {
            return Err(Error::Revoked);
        }
        Ok(selected)
    }

    pub(super) fn current(&self, db: &Db, profile: &Operator<'_>) -> bool {
        Self::load(&db.0.lock().unwrap(), profile, &self.full).is_ok_and(|value| &value == self)
    }
}

pub(crate) fn pin_paused(
    tx: &Transaction<'_>,
    profile: &Operator<'_>,
    remote: &OwnedRepository,
) -> Result<()> {
    let mut selected = Selection::load(tx, profile, &remote.full)?;
    if !allowed_name(&remote.full)
        || selected.active
        || remote.owner_id != OWNER
        || remote.repository_id <= 0
        || remote.repository_id == gh::COORDINATION_REPOSITORY_ID
        || selected
            .repository_id
            .is_some_and(|id| id != remote.repository_id)
    {
        return Err(Error::Revoked);
    }
    if selected.repository_id.is_none() {
        if tx.execute(
            "insert into repository_bindings(full, owner_id, repository_id, approved) values(?1,?2,?3,0)",
            params![remote.full, OWNER, remote.repository_id],
        )? != 1 {
            return Err(Error::Storage);
        }
        selected.repository_id = Some(remote.repository_id);
    }
    if Selection::load(tx, profile, &remote.full)? != selected {
        return Err(Error::Storage);
    }
    Ok(())
}

// Pin and invalidate the request together. If the response is lost, a retry
// of the metadata request must never silently become consent to read files.
pub(super) async fn register_legacy(
    db: &Db,
    profile: &Operator<'_>,
    mut selected: Selection,
) -> Result<Value> {
    let remote = read_identity(db, profile, &selected.full, Some(&selected)).await?;
    let mut connection = db.0.lock().unwrap();
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if remote.full != selected.full || Selection::load(&tx, profile, &remote.full)? != selected {
        return Err(Error::Revoked);
    }
    let commands = || {
        tx.query_row(
            "select ci,setup from rp where full=?1 and on_=0",
            [&remote.full],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
    };
    let previous = commands()?;
    pin_paused(&tx, profile, &remote)?;
    let next = rotate(&tx, &selected, &selected.generation)?;
    selected.repository_id = Some(remote.repository_id);
    selected.generation = next;
    if Selection::load(&tx, profile, &remote.full)? != selected || commands()? != previous {
        return Err(Error::Storage);
    }
    tx.commit()?;
    Ok(json!({"identity_only": true, "generation":selected.generation}))
}

// Changing any setting can affect a later worker. Even if an existing
// trigger already rotated the merge generation, issue the form's successor
// ourselves and verify it after all other writes.
fn rotate(tx: &Transaction<'_>, before: &Selection, current: &str) -> Result<String> {
    let next = hex::encode(rand::random::<[u8; 16]>());
    if next == before.generation
        || next == current
        || tx.execute(
            "update rp set merge_activation=?1 where full=?2 and merge_activation=?3",
            params![next, before.full, current],
        )? != 1
    {
        return Err(Error::Storage);
    }
    Ok(next)
}

pub(crate) enum Approval {
    Verified(Activation),
    Registered(Value),
}

pub(crate) struct Edit<'a> {
    profile: &'a Operator<'a>,
    selected: Selection,
}

impl<'a> Edit<'a> {
    pub(crate) fn read(
        db: &Db,
        profile: Option<&'a Operator<'a>>,
        full: &str,
        body: &Value,
    ) -> Result<Option<Self>> {
        let Some(profile) = profile else {
            legacy(&db.0.lock().unwrap())?;
            return Ok(None);
        };
        let selected = Selection::from_request(db, profile, full, body)?;
        Ok(Some(Self { profile, selected }))
    }

    pub(crate) fn active(&self) -> bool {
        self.selected.active
    }

    pub(crate) async fn authorize(&self, db: &Db) -> Result<Approval> {
        let selected = &self.selected;
        let Some(id) = selected.repository_id else {
            let response = register_legacy(db, self.profile, selected.clone()).await?;
            return Ok(Approval::Registered(response));
        };
        let remote = read_identity(db, self.profile, &selected.full, Some(selected)).await?;
        if remote.full != selected.full || remote.repository_id != id {
            return Err(Error::Revoked);
        }
        Ok(Approval::Verified(Activation {
            observed: selected.generation.clone(),
            remote,
        }))
    }

    pub(crate) fn require(c: &Connection, full: &str, edit: Option<&Self>) -> rusqlite::Result<()> {
        if let Some(edit) = edit {
            if full != edit.selected.full
                || !Selection::load(c, edit.profile, full).is_ok_and(|s| s == edit.selected)
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            Ok(())
        } else {
            legacy(c)
        }
    }

    pub(crate) fn finish(&self, tx: &Transaction<'_>, active: bool) -> Result<String> {
        let mut expected = self.selected.clone();
        let current = observe(tx, &expected.full)?;
        expected.generation = rotate(tx, &self.selected, &current)?;
        expected.active = active;
        if Selection::load(tx, self.profile, &expected.full)? != expected {
            return Err(Error::Storage);
        }
        Ok(expected.generation)
    }

    pub(crate) fn removed(&self, c: &Connection) -> rusqlite::Result<()> {
        let remaining = c
            .query_row(
                "select owner_id,repository_id,approved from repository_bindings where full=?1",
                [&self.selected.full],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        if !self.profile.bound_to(c)
            || remaining != self.selected.repository_id.map(|id| (OWNER, id, 0))
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(())
    }
}

pub(crate) fn legacy(c: &Connection) -> rusqlite::Result<()> {
    if !c.query_row(
        "select exists(select 1 from private_installation)",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        Ok(())
    } else {
        Err(rusqlite::Error::InvalidQuery)
    }
}
