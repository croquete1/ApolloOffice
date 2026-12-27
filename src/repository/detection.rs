//! A single authenticated request to suggest test commands. Registering a
//! repository pins its identity without approving work or fetching any files.
use super::{observe, snapshot, Grant};
use crate::coordination::{Coordinator, OWNER};
use crate::db::Db;
use crate::gh::{self, OwnedRepository};
use crate::github_http::{Api, Error, GitHub, Page, Result};
use crate::origin;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};

mod objects;

const IDENTITY_REQUESTS: u32 = 2;
// Two complete source checks, a commit, and bounded, non-recursive
// reads of the root, configuration directories and selected blobs.
const DETECTION_REQUESTS: u32 = 32;

fn allowed_name(full: &str) -> bool {
    super::valid_name(full)
        && !gh::reserved_repository(full)
        && full
            .split_once('/')
            .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case("croquete1"))
}

pub(crate) async fn identity(
    db: &Db,
    profile: &Coordinator,
    full: &str,
) -> Result<OwnedRepository> {
    let current = || profile.bound_to(&db.0.lock().unwrap());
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

#[derive(Eq, PartialEq)]
struct Selection {
    full: String,
    generation: String,
    repository_id: Option<i64>,
    active: bool,
}

impl Selection {
    fn load(c: &Connection, profile: &Coordinator, full: &str) -> Result<Self> {
        if !allowed_name(full) || !profile.bound_to(c) {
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
        Ok(Self {
            full: full.into(),
            generation,
            repository_id,
            active: enabled == 1,
        })
    }

    fn current(&self, db: &Db, profile: &Coordinator) -> bool {
        Self::load(&db.0.lock().unwrap(), profile, &self.full).is_ok_and(|value| &value == self)
    }
}

pub(crate) fn pin_paused(
    tx: &Transaction<'_>,
    profile: &Coordinator,
    remote: &OwnedRepository,
) -> Result<()> {
    let mut selected = Selection::load(tx, profile, &remote.full)?;
    if selected.active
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

struct Reader<'a> {
    db: &'a Db,
    profile: &'a Coordinator,
    selected: &'a Selection,
    api: GitHub,
}

impl Api for Reader<'_> {
    async fn request(
        &mut self,
        method: reqwest::Method,
        path: &str,
        data: Option<Value>,
        page: Page,
    ) -> Result<Value> {
        if method != reqwest::Method::GET || data.is_some() {
            return Err(Error::Revoked);
        }
        origin::guarded_read(&mut self.api, self.db, path, page, || {
            self.selected.current(self.db, self.profile)
        })
        .await
    }
}

// Pin and invalidate the request together. If the response is lost, a retry
// of the metadata request must never silently become consent to read files.
fn register_legacy(
    db: &Db,
    profile: &Coordinator,
    mut selected: Selection,
    remote: OwnedRepository,
) -> Result<Value> {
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
    let next = hex::encode(rand::random::<[u8; 16]>());
    if next == selected.generation
        || tx.execute(
            "update rp set merge_activation=?1 where full=?2 and on_=0 and merge_activation=?3",
            params![next, remote.full, selected.generation],
        )? != 1
    {
        return Err(Error::Storage);
    }
    selected.repository_id = Some(remote.repository_id);
    selected.generation = next;
    if Selection::load(&tx, profile, &remote.full)? != selected || commands()? != previous {
        return Err(Error::Storage);
    }
    tx.commit()?;
    Ok(json!({"identity_only": true, "generation":selected.generation}))
}

pub(crate) async fn preview(
    db: &Db,
    profile: &Coordinator,
    full: &str,
    body: &Value,
) -> Result<Value> {
    if body["access"] != "read_once" {
        return Err(Error::Revoked);
    }
    let selected = Selection::load(&db.0.lock().unwrap(), profile, full)?;
    if body["generation"].as_str() != Some(selected.generation.as_str()) {
        return Err(Error::Revoked);
    }
    let Some(repository_id) = selected.repository_id else {
        // Legacy paused entries may have no immutable identity. Register only
        // metadata on this click. Require a second request to read any files.
        let remote = identity(db, profile, full).await?;
        return register_legacy(db, profile, selected, remote);
    };
    crate::actions::quota_ready(db)?;
    let api = GitHub::operator(DETECTION_REQUESTS).await?;
    let mut reader = Reader {
        db,
        profile,
        selected: &selected,
        api,
    };
    // Empty generation cannot authorize jobs. Only use the identity to
    // verify the owner, branch, push, associated PR and commit history.
    let identity = Grant {
        full: full.into(),
        owner_id: OWNER,
        repository_id,
        generation: String::new(),
        private_profile: true,
    };
    let base = origin::head(&mut reader, &identity).await?;
    let mut project = objects::Project::open(&mut reader, full, &base.sha).await?;
    let (ci, setup) = gh::suggest(&mut project).await?;
    if origin::head(&mut reader, &identity).await? != base || !selected.current(db, profile) {
        return Err(Error::Revoked);
    }
    Ok(json!({"ci":ci, "setup":setup, "source_sha":base.sha}))
}
