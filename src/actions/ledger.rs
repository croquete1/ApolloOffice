use super::{Failure, Head, FAILURE_PAUSE_MS, POLL_GAP_MS};
use crate::db::Db;
use crate::github_http::{Error, Result};
use crate::repository::Grant;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::Value;

pub(crate) fn schema(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "create table if not exists actions_cursor(
            repo_id integer primary key check(repo_id>0),
            full text unique not null collate nocase, owner_id integer not null check(owner_id>0),
            ticket text not null, not_before integer not null check(not_before>=0),
            observed integer not null default 0 check(observed>=0),
            sha text not null default '', batch text not null default '', activation text not null default ''
         ) strict;
         create table if not exists actions_failures(
            repo_id integer not null check(repo_id>0), owner_id integer not null check(owner_id>0),
            full text not null, run integer not null check(run>0), attempt integer not null check(attempt>0),
            payload text not null, batch text not null, job integer unique check(job>0),
            checked integer not null default 0 check(checked>=0),
            primary key(repo_id,run,attempt)
         ) strict;
         create index if not exists actions_pending on actions_failures(repo_id,batch,job);
         create table if not exists actions_quota(
            slot integer primary key check(slot=1), resume integer not null check(resume>0)
         ) strict;"
    )
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Scan {
    ticket: String,
    not_before: i64,
    observed: i64,
    sha: String,
    batch: String,
    activation: String,
}

fn read(c: &Connection, g: &Grant) -> Result<Option<Scan>> {
    Ok(c.query_row("select ticket,not_before,observed,sha,batch,activation from actions_cursor where repo_id=? and full=? and owner_id=?",
        params![g.repository_id,g.full,g.owner_id],|r|Ok(Scan {
            ticket:r.get(0)?,not_before:r.get(1)?,observed:r.get(2)?,sha:r.get(3)?,batch:r.get(4)?,activation:r.get(5)?,
        })).optional()?)
}

pub(super) fn next(db: &Db, at: i64) -> Result<Option<String>> {
    let c = db.0.lock().unwrap();
    Ok(c.query_row(
        "select rp.full from rp
        join repository_bindings b on b.full=rp.full and b.approved=1
        left join actions_cursor c on c.repo_id=b.repository_id
        where rp.on_=1 and coalesce(c.not_before,0)<=?1
          and not exists(select 1 from actions_quota where resume>?1)
        order by coalesce(c.not_before,0),rp.full limit 1",
        [at],
        |r| r.get(0),
    )
    .optional()?)
}

pub(super) fn reserve(db: &Db, g: &Grant, at: i64) -> Result<Option<Scan>> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !g.current_in(&tx, None)?
        || tx.query_row(
            "select exists(select 1 from actions_quota where resume>?)",
            [at],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(None);
    }
    let previous = read(&tx, g)?;
    if previous.as_ref().is_some_and(|s| s.not_before > at) {
        return Ok(None);
    }
    let scan = Scan {
        ticket: format!("{:032x}", rand::random::<u128>()),
        not_before: at.checked_add(FAILURE_PAUSE_MS).ok_or(Error::Invalid)?,
        observed: previous.as_ref().map_or(0, |s| s.observed),
        activation: previous
            .as_ref()
            .map(|s| s.activation.clone())
            .unwrap_or_default(),
        sha: previous.as_ref().map(|s| s.sha.clone()).unwrap_or_default(),
        batch: previous
            .as_ref()
            .map(|s| s.batch.clone())
            .unwrap_or_default(),
    };
    if tx.execute(
        "insert into actions_cursor(repo_id,full,owner_id,ticket,not_before) values(?,?,?,?,?)
        on conflict(repo_id) do update set ticket=excluded.ticket,not_before=excluded.not_before
        where full=excluded.full and owner_id=excluded.owner_id and not_before<=?",
        params![
            g.repository_id,
            g.full,
            g.owner_id,
            scan.ticket,
            scan.not_before,
            at
        ],
    )? != 1
        || read(&tx, g)?.as_ref() != Some(&scan)
        || !g.current_in(&tx, None)?
    {
        return Err(Error::Storage);
    }
    tx.commit()?;
    Ok(Some(scan))
}

pub(crate) fn quota_ready(db: &Db) -> Result<()> {
    let c = db.0.lock().unwrap();
    let until: i64 = c.query_row(
        "select coalesce((select resume from actions_quota where slot=1),0)",
        [],
        |r| r.get(0),
    )?;
    if until > crate::db::now() {
        return Err(Error::Quota(until));
    }
    Ok(())
}

pub(crate) fn pause(db: &Db, until: i64) -> Result<()> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let expected: i64 = tx.query_row(
        "select max(?1,coalesce((select resume from actions_quota where slot=1),0))",
        [until],
        |r| r.get(0),
    )?;
    if tx.execute("insert into actions_quota(slot,resume) values(1,?) on conflict(slot) do update set resume=excluded.resume",[expected])?!=1
        || tx.query_row("select resume from actions_quota where slot=1",[],|r|r.get::<_,i64>(0))?!=expected {return Err(Error::Storage);}
    tx.commit()?;
    Ok(())
}

