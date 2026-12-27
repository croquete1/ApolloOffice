//! Evidence for private follow-ups. A job alone cannot establish that the
//! original merged PR and the acknowledged comments were verified locally.
use super::{Db, Job};
use crate::repository::{snapshot, Grant};
use rusqlite::{Connection, Error, OptionalExtension, Result, Transaction};
use serde_json::json;
use sha2::{Digest, Sha256};

pub(super) fn schema(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "create table if not exists private_followups(
            job integer primary key check(job>0) references jobs(id) on delete cascade,
            observed text not null check(length(observed) between 1 and 64),
            fingerprint text not null check(length(fingerprint)=64 and fingerprint not glob '*[^0-9a-f]*')
        ) strict;
        create trigger if not exists private_followup_removed after delete on jobs begin
            delete from private_followups where job=old.id;
        end;",
    )
}

fn fingerprint(g: &Grant, j: &Job, updated: &str) -> Result<String> {
    let source = format!("merged PR {} comments", g.full);
    let pr = j.d["after"]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or(Error::InvalidQuery)?;
    if !g.private()
        || j.repo != g.full
        || j.kind != "fix"
        || !j.legacy_merged_report()
        || !j
            .url
            .eq_ignore_ascii_case(&format!("https://github.com/{}/pull/{pr}", g.full))
        || j.title != j.d["title"]
        || j.d["ext"] != json!({"src":source})
        || ["api", "actions", "hunt", "hunt_origin"]
            .iter()
            .any(|key| j.d.get(*key).is_some())
        || crate::clock::remote_time(updated).is_err()
        || crate::wk::vet_report(Some(&source), &j.title, &j.s("body")).is_err()
    {
        return Err(Error::InvalidQuery);
    }
    // Execution state, hints and priority may advance without replacing the report.
    let identity = json!([
        1,
        j.id,
        j.t0,
        g.full,
        g.evidence(),
        pr,
        updated,
        j.url,
        j.title,
        j.d["body"],
        j.d["source_comments"],
        source
    ]);
    Ok(format!(
        "{:x}",
        Sha256::digest(identity.to_string().as_bytes())
    ))
}

pub(super) fn record(tx: &Transaction<'_>, g: &Grant, id: i64, updated: &str) -> Result<()> {
    if !g.private() {
        return Ok(());
    }
    let job = Db::try_jg_on(tx, id)?.ok_or(Error::InvalidQuery)?;
    let digest = fingerprint(g, &job, updated)?;
    if tx.execute(
        "insert into private_followups(job,observed,fingerprint) values(?,?,?)",
        rusqlite::params![id, updated, digest],
    )? != 1
    {
        return Err(Error::InvalidQuery);
    }
    Ok(())
}

pub(super) fn confirm(tx: &Transaction<'_>, g: &Grant, id: i64, updated: &str) -> Result<()> {
    if snapshot(tx, &g.full, Some(id))?.as_ref() != Some(g) {
        return Err(Error::InvalidQuery);
    }
    if g.private() {
        let job = Db::try_jg_on(tx, id)?.ok_or(Error::InvalidQuery)?;
        if verified(tx, g, &job)?.as_deref() != Some(updated) {
            return Err(Error::InvalidQuery);
        }
    }
    Ok(())
}

fn verified(c: &Connection, g: &Grant, j: &Job) -> Result<Option<String>> {
    let receipt: Option<(String, String)> = c
        .query_row(
            "select observed,fingerprint from private_followups where job=?",
            [j.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((updated, stored)) = receipt else {
        if j.d.get("after").is_some()
            || j.kind == "fix"
                && (j.d.get("source_comments").is_some()
                    || j.d["ext"]["src"] == format!("merged PR {} comments", g.full))
        {
            return Err(Error::InvalidQuery);
        }
        return Ok(None);
    };
    let latest = Db::try_jg_on(c, j.id)?.ok_or(Error::InvalidQuery)?;
    if snapshot(c, &g.full, Some(j.id))?.as_ref() != Some(g)
        || fingerprint(g, j, &updated)? != stored
        || fingerprint(g, &latest, &updated)? != stored
    {
        return Err(Error::InvalidQuery);
    }
    let all_acknowledged: bool = c.query_row(
        "select not exists(select 1 from json_each(?1) i where not exists(
            select 1 from cm where id=?2||':'||i.value))",
        rusqlite::params![j.d["source_comments"].to_string(), g.full],
        |r| r.get(0),
    )?;
    if !all_acknowledged {
        return Err(Error::InvalidQuery);
    }
    Ok(Some(updated))
}

pub(crate) fn check(db: &Db, g: &Grant, j: &Job) -> Result<()> {
    if g.private() {
        verified(&db.0.lock().unwrap(), g, j)?;
    }
    Ok(())
}

pub(crate) fn recorded(db: &Db, g: &Grant, j: &Job) -> Result<()> {
    verified(&db.0.lock().unwrap(), g, j)?.ok_or(Error::InvalidQuery)?;
    Ok(())
}

pub(crate) fn check_vet(tx: &Transaction<'_>, j: &Job) -> Result<()> {
    if j.num == 0
        && tx.query_row(
            "select exists(select 1 from private_installation)",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        let grant = snapshot(tx, &j.repo, Some(j.id))?.ok_or(Error::InvalidQuery)?;
        verified(tx, &grant, j)?;
    }
    Ok(())
}