pub(super) fn record(
    db: &Db,
    g: &Grant,
    scan: &Scan,
    head: &Head,
    failures: &[Failure],
    at: i64,
) -> Result<()> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if at < scan.observed
        || at >= scan.not_before
        || !g.current_in(&tx, None)?
        || read(&tx, g)?.as_ref() != Some(scan)
    {
        return Err(Error::Revoked);
    }
    let mut expected = Vec::new();
    for f in failures {
        if !f.valid() || f.branch != head.branch || f.sha != head.sha {
            return Err(Error::Invalid);
        }
        let payload = serde_json::to_string(f).map_err(|_| Error::Invalid)?;
        let job = tx
            .query_row(
                "select job from actions_failures where repo_id=? and run=? and attempt=?",
                params![g.repository_id, f.run, f.attempt],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten();
        if tx.execute("insert into actions_failures(repo_id,owner_id,full,run,attempt,payload,batch)
            values(?,?,?,?,?,?,?) on conflict(repo_id,run,attempt) do update set batch=excluded.batch
            where owner_id=excluded.owner_id and full=excluded.full and payload=excluded.payload",
            params![g.repository_id,g.owner_id,g.full,f.run,f.attempt,payload,scan.ticket])?!=1 {return Err(Error::Storage);}
        expected.push((f.run, f.attempt, payload, job));
    }
    let cursor = Scan {
        ticket: String::new(),
        observed: at,
        sha: head.sha.clone(),
        batch: scan.ticket.clone(),
        activation: g.generation().to_owned(),
        not_before: at.checked_add(POLL_GAP_MS).ok_or(Error::Invalid)?,
    };
    if tx.execute(
        "update actions_cursor set ticket='',observed=?,sha=?,batch=?,not_before=?,activation=?
        where repo_id=? and ticket=? and not_before=? and observed=? and sha=? and batch=? and activation=?",
        params![
            at,
            cursor.sha,
            cursor.batch,
            cursor.not_before,
            cursor.activation,
            g.repository_id,
            scan.ticket,
            scan.not_before,
            scan.observed,
            scan.sha,
            scan.batch,
            scan.activation
        ],
    )? != 1
        || read(&tx, g)?.as_ref() != Some(&cursor)
        || !g.current_in(&tx, None)?
    {
        return Err(Error::Storage);
    }
    let actual = tx
        .prepare(
            "select run,attempt,payload,job from actions_failures
            where repo_id=? and owner_id=? and full=? and batch=? order by run,attempt",
        )?
        .query_map(
            params![g.repository_id, g.owner_id, g.full, scan.ticket],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?
        .collect::<rusqlite::Result<Vec<(i64, i64, String, Option<i64>)>>>()?;
    if actual != expected {
        return Err(Error::Storage);
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn status(db: &Db, g: &Grant) -> Result<Value> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction()?;
    if !g.current_in(&tx, None)? {
        return Err(Error::Revoked);
    }
    let Some(scan) = read(&tx, g)? else {
        return Ok(Value::Null);
    };
    if scan.observed > 0 && scan.activation != g.generation() {
        return Ok(Value::Null);
    }
    let count:i64=tx.query_row("select count(*) from actions_failures where repo_id=? and owner_id=? and full=? and batch=?",
        params![g.repository_id,g.owner_id,g.full,scan.batch],|r|r.get(0))?;
    let quota: i64 = tx.query_row(
        "select coalesce((select resume from actions_quota where slot=1),0)",
        [],
        |r| r.get(0),
    )?;
    tx.commit()?;
    Ok(
        serde_json::json!({"observed":scan.observed,"sha":scan.sha,"failures":count,
        "not_before":scan.not_before.max(quota),"complete":scan.ticket.is_empty()}),
    )
}

pub(super) fn candidates(db: &Db, g: &Grant, at: i64) -> Result<Vec<Failure>> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let scan = read(&tx, g)?.ok_or(Error::Storage)?;
    if !scan.ticket.is_empty()
        || scan.activation != g.generation()
        || !g.current_in(&tx, None)?
        || at < scan.observed
        || at >= scan.not_before
    {
        return Err(Error::Revoked);
    }
    let rows=tx.prepare(
        "select run,attempt,payload from actions_failures where repo_id=? and owner_id=? and full=? and batch=?
        and job is null order by checked,run limit 3"
    )?.query_map(params![g.repository_id,g.owner_id,g.full,scan.batch],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut items = Vec::new();
    for (run, attempt, raw) in rows {
        let f: Failure = serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
        if !f.valid() || f.run!=run || f.attempt!=attempt || f.sha!=scan.sha || f.raw()?!=raw
            || tx.execute("update actions_failures set checked=? where repo_id=? and run=? and attempt=? and batch=? and job is null and payload=?",
                params![at,g.repository_id,run,attempt,scan.batch,raw])?!=1
            || !tx.query_row("select exists(select 1 from actions_failures where repo_id=? and run=? and attempt=?
                    and batch=? and job is null and payload=? and checked=?)",params![g.repository_id,run,attempt,scan.batch,raw,at],|r|r.get::<_,bool>(0))? {
            return Err(Error::Storage);
        }
        items.push(f);
    }
    tx.commit()?;
    Ok(items)
}

pub(super) fn source(c: &Connection, g: &Grant, job: i64) -> Result<Option<Failure>> {
    let row = c
        .query_row(
            "select repo_id,owner_id,full,run,attempt,payload from actions_failures where job=?",
            [job],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((repo, owner, full, run, attempt, payload)) = row else {
        return Ok(None);
    };
    let f: Failure = serde_json::from_str(&payload).map_err(|_| Error::Storage)?;
    if !f.valid()
        || g.repository_id != repo
        || g.owner_id != owner
        || g.full != full
        || f.run != run
        || f.attempt != attempt
        || f.raw()? != payload
    {
        return Err(Error::Storage);
    }
    Ok(Some(f))
}

pub(super) fn job_source(db: &Db, g: &Grant, j: &crate::db::Job) -> Result<Option<Failure>> {
    let c = db.0.lock().unwrap();
    let source = source(&c, g, j.id)?;
    if let Some(item) = &source {
        let expected = item.details();
        if j.kind != "fix"
            || j.num != 0
            || j.repo != g.full
            || j.hunt()
            || j.pr.is_some()
            || j.d.get("after").is_some()
            || j.d.get("source_comments").is_some()
            || j.url
                != format!(
                    "https://github.com/{}/actions/runs/{}/attempts/{}",
                    g.full, item.run, item.attempt
                )
            || j.d.get("api").is_some()
            || ["actions", "ext", "title", "body"]
                .iter()
                .any(|k| j.d[*k] != expected[*k])
        {
            return Err(Error::Invalid);
        }
    } else if j.d.get("actions").is_some()
        || j.d["ext"]["src"] == super::SOURCE
        || ((j.d.get("api").is_some()
            || (j.ext() && !j.d["after"].is_i64())
            || j.url
                .starts_with(&format!("https://github.com/{}/actions/runs/", g.full)))
            && c.query_row(
                "select exists(select 1 from private_installation)",
                [],
                |r| r.get::<_, bool>(0),
            )?)
    {
        return Err(Error::Revoked);
    }
    Ok(source)
}

pub(super) fn enqueue(db: &Db, g: &Grant, f: &Failure, at: i64) -> Result<i64> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let scan = read(&tx, g)?.ok_or(Error::Storage)?;
    if !scan.ticket.is_empty()
        || scan.activation != g.generation()
        || !g.current_in(&tx, None)?
        || scan.sha != f.sha
        || at < scan.observed
        || at >= scan.not_before
        || !f.valid()
    {
        return Err(Error::Revoked);
    }
    let active: i64 = tx.query_row(
        "select count(*) from jobs where st not in ('done','drop')
        and (json_extract(d,'$.api')=1 or json_type(d,'$.actions') is not null)",
        [],
        |r| r.get(0),
    )?;
    if active >= 20 {
        return Err(Error::Conflict);
    }
    let data = f.details();
    let title = data["title"].as_str().ok_or(Error::Invalid)?;
    let url = format!(
        "https://github.com/{}/actions/runs/{}/attempts/{}",
        g.full, f.run, f.attempt
    );
    let raw = data.to_string();
    if tx.execute(
        "insert into jobs(repo,num,kind,title,url,st,why,d,prio,t0,t1)
        values(?,0,'fix',?,?,'vet','GitHub Actions',?,-0.7,?,?)",
        params![g.full, title, url, raw, at, at],
    )? != 1
    {
        return Err(Error::Storage);
    }
    let job = tx.last_insert_rowid();
    if job<=0 || tx.execute("update actions_failures set job=?
        where repo_id=? and owner_id=? and full=? and run=? and attempt=? and payload=? and batch=? and job is null",
        params![job,g.repository_id,g.owner_id,g.full,f.run,f.attempt,f.raw()?,scan.batch])?!=1
        || source(&tx,g,job)?.as_ref()!=Some(f) || !g.current_in(&tx,Some(job))? || read(&tx,g)?.as_ref()!=Some(&scan)
        || !tx.query_row("select exists(select 1 from jobs where id=? and repo=? and title=? and url=? and d=? and num=0
            and kind='fix' and st='vet' and why='GitHub Actions' and prio=-0.7 and t0=? and t1=? and pr is null)",
            params![job,g.full,title,url,raw,at,at],|r|r.get::<_,bool>(0))? {
        return Err(Error::Storage);
    }
    tx.commit()?;
    Ok(job)
}
