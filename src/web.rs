mod access;
mod auth;
mod google;
use crate::app::{Ax, WS};
use crate::db::now;
use crate::pa;
use crate::session::Audience;
use axum::body::{to_bytes, Body};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, State};
use axum::http::{HeaderMap, Method, Request, Response, StatusCode};
use axum::response::IntoResponse;
use rust_embed::RustEmbed;
use serde_json::{json, Value};

#[derive(RustEmbed)]
#[folder = "ui/"]
struct Ui;

// Keep the authenticated session so the owner can configure the paused office.
fn wipe_office_data(db: &crate::db::Db) -> rusqlite::Result<()> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // An empty live worker inventory cannot prove that an outstanding
    // provider call has finished or that its usage has been reconciled.
    // A wipe cannot invalidate a shared claim or prove that a pending
    // delivery failed. Keep its local counterpart and the installation ID.
    if crate::db::has_unresolved_provider_usage(&tx)? || tx.query_row(
        "select exists(
            select 1 from private_installation
            union all select 1 from coordination_state
            union all select 1 from coordination_completed
            union all select 1 from watcher_outbox where state='uncertain'
            union all select 1 from steward_closures where state not in ('complete','observed')
            union all select 1 from kv where k glob 'submit_publication:*'
               or k glob 'steward:merge_attempt:*'
               or (k glob 'steward:update:*' and case when json_valid(v)
                  then coalesce(json_extract(v,'$.status'),'') not in ('observed','updated','blocked')
                  else 1 end)
            union all select 1 from jobs where st<>'done' and case when json_valid(d)
                then json_type(d,'$.fix_push_intent') is not null or json_type(d,'$.fork_intent') is not null
                else 1 end
            union all select 1 from actions_quota where resume>?
         )", [crate::db::now()], |row| row.get::<_,bool>(0))? {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.execute_batch(
        "delete from job_dependencies;
         delete from job_schedule;
         delete from watcher_inbox;
         delete from watcher_retry;
         delete from watcher_outbox;
         delete from github_issues;
         delete from vet_ready_intent_quarantine;
         delete from vet_ready_intents;
         delete from jobs;
         delete from ev;
         delete from prs;
         delete from cost;
         delete from fix_attempts;
         delete from coderabbit_requests;
         delete from coderabbit_findings;
         delete from coderabbit_cycles;
         delete from tok;
         delete from seen;
         delete from cm;
         delete from rp;
         delete from steward_closures;
         delete from actions_failures;
         delete from actions_cursor;
         delete from actions_quota;
         delete from repository_replies;
         delete from repository_jobs;
         delete from repository_bindings;
         delete from hs;
         delete from lnk;
         delete from kv;
         insert into kv(k,v) values('man','true');",
    )?;
    let rows_remain: bool = tx.query_row(
        "select exists(
           select 1 from job_dependencies
           union all select 1 from job_schedule
           union all select 1 from watcher_inbox
           union all select 1 from watcher_retry
           union all select 1 from watcher_outbox
           union all select 1 from github_issues
           union all select 1 from vet_ready_intent_quarantine
           union all select 1 from vet_ready_intents
           union all select 1 from jobs
           union all select 1 from ev
           union all select 1 from prs
           union all select 1 from cost
           union all select 1 from fix_attempts
           union all select 1 from coderabbit_requests
           union all select 1 from coderabbit_findings
           union all select 1 from coderabbit_cycles
           union all select 1 from tok
           union all select 1 from seen
           union all select 1 from cm
           union all select 1 from rp
           union all select 1 from steward_closures
           union all select 1 from actions_failures
           union all select 1 from actions_cursor
           union all select 1 from actions_quota
           union all select 1 from repository_replies
           union all select 1 from repository_jobs
           union all select 1 from repository_bindings
           union all select 1 from hs
           union all select 1 from lnk
         )",
        [],
        |row| row.get(0),
    )?;
    let kv_rows: Vec<(String, String)> = {
        let mut statement = tx.prepare("select k,v from kv order by k")?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    if rows_remain || kv_rows != [("man".to_string(), "true".to_string())] {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.commit()?;
    crate::app::chg();
    Ok(())
}

// The candidate set is captured inside the cleanup transaction. A terminal
// job can still be needed to reconcile an outstanding provider receipt.
fn history_cleanup_has_unresolved_receipts(
    tx: &rusqlite::Transaction<'_>,
) -> rusqlite::Result<bool> {
    let sql = format!(
        "select exists(select 1 from cost join temp.history_cleanup_jobs target
         on target.id=cost.job where state in ('reserved','uncertain') or ({}))",
        crate::db::INVALID_DAILY_COST_SQL
    );
    tx.query_row(&sql, [], |row| row.get(0))
}

// Preserve prerequisite evidence required by jobs that may still execute.
fn clear_job_history(db: &crate::db::Db) -> rusqlite::Result<()> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "create temp table history_cleanup_jobs as
           select id from jobs where st in ('done','drop') and not exists(
             select 1 from job_dependencies dep join jobs dependent on dependent.id=dep.job
             where dep.prerequisite=jobs.id and (dependent.st is null or dependent.st not in ('done','drop')));
         create temp table history_cleanup_schedules as
           select s.job from job_schedule s
           where not exists(select 1 from jobs j where j.id=s.job)
             or s.job in (select id from history_cleanup_jobs);
         create temp table history_cleanup_dependencies as
           select dep.job,dep.prerequisite from job_dependencies dep
           where not exists(select 1 from jobs j where j.id=dep.job)
             or dep.job in (select id from history_cleanup_jobs);
         create temp table history_cleanup_quarantine as
           select q.id from vet_ready_intent_quarantine q
           where not exists(select 1 from jobs j where j.id=q.job)
             or q.job in (select id from history_cleanup_jobs);
         create temp table history_cleanup_vet_intents as
           select i.job from vet_ready_intents i
           where not exists(select 1 from jobs j where j.id=i.job and j.st='vet');
         create temp table history_cleanup_attempts as
           select f.id from fix_attempts f
           where not exists(select 1 from jobs j where j.id=f.job)
             or f.job in (select id from history_cleanup_jobs);
         create temp table history_cleanup_exposures as
           select k.rowid as rowid,k.k from kv k where k.k glob 'lesson_exposure:*' and (
             not exists(
               select 1 from fix_attempts f
               where k.k=printf('lesson_exposure:%lld:%lld:%lld',f.id,f.job,f.started))
             or exists(
               select 1 from fix_attempts f join history_cleanup_jobs j on j.id=f.job
               where k.k=printf('lesson_exposure:%lld:%lld:%lld',f.id,f.job,f.started))
             or exists(
               select 1 from fix_attempts f join history_cleanup_attempts t on t.id=f.id
               where k.k=printf('lesson_exposure:%lld:%lld:%lld',f.id,f.job,f.started)));
         create temp table history_cleanup_events as
           select e.id from ev e where e.j is null
             or not exists(select 1 from jobs j where j.id=e.j)
             or e.j in (select id from history_cleanup_jobs);",
    )?;
    if history_cleanup_has_unresolved_receipts(&tx)? {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.execute_batch(
        "create temp table history_cleanup_counts as
         select
           (select count(*) from jobs) as jobs,
           (select count(*) from job_schedule) as schedules,
           (select count(*) from job_dependencies) as dependencies,
           (select count(*) from vet_ready_intent_quarantine) as quarantine,
           (select count(*) from vet_ready_intents) as vet_intents,
           (select count(*) from fix_attempts) as attempts,
           (select count(*) from kv) as kv_rows,
           (select count(*) from ev) as events;",
    )?;
    tx.execute_batch(
        "delete from jobs where st in ('done','drop') and not exists(
           select 1 from job_dependencies dep join jobs dependent on dependent.id=dep.job
           where dep.prerequisite=jobs.id and (dependent.st is null or dependent.st not in ('done','drop')));
         delete from job_schedule where job not in (select id from jobs);
         delete from job_dependencies where job not in (select id from jobs);
         delete from vet_ready_intent_quarantine where job not in (select id from jobs);
         delete from vet_ready_intents where job not in (select id from jobs where st='vet');
         delete from fix_attempts where job not in (select id from jobs);
         delete from kv where k glob 'lesson_exposure:*' and not exists(
           select 1 from fix_attempts f where kv.k=printf('lesson_exposure:%lld:%lld:%lld',f.id,f.job,f.started));
         delete from ev where j is null or j not in (select id from jobs);",
    )?;
    let cleanup_targets_remain: bool = tx.query_row(
        "select exists(
           select 1 from jobs j
           where j.st in ('done','drop') and not exists(
             select 1 from job_dependencies dep join jobs dependent on dependent.id=dep.job
             where dep.prerequisite=j.id and (dependent.st is null or dependent.st not in ('done','drop')))
           union all
           select 1 from job_schedule s where not exists(select 1 from jobs j where j.id=s.job)
           union all
           select 1 from job_dependencies dep where not exists(select 1 from jobs j where j.id=dep.job)
           union all
           select 1 from vet_ready_intent_quarantine q
           where not exists(select 1 from jobs j where j.id=q.job)
           union all
           select 1 from vet_ready_intents i
           where not exists(select 1 from jobs j where j.id=i.job and j.st='vet')
           union all
           select 1 from fix_attempts f where not exists(select 1 from jobs j where j.id=f.job)
           union all
           select 1 from kv k where k.k glob 'lesson_exposure:*' and not exists(
             select 1 from fix_attempts f
             where k.k=printf('lesson_exposure:%lld:%lld:%lld',f.id,f.job,f.started))
           union all
           select 1 from ev e where e.j is null or not exists(select 1 from jobs j where j.id=e.j)
         )",
        [],
        |row| row.get(0),
    )?;
    let captured_targets_remain: bool = tx.query_row(
        "select exists(
           select 1 from temp.history_cleanup_jobs t join jobs j on j.id=t.id
           union all
           select 1 from temp.history_cleanup_schedules t join job_schedule s on s.job=t.job
           union all
           select 1 from temp.history_cleanup_dependencies t
             join job_dependencies dep on dep.job=t.job and dep.prerequisite=t.prerequisite
           union all
           select 1 from temp.history_cleanup_quarantine t
             join vet_ready_intent_quarantine q on q.id=t.id
           union all
           select 1 from temp.history_cleanup_vet_intents t join vet_ready_intents i on i.job=t.job
           union all
           select 1 from temp.history_cleanup_attempts t join fix_attempts f on f.id=t.id
           union all
           select 1 from temp.history_cleanup_exposures t join kv k on k.rowid=t.rowid
           union all
           select 1 from temp.history_cleanup_events t join ev e on e.id=t.id
         )",
        [],
        |row| row.get(0),
    )?;
    let cleanup_counts_mismatch: bool = tx.query_row(
        "select exists(
           select 1 from temp.history_cleanup_counts c
           where (select count(*) from jobs) + (select count(*) from temp.history_cleanup_jobs) <> c.jobs
             or (select count(*) from job_schedule) + (select count(*) from temp.history_cleanup_schedules) <> c.schedules
             or (select count(*) from job_dependencies) + (select count(*) from temp.history_cleanup_dependencies) <> c.dependencies
             or (select count(*) from vet_ready_intent_quarantine) + (select count(*) from temp.history_cleanup_quarantine) <> c.quarantine
             or (select count(*) from vet_ready_intents) + (select count(*) from temp.history_cleanup_vet_intents) <> c.vet_intents
             or (select count(*) from fix_attempts) + (select count(*) from temp.history_cleanup_attempts) <> c.attempts
             or (select count(*) from kv) + (select count(*) from temp.history_cleanup_exposures) <> c.kv_rows
             or (select count(*) from ev) + (select count(*) from temp.history_cleanup_events) <> c.events
         )",
        [],
        |row| row.get(0),
    )?;
    if cleanup_targets_remain
        || captured_targets_remain
        || cleanup_counts_mismatch
        || history_cleanup_has_unresolved_receipts(&tx)?
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.execute_batch(
        "drop table temp.history_cleanup_jobs;
         drop table temp.history_cleanup_counts;
         drop table temp.history_cleanup_schedules;
         drop table temp.history_cleanup_dependencies;
         drop table temp.history_cleanup_quarantine;
         drop table temp.history_cleanup_vet_intents;
         drop table temp.history_cleanup_attempts;
         drop table temp.history_cleanup_exposures;
         drop table temp.history_cleanup_events;",
    )?;
    tx.commit()?;
    crate::app::chg();
    Ok(())
}

// The caller serializes owner actions with worker admission.
fn owner_job_transition(
    db: &crate::db::Db,
    id: i64,
    approve: bool,
    assigned: bool,
    b: &Value,
) -> rusqlite::Result<()> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let (st, raw): (String, String) =
        tx.query_row("select st,d from jobs where id=?", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let metadata =
        crate::codex_usage::unique_json(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
    if !metadata.is_object() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let publication_pending: bool = tx.query_row(
        "select exists(select 1 from kv where k=?)",
        [format!("submit_publication:{id}")],
        |row| row.get(0),
    )?;
    let publication_pending = publication_pending
        || metadata.get("fork_intent").is_some()
        || metadata.get("fix_push_intent").is_some()
        || metadata.get("local_rewrite_intent").is_some();
    if approve {
        if st != "approve" || publication_pending {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        let mut d = metadata;
        for k in ["pt", "pb"] {
            if let Some(t) = b[k].as_str().filter(|s| !s.trim().is_empty()) {
                d[k] = json!(t.trim());
            }
        }
        d["ap"] = json!(true);
        let job = crate::pipe::approval::approve(&tx, id, b, &mut d)?;
        let data = d.to_string();
        let at = now();
        let changed = tx.execute(
            "update jobs set st='submit',why='approved, submitting',d=?,t1=? where id=?",
            rusqlite::params![data, at, id],
        )?;
        let retained: bool = tx.query_row(
            "select exists(select 1 from jobs where id=?1 and st='submit'
             and why='approved, submitting' and d=?2 and t1=?3)",
            rusqlite::params![id, data, at],
            |row| row.get(0),
        )?;
        if changed != 1 || !retained || !crate::pipe::approval::retained(&tx, job.as_ref(), &d)? {
            return Err(rusqlite::Error::InvalidQuery);
        }
    } else if !publication_pending
        && (st == "approve" || (!assigned && matches!(st.as_str(), "ready" | "vet" | "park")))
    {
        let at = now();
        let changed = tx.execute(
            "update jobs set st='drop',why='dropped by the owner',t1=? where id=?",
            rusqlite::params![at, id],
        )?;
        let retained: bool = tx.query_row(
            "select exists(select 1 from jobs where id=?1 and st='drop'
             and why='dropped by the owner' and d=?2 and t1=?3)",
            rusqlite::params![id, raw, at],
            |row| row.get(0),
        )?;
        if changed != 1 || !retained {
            return Err(rusqlite::Error::InvalidQuery);
        }
    } else if !matches!(st.as_str(), "done" | "drop") {
        let key = format!("kill:{id}");
        let changed = tx.execute(
            "insert into kv(k,v) values(?,'true') on conflict(k) do update set v='true'",
            [&key],
        )?;
        let retained: bool = tx.query_row(
            "select exists(select 1 from kv where k=?1 and v='true')
             and exists(select 1 from jobs where id=?2 and st=?3 and d=?4)",
            rusqlite::params![key, id, st, raw],
            |row| row.get(0),
        )?;
        if changed != 1 || !retained {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    tx.commit()?;
    crate::app::chg();
    crate::app::schedule_wake();
    if !approve {
        crate::pipe::wake_ci_slots();
    }
    Ok(())
}

fn remove_repository(db: &crate::db::Db, repo: &str) -> rusqlite::Result<()> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let active: bool = tx.query_row(
        "select exists(select 1 from jobs where repo=? and
          (st in ('hunt','repro','fix','ci','review','gate') or
           (st<>'done' and (json_type(d,'$.fork_intent') is not null
            or json_type(d,'$.fix_push_intent') is not null
            or json_type(d,'$.local_rewrite_intent') is not null
            or exists(select 1 from kv where k='submit_publication:'||jobs.id)))))",
        [repo],
        |row| row.get(0),
    )?;
    if active {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.execute("delete from rp where full=?", [repo])?;
    tx.execute(
        "update jobs set st='drop', why='repository removed' where repo=? and st in ('vet','ready','approve','park','submit')",
        [repo],
    )?;
    tx.commit()?;
    crate::app::chg();
    Ok(())
}

// Called under update_transition, so no lane, Vet or merge can acquire
// a new reservation while removal is checking the existing reservations.
fn repository_removal_idle(a: &Ax, repo: &str) -> bool {
    if a.drain.load(std::sync::atomic::Ordering::SeqCst)
        || a.act
            .lock()
            .unwrap()
            .iter()
            .any(|entry| entry.split_once(' ').is_some_and(|(r, _)| r == repo))
        || a.merge_in_progress.lock().unwrap().contains(repo)
    {
        return false;
    }
    let mut reserved: Vec<i64> = a.lk.lock().unwrap().iter().copied().collect();
    reserved.extend(a.vtk.lock().unwrap().iter().copied());
    reserved.into_iter().all(|id| {
        matches!(
            a.db.try_n(
                "select count(*) from jobs where id=? and repo<>?",
                pa![id, repo.to_string()],
            ),
            Ok(1)
        )
    })
}

fn add_inactive_repo(
    db: &crate::db::Db,
    repo: &str,
    ci: &str,
    setup: &str,
    pin: Option<(
        &crate::coordination::Coordinator,
        &crate::gh::OwnedRepository,
    )>,
) -> rusqlite::Result<()> {
    let mut conn = db.0.lock().unwrap();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let inserted = tx.execute(
        "insert into rp(full,ci,setup,mode,t0,on_) select ?1,?2,?3,'ask',?4,0
         where not exists(select 1 from rp where full=?1 collate nocase)",
        rusqlite::params![repo, ci, setup, now()],
    )?;
    if let Some((profile, remote)) = pin {
        if remote.full != repo || !ci.is_empty() || !setup.is_empty() {
            return Err(rusqlite::Error::InvalidQuery);
        }
        crate::repository::detection::pin_paused(&tx, profile, remote)
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
    } else if tx.query_row(
        "select exists(select 1 from private_installation)",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if inserted != 1
        || !tx.query_row(
            "select on_=0 and mode='ask' and ci=?2 and setup=?3 from rp where full=?1",
            [repo, ci, setup],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.commit()?;
    crate::app::chg();
    Ok(())
}

fn save_repo_settings(
    db: &crate::db::Db,
    repo: &str,
    b: &Value,
    approval: Option<&crate::repository::Activation>,
) -> rusqlite::Result<()> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let active: i64 = tx.query_row("select on_ from rp where full=?", [repo], |row| row.get(0))?;
    let expected = match b.get("on_") {
        None => active,
        Some(Value::Bool(value)) => i64::from(*value),
        Some(value) => value
            .as_i64()
            .filter(|v| matches!(v, 0 | 1))
            .ok_or(rusqlite::Error::InvalidQuery)?,
    };
    match (approval, b.get("on_"), expected) {
        (Some(grant), Some(_), 1) => grant.save(&tx, repo)?,
        (None, None, _) | (None, Some(_), 0) => {}
        _ => return Err(rusqlite::Error::InvalidQuery),
    }
    for (k, kind) in [
        ("iss", 0),
        ("hunt", 0),
        ("feat", 0),
        ("nm", 0),
        ("on_", 0),
        ("merge", 0),
        ("auto_merge", 0),
        ("local_merge", 0),
        ("steward_repair", 0),
        ("steward_close", 0),
        ("auto_recover_drops", 0),
        ("maxo", 1),
        ("maxd", 1),
        ("bud", 3),
        ("ci", 2),
        ("setup", 2),
        ("rules", 2),
        ("mode", 2),
        ("lang", 2),
        ("skl", 2),
        ("trust", 2),
    ] {
        let v = &b[k];
        if v.is_null() {
            continue;
        }
        match kind {
            3 => {
                let x = v.as_f64().unwrap_or(0.0).clamp(0.0, 100_000.0);
                tx.execute(
                    &format!("update rp set {k}=? where full=?"),
                    rusqlite::params![x, repo],
                )?;
            }
            0 => {
                let x = v
                    .as_bool()
                    .map(|x| x as i64)
                    .or(v.as_i64())
                    .unwrap_or(0)
                    .clamp(0, 1);
                tx.execute(
                    &format!("update rp set {k}=? where full=?"),
                    rusqlite::params![x, repo],
                )?;
            }
            1 => {
                let x = v.as_i64().unwrap_or(3).clamp(0, 10000);
                tx.execute(
                    &format!("update rp set {k}=? where full=?"),
                    rusqlite::params![x, repo],
                )?;
            }
            _ => {
                let mut s = v.as_str().unwrap_or("").trim().to_string();
                if k == "mode" && s != "auto" {
                    s = "ask".into();
                }
                if k == "lang" {
                    s = pr_lang(&s).into();
                }
                // F12.1: the trust tier is never coerced; an invalid value
                // rejects the whole change.
                if k == "trust" && !matches!(s.as_str(), "trusted" | "untrusted") {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                s = crate::sh::head(&s, 4000);
                tx.execute(
                    &format!("update rp set {k}=? where full=?"),
                    rusqlite::params![s, repo],
                )?;
            }
        }
    }
    tx.execute(
        "delete from kv where k=? or k like ?",
        rusqlite::params![format!("cired:{repo}"), format!("cired:{repo}@%")],
    )?;
    crate::db::sync_trust_schema_version(&tx)?;
    if tx.query_row("select on_ from rp where full=?", [repo], |row| {
        row.get::<_, i64>(0)
    })? != expected
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if let Some(grant) = approval {
        grant.confirm(&tx, repo)?;
    }
    tx.commit()?;
    crate::app::chg();
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HostRecord {
    id: String,
    ssh: String,
    dk: i64,
    ln: i64,
    ci: i64,
    gb: i64,
    raw: i64,
    on: i64,
    t0: i64,
    no: String,
    cpu: i64,
    trust: String,
}

impl HostRecord {
    fn setup_receipt(&self) -> String {
        json!({
            "id": self.id,
            "ssh": self.ssh,
            "dk": self.dk,
            "ln": self.ln,
            "ci": self.ci,
            "gb": self.gb,
            "raw": self.raw,
            "on": self.on,
            "t0": self.t0,
            "no": self.no,
            "cpu": self.cpu,
            "trust": self.trust,
        })
        .to_string()
    }

    fn worker_config(&self) -> crate::sh::Ho {
        crate::sh::Ho {
            id: self.id.clone(),
            ssh: self.ssh.clone(),
            dk: self.dk == 1,
            ln: self.ln.clamp(1, 8),
            ci: self.ci.clamp(1, 8),
            gb: self.gb.max(5),
            on: self.on == 1,
            no: self
                .no
                .split([',', ' '])
                .map(|value| value.trim().to_lowercase())
                .filter(|value| !value.is_empty())
                .collect(),
            cpu: self.cpu.max(0),
            trust: self.trust.clone(),
        }
    }
}

fn host_record(
    connection: &rusqlite::Connection,
    id: &str,
) -> rusqlite::Result<Option<HostRecord>> {
    use rusqlite::OptionalExtension;

    connection
        .query_row(
            "select id,ssh,dk,ln,ci,gb,raw,on_,t0,no,cpu,trust from hs
             where id=? and typeof(id)='text' and typeof(ssh)='text'
             and typeof(dk)='integer' and typeof(ln)='integer' and typeof(ci)='integer'
             and typeof(gb)='integer' and typeof(raw)='integer' and typeof(on_)='integer'
             and typeof(t0)='integer' and typeof(no)='text' and typeof(cpu)='integer'",
            [id],
            |row| {
                Ok(HostRecord {
                    id: row.get(0)?,
                    ssh: row.get(1)?,
                    dk: row.get(2)?,
                    ln: row.get(3)?,
                    ci: row.get(4)?,
                    gb: row.get(5)?,
                    raw: row.get(6)?,
                    on: row.get(7)?,
                    t0: row.get(8)?,
                    no: row.get(9)?,
                    cpu: row.get(10)?,
                    trust: row.get(11)?,
                })
            },
        )
        .optional()
}

fn host_readiness_exists(connection: &rusqlite::Connection, id: &str) -> rusqlite::Result<bool> {
    connection.query_row(
        "select exists(select 1 from kv where k=?)",
        [format!("up:{id}")],
        |row| row.get(0),
    )
}

fn host_readiness_matches(
    connection: &rusqlite::Connection,
    id: &str,
    expected_ready: bool,
) -> rusqlite::Result<bool> {
    if !expected_ready {
        return Ok(!host_readiness_exists(connection, id)?);
    }
    use rusqlite::OptionalExtension;

    let value: Option<String> = connection
        .query_row(
            "select v from kv where k=? and typeof(v)='text'",
            [format!("up:{id}")],
            |row| row.get(0),
        )
        .optional()?;
    Ok(value.as_deref() == Some("true"))
}

fn host_setup_key(id: &str) -> String {
    format!("host_setup:{id}")
}

fn host_setup_exists(connection: &rusqlite::Connection, id: &str) -> rusqlite::Result<bool> {
    connection.query_row(
        "select exists(select 1 from kv where k=?)",
        [host_setup_key(id)],
        |row| row.get(0),
    )
}

fn host_setup_value(
    connection: &rusqlite::Connection,
    id: &str,
) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;

    connection
        .query_row(
            "select v from kv where k=? and typeof(v)='text'",
            [host_setup_key(id)],
            |row| row.get(0),
        )
        .optional()
}

fn write_host_setup(
    transaction: &rusqlite::Transaction<'_>,
    expected: &HostRecord,
) -> rusqlite::Result<()> {
    let key = host_setup_key(&expected.id);
    let value = expected.setup_receipt();
    let changed = transaction.execute(
        "insert into kv(k,v) values(?,?) on conflict(k) do update set v=excluded.v",
        rusqlite::params![key, value],
    )?;
    if changed != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let stored: String = transaction.query_row(
        "select v from kv where k=? and typeof(v)='text'",
        [host_setup_key(&expected.id)],
        |row| row.get(0),
    )?;
    if stored != expected.setup_receipt() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

fn clear_host_setup(
    transaction: &rusqlite::Transaction<'_>,
    id: &str,
    expected: Option<&str>,
) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;

    let key = host_setup_key(id);
    let current: Option<String> = transaction
        .query_row(
            "select v from kv where k=? and typeof(v)='text'",
            [&key],
            |row| row.get(0),
        )
        .optional()?;
    if expected.is_some_and(|expected| current.as_deref() != Some(expected)) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let existed: bool =
        transaction.query_row("select exists(select 1 from kv where k=?)", [&key], |row| {
            row.get(0)
        })?;
    let changed = transaction.execute("delete from kv where k=?", [&key])?;
    let expected_changes = if existed { 1 } else { 0 };
    if changed != expected_changes || host_setup_exists(transaction, id)? {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

fn write_host_readiness(transaction: &rusqlite::Transaction<'_>, id: &str) -> rusqlite::Result<()> {
    let key = format!("up:{id}");
    let value = json!(true).to_string();
    let changed = transaction.execute(
        "insert into kv(k,v) values(?,?) on conflict(k) do update set v=excluded.v",
        rusqlite::params![key, value],
    )?;
    if changed != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let stored: String = transaction.query_row(
        "select v from kv where k=? and typeof(v)='text'",
        [format!("up:{id}")],
        |row| row.get(0),
    )?;
    if stored != "true" {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

fn preserve_host_setup_pending(db: &crate::db::Db, expected: &HostRecord) -> rusqlite::Result<()> {
    let mut connection = db.0.lock().unwrap();
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if !host_setup_exists(&transaction, &expected.id)? {
        write_host_setup(&transaction, expected)?;
    }
    transaction.commit()?;
    if !host_setup_exists(&connection, &expected.id)? {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

fn clear_host_readiness(transaction: &rusqlite::Transaction<'_>, id: &str) -> rusqlite::Result<()> {
    let key = format!("up:{id}");
    let existed = host_readiness_exists(transaction, id)?;
    let changed = transaction.execute("delete from kv where k=?", [key.as_str()])?;
    let expected_changes = if existed { 1 } else { 0 };
    if changed != expected_changes || host_readiness_exists(transaction, id)? {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

fn save_host_config(db: &crate::db::Db, requested: HostRecord) -> rusqlite::Result<HostRecord> {
    use rusqlite::OptionalExtension;

    if crate::net::reserved_host_id(&requested.id) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let mut connection = db.0.lock().unwrap();
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let prior_t0: Option<i64> = transaction
        .query_row("select t0 from hs where id=?", [&requested.id], |row| {
            row.get(0)
        })
        .optional()?;
    let expected = HostRecord {
        t0: prior_t0.unwrap_or(requested.t0),
        ..requested.clone()
    };
    let changed = transaction.execute(
        "insert into hs(id,ssh,dk,ln,ci,gb,raw,on_,t0,no,cpu,trust) values(?,?,?,?,?,?,?,?,?,?,?,?)
         on conflict(id) do update set ssh=excluded.ssh, dk=excluded.dk, ln=excluded.ln,
         ci=excluded.ci, gb=excluded.gb, raw=excluded.raw, on_=excluded.on_,
         no=excluded.no, cpu=excluded.cpu, trust=excluded.trust",
        rusqlite::params![
            requested.id,
            requested.ssh,
            requested.dk,
            requested.ln,
            requested.ci,
            requested.gb,
            requested.raw,
            requested.on,
            requested.t0,
            requested.no,
            requested.cpu,
            requested.trust
        ],
    )?;
    if changed != 1 || host_record(&transaction, &expected.id)? != Some(expected.clone()) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    clear_host_readiness(&transaction, &expected.id)?;
    write_host_setup(&transaction, &expected)?;
    crate::db::sync_trust_schema_version(&transaction)?;
    transaction.commit()?;

    let setup_value = expected.setup_receipt();
    if host_record(&connection, &expected.id)? != Some(expected.clone())
        || host_readiness_exists(&connection, &expected.id)?
        || host_setup_value(&connection, &expected.id)?.as_deref() != Some(&setup_value)
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    crate::app::chg();
    Ok(expected)
}

fn complete_host_setup(db: &crate::db::Db, expected: &HostRecord) -> rusqlite::Result<()> {
    let mut connection = db.0.lock().unwrap();
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if host_record(&transaction, &expected.id)? != Some(expected.clone()) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let setup_value: String = transaction.query_row(
        "select v from kv where k=? and typeof(v)='text'",
        [host_setup_key(&expected.id)],
        |row| row.get(0),
    )?;
    if setup_value != expected.setup_receipt() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let disabled_private = expected.on == 0
        && transaction.query_row(
            "select exists(select 1 from private_installation)",
            [],
            |row| row.get::<_, bool>(0),
        )?;
    let ready = expected.dk == 1 && !disabled_private;
    if ready {
        write_host_readiness(&transaction, &expected.id)?;
    }
    clear_host_setup(&transaction, &expected.id, Some(&setup_value))?;
    if host_record(&transaction, &expected.id)? != Some(expected.clone())
        || host_setup_exists(&transaction, &expected.id)?
        || !host_readiness_matches(&transaction, &expected.id, ready)?
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    transaction.commit()?;

    let verified = host_record(&connection, &expected.id)? == Some(expected.clone())
        && !host_setup_exists(&connection, &expected.id)?
        && host_readiness_matches(&connection, &expected.id, ready)?;
    if !verified {
        drop(connection);
        preserve_host_setup_pending(db, expected)?;
        return Err(rusqlite::Error::InvalidQuery);
    }
    crate::app::chg();
    Ok(())
}

fn remove_host_config(db: &crate::db::Db, id: &str) -> rusqlite::Result<()> {
    let mut connection = db.0.lock().unwrap();
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let existed: bool =
        transaction.query_row("select exists(select 1 from hs where id=?)", [id], |row| {
            row.get(0)
        })?;
    let changed = transaction.execute("delete from hs where id=?", [id])?;
    let expected_changes = if existed { 1 } else { 0 };
    if changed != expected_changes {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let remains: bool =
        transaction.query_row("select exists(select 1 from hs where id=?)", [id], |row| {
            row.get(0)
        })?;
    if remains {
        return Err(rusqlite::Error::InvalidQuery);
    }
    clear_host_readiness(&transaction, id)?;
    clear_host_setup(&transaction, id, None)?;
    transaction.commit()?;

    let remains: bool =
        connection.query_row("select exists(select 1 from hs where id=?)", [id], |row| {
            row.get(0)
        })?;
    if remains || host_readiness_exists(&connection, id)? || host_setup_exists(&connection, id)? {
        return Err(rusqlite::Error::InvalidQuery);
    }
    crate::app::chg();
    Ok(())
}

// Serialize repository policy changes with worker admission and removal.
fn with_update_transition<T>(a: &Ax, operation: impl FnOnce() -> T) -> T {
    let _transition = a.update_transition.lock().unwrap();
    operation()
}

struct HostSetupGuard {
    a: Ax,
    id: String,
    release_on_drop: bool,
}

impl HostSetupGuard {
    fn claim(a: &Ax, id: &str) -> Option<Self> {
        if !a.host_setup.lock().unwrap().insert(id.to_string()) {
            return None;
        }
        Some(Self {
            a: a.clone(),
            id: id.to_string(),
            release_on_drop: true,
        })
    }

    fn retain_after_unconfirmed_recovery(&mut self) {
        self.release_on_drop = false;
        self.a
            .host_setup_uncertain
            .lock()
            .unwrap()
            .insert(self.id.clone());
    }
}

impl Drop for HostSetupGuard {
    fn drop(&mut self) {
        if self.release_on_drop {
            self.a.host_setup.lock().unwrap().remove(&self.id);
        }
    }
}

fn work_class(job: &Value) -> &'static str {
    match job["kind"].as_str().unwrap_or("") {
        "hunt" => "discovered_bug",
        "mergecheck" => "pr_recheck",
        "review" => "pr_review",
        "rebase" => "branch_update",
        "fix" if job["d"]["opt"] == true => "optimization",
        "fix" if job["d"]["feat"] == true => "feature",
        "fix" if crate::db::Job::of(job.clone()).valid_external_report() => "reported_bug",
        "fix" if job["num"].as_i64().unwrap_or(0) == 0 => "discovered_bug",
        "fix" => "issue_bug",
        _ => "other",
    }
}

fn external_job_source(job: &Value) -> Value {
    let job = crate::db::Job::of(job.clone());
    if job.valid_external_report() {
        json!(job.ext_source())
    } else {
        Value::Null
    }
}

fn rs(c: StatusCode, ct: &str, b: impl Into<Body>) -> Response<Body> {
    Response::builder()
        .status(c)
        .header("content-type", ct)
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .header("x-frame-options", "DENY")
        .header("referrer-policy", "same-origin")
        .body(b.into())
        .unwrap()
}

fn js(v: Value) -> Response<Body> {
    rs(StatusCode::OK, "application/json", v.to_string())
}

fn er(c: StatusCode, m: &str) -> Response<Body> {
    rs(c, "application/json", json!({"error": m}).to_string())
}

// Parse OAuth query values as application/x-www-form-urlencoded, including
// percent-escapes and plus signs, without accepting a similarly named key.
fn query_value(query: &str, name: &str) -> String {
    reqwest::Url::parse(&format!("http://localhost/?{query}"))
        .ok()
        .and_then(|url| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        })
        .unwrap_or_default()
}

pub fn link_new(db: &crate::db::Db) -> rusqlite::Result<String> {
    Audience::Local.issue_code(db)
}

fn redeem_login_link(db: &crate::db::Db, code: &str) -> rusqlite::Result<Option<String>> {
    Audience::Local.redeem(db, code)
}

const LP: &str = "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>ApolloOffice</title><style>body{margin:0;min-height:100vh;display:grid;place-items:center;background:#0b0c0e;color:#ecebe6;font:14px/1.5 ui-monospace,Menlo,Consolas,monospace}div{max-width:420px;padding:24px}button{font:inherit;color:#0b0c0e;background:#ecebe6;border:0;border-radius:6px;padding:8px 16px;cursor:pointer}code{color:#4fb3e0}</style><div>";

fn page(b: &str) -> Response<Body> {
    rs(
        StatusCode::OK,
        "text/html; charset=utf-8",
        format!("{LP}{b}</div>"),
    )
}

const ISSUE_STATE_CTE: &str = r#"
with issue_state as (
    select i.repo,i.num,i.title,i.url,i.author,i.updated,i.labels,
        case
            when j.st='drop' then 'blocked'
            when j.st='done' and p.st='open' then 'pr_open'
            when j.st='done' and p.st='merged' then 'integrated'
            when j.st='done' then 'done'
            when j.id is not null then 'queued'
            when coalesce(i.skip_reason,'')<>'' then 'filtered'
            when s.upd=i.updated then 'reviewed'
            else 'waiting'
        end status,
        case
            when j.id is not null then coalesce(j.why,'')
            when coalesce(i.skip_reason,'')<>'' then i.skip_reason
            when s.upd=i.updated then coalesce(nullif(s.why,''),'Scout já avaliou esta versão; uma nova atualização volta a ser triada.')
            else ''
        end reason,
        coalesce(j.st,'') job_stage,
        coalesce(j.id,0) job_id,
        coalesce(p.url,'') pr_url,
        i.seen_at
    from github_issues i
    left join jobs j on j.id=(select id from jobs where repo=i.repo and num=i.num and kind='fix' order by id desc limit 1)
    left join prs p on p.repo=j.repo and p.num=j.pr
    left join seen s on s.repo=i.repo and s.num=i.num
    where i.is_open=1 and exists(select 1 from rp where full=i.repo and on_=1 and iss=1)
)
"#;

fn try_batch_kv_json(
    db: &crate::db::Db,
    keys: &[String],
) -> rusqlite::Result<std::collections::HashMap<String, Value>> {
    if keys.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    Ok(db
        .try_all(
            "select k,v from kv where k in (select value from json_each(?))",
            pa![json!(keys).to_string()],
        )?
        .into_iter()
        .filter_map(|row| {
            let key = row["k"].as_str()?.to_owned();
            let value = row["v"]
                .as_str()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .unwrap_or(Value::Null);
            Some((key, value))
        })
        .collect())
}

fn try_issue_backlog(a: &Ax) -> rusqlite::Result<(Vec<Value>, Vec<Value>)> {
    let counts = a.db.try_all(
        &format!("{ISSUE_STATE_CTE} select repo,status,count(*) n from issue_state group by repo,status order by repo,status"),
        pa![],
    )?;
    // Index the grouped counters once instead of scanning every repository's
    // counters again for each enabled repository.
    let mut counts_by_repo: std::collections::HashMap<&str, Vec<&Value>> =
        std::collections::HashMap::new();
    for count in &counts {
        if let Some(repo) = count["repo"].as_str() {
            counts_by_repo.entry(repo).or_default().push(count);
        }
    }
    let repos = a.db.try_all(
        "select full,ci from rp where on_=1 and iss=1 order by full",
        pa![],
    )?;
    let scan_keys: Vec<String> = repos
        .iter()
        .filter_map(|row| row["full"].as_str())
        .map(|repo| format!("iscan:{repo}"))
        .collect();
    let scans = try_batch_kv_json(&a.db, &scan_keys)?;
    let mut summary = Vec::with_capacity(repos.len());
    for row in repos {
        let repo = row["full"].as_str().unwrap_or("");
        let scan = scans
            .get(&format!("iscan:{repo}"))
            .cloned()
            .unwrap_or(Value::Null);
        let mut item = json!({
            "repo": repo,
            "intake_ready": !row["ci"].as_str().unwrap_or("").trim().is_empty(),
            "open": 0,
            "waiting": 0,
            "reviewed": 0,
            "filtered": 0,
            "queued": 0,
            "blocked": 0,
            "pr_open": 0,
            "integrated": 0,
            "done": 0,
            "scan": scan,
        });
        for count in counts_by_repo.get(repo).into_iter().flatten() {
            let status = count["status"].as_str().unwrap_or("");
            let n = count["n"].as_i64().unwrap_or(0);
            item["open"] = json!(item["open"].as_i64().unwrap_or(0) + n);
            if item.get(status).is_some() {
                item[status] = json!(n);
            }
        }
        summary.push(item);
    }
    let rows = a.db.try_all(
        &format!("{ISSUE_STATE_CTE} select repo,num,title,url,author,updated,labels,status,reason,job_stage,job_id,pr_url,seen_at from issue_state order by case status when 'waiting' then 0 when 'blocked' then 1 when 'queued' then 2 when 'pr_open' then 3 when 'reviewed' then 4 when 'filtered' then 5 else 6 end, updated asc limit 80"),
        pa![],
    )?;
    Ok((rows, summary))
}

fn try_pr_steward_state(a: &Ax) -> rusqlite::Result<Value> {
    const PREVIEW_LIMIT: usize = 40;
    let mut summaries = Vec::new();
    let mut prs: Vec<(i64, String, Value)> = Vec::with_capacity(PREVIEW_LIMIT);
    let mut total = 0_i64;
    let mut review_requested = 0_i64;
    let mut ci_failed = 0_i64;
    let mut draft = 0_i64;
    let mut overlap = 0_i64;
    let mut blocked = 0_i64;
    let mut final_check = 0_i64;
    let mut states = crate::steward::state_counts(&[]);

    let read_result = (|| -> rusqlite::Result<()> {
        let connection = a.db.0.lock().unwrap();
        let mut statement = connection.prepare(
            "select rp.full,report.v,error.v
             from rp
             left join kv report on report.k='steward:' || rp.full
             left join kv error on error.k='steward:error:' || rp.full
             where rp.on_=1 order by rp.full",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?;

        for row in rows {
            let (repo, raw_report, raw_error) = row?;
            let mut report = match raw_report {
                Some(raw) => serde_json::from_str::<Value>(&raw)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                None => Value::Null,
            };
            let summary = report.get("summary").cloned().unwrap_or(Value::Null);
            let report_prs = report
                .get_mut("prs")
                .and_then(Value::as_array_mut)
                .map(std::mem::take)
                .unwrap_or_default();
            let report_total = summary["total"].as_i64().unwrap_or(report_prs.len() as i64);
            let report_blocked = summary["blocked"].as_i64().unwrap_or(report_total);
            let report_states = if summary["states"].is_object() {
                summary["states"].clone()
            } else {
                crate::steward::state_counts(&report_prs)
            };
            let at = report.get("at").cloned().unwrap_or(Value::Null);
            let error = match raw_error {
                Some(raw) => serde_json::from_str::<Value>(&raw)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                None => Value::Null,
            };

            total += report_total;
            review_requested += summary["review_requested"].as_i64().unwrap_or(0);
            ci_failed += summary["ci_failed"].as_i64().unwrap_or(0);
            draft += summary["draft"].as_i64().unwrap_or(0);
            overlap += summary["overlap"].as_i64().unwrap_or(0);
            blocked += report_blocked;
            final_check += (report_total - report_blocked).max(0);
            for state in crate::steward::STATES {
                states[state] = json!(
                    states[state].as_i64().unwrap_or(0)
                        + report_states[state].as_i64().unwrap_or(0)
                );
            }
            summaries.push(json!({
                "repo": repo,
                "at": at,
                "total": report_total,
                "review_requested": summary["review_requested"],
                "ci_failed": summary["ci_failed"],
                "draft": summary["draft"],
                "overlap": summary["overlap"],
                "blocked": report_blocked,
                "final_check": (report_total - report_blocked).max(0),
                "states": report_states,
                "error": error,
            }));

            for pr in report_prs {
                let priority = pr["priority"].as_i64().unwrap_or(9);
                if prs.len() == PREVIEW_LIMIT
                    && prs.last().is_some_and(|(rank, _, _)| priority >= *rank)
                {
                    continue;
                }
                let index = prs.partition_point(|(rank, _, _)| *rank <= priority);
                if prs.len() == PREVIEW_LIMIT {
                    let _ = prs.pop();
                }
                prs.insert(index, (priority, repo.clone(), pr));
            }
        }
        Ok(())
    })();

    read_result?;

    let prs: Vec<Value> = prs
        .into_iter()
        .map(|(_, repo, pr)| {
            json!({
                "repo": repo,
                "num": pr["number"],
                "title": pr["title"],
                "url": pr["url"],
                "state": pr["state"],
                "priority": pr["priority"],
                "next_action": pr["next_action"],
            })
        })
        .collect();
    Ok(json!({
        "total": total,
        "review_requested": review_requested,
        "ci_failed": ci_failed,
        "draft": draft,
        "overlap": overlap,
        "blocked": blocked,
        "final_check": final_check,
        "states": states,
        "repos": summaries,
        "prs": prs,
    }))
}
const WORK_CLASS_SQL: &str = r#"case
  when kind='hunt' then 'discovered_bug'
  when kind='mergecheck' then 'pr_recheck'
  when kind='review' then 'pr_review'
  when kind='rebase' then 'branch_update'
  when kind='fix' then case when typeof(d)='text' and json_valid(d) then case
    when json_type(d,'$.opt')='true' then 'optimization'
    when json_type(d,'$.feat')='true' then 'feature'
    when num=0 and pr is null and typeof(repo)='text'
      and length(trim(repo,char(9)||char(10)||char(11)||char(12)||char(13)||char(32)||char(133)||char(160)||char(5760)||char(8192)||char(8193)||char(8194)||char(8195)||char(8196)||char(8197)||char(8198)||char(8199)||char(8200)||char(8201)||char(8202)||char(8232)||char(8233)||char(8239)||char(8287)||char(12288)))>0
      and json_type(d)='object'
      and json_type(d,'$.title')='text'
      and length(trim(json_extract(d,'$.title'),char(9)||char(10)||char(11)||char(12)||char(13)||char(32)||char(133)||char(160)||char(5760)||char(8192)||char(8193)||char(8194)||char(8195)||char(8196)||char(8197)||char(8198)||char(8199)||char(8200)||char(8201)||char(8202)||char(8232)||char(8233)||char(8239)||char(8287)||char(12288)))>0
      and json_type(d,'$.body')='text'
      and length(trim(json_extract(d,'$.body'),char(9)||char(10)||char(11)||char(12)||char(13)||char(32)||char(133)||char(160)||char(5760)||char(8192)||char(8193)||char(8194)||char(8195)||char(8196)||char(8197)||char(8198)||char(8199)||char(8200)||char(8201)||char(8202)||char(8232)||char(8233)||char(8239)||char(8287)||char(12288)))>0
      and json_type(d,'$.hunt') is null
      and json_type(d,'$.ext')='object'
      and json_type(d,'$.ext.src')='text'
      and length(trim(json_extract(d,'$.ext.src'),char(9)||char(10)||char(11)||char(12)||char(13)||char(32)||char(133)||char(160)||char(5760)||char(8192)||char(8193)||char(8194)||char(8195)||char(8196)||char(8197)||char(8198)||char(8199)||char(8200)||char(8201)||char(8202)||char(8232)||char(8233)||char(8239)||char(8287)||char(12288)))>0
      and ((json_type(d,'$.after') is null and json_type(d,'$.source_comments') is null)
        or (json_type(d,'$.after')='integer'
          and typeof(json_extract(d,'$.after'))='integer'
          and json_extract(d,'$.after')>0
          and json_type(d,'$.source_comments')='array'
          and json_array_length(d,'$.source_comments')>0
          and json_extract(d,'$.ext.src')='merged PR ' || repo || ' comments'
          and not exists(select 1 from json_each(d,'$.source_comments')
            where type<>'text'
              or length(trim(value,char(9)||char(10)||char(11)||char(12)||char(13)||char(32)||char(133)||char(160)||char(5760)||char(8192)||char(8193)||char(8194)||char(8195)||char(8196)||char(8197)||char(8198)||char(8199)||char(8200)||char(8201)||char(8202)||char(8232)||char(8233)||char(8239)||char(8287)||char(12288)))=0
              or length(cast(value as blob))>128))) then 'reported_bug'
    when num=0 and pr is null and typeof(repo)='text'
      and length(trim(repo,char(9)||char(10)||char(11)||char(12)||char(13)||char(32)||char(133)||char(160)||char(5760)||char(8192)||char(8193)||char(8194)||char(8195)||char(8196)||char(8197)||char(8198)||char(8199)||char(8200)||char(8201)||char(8202)||char(8232)||char(8233)||char(8239)||char(8287)||char(12288)))>0
      and json_type(d)='object'
      and json_type(d,'$.title')='text'
      and length(trim(json_extract(d,'$.title'),char(9)||char(10)||char(11)||char(12)||char(13)||char(32)||char(133)||char(160)||char(5760)||char(8192)||char(8193)||char(8194)||char(8195)||char(8196)||char(8197)||char(8198)||char(8199)||char(8200)||char(8201)||char(8202)||char(8232)||char(8233)||char(8239)||char(8287)||char(12288)))>0
      and json_type(d,'$.body')='text'
      and length(trim(json_extract(d,'$.body'),char(9)||char(10)||char(11)||char(12)||char(13)||char(32)||char(133)||char(160)||char(5760)||char(8192)||char(8193)||char(8194)||char(8195)||char(8196)||char(8197)||char(8198)||char(8199)||char(8200)||char(8201)||char(8202)||char(8232)||char(8233)||char(8239)||char(8287)||char(12288)))>0
      and json_type(d,'$.hunt') is null and json_type(d,'$.ext') is null
      and json_type(d,'$.after')='integer'
      and typeof(json_extract(d,'$.after'))='integer'
      and json_extract(d,'$.after')>0
      and json_type(d,'$.source_comments')='array'
      and json_array_length(d,'$.source_comments')>0
      and not exists(select 1 from json_each(d,'$.source_comments')
        where type<>'text'
          or length(trim(value,char(9)||char(10)||char(11)||char(12)||char(13)||char(32)||char(133)||char(160)||char(5760)||char(8192)||char(8193)||char(8194)||char(8195)||char(8196)||char(8197)||char(8198)||char(8199)||char(8200)||char(8201)||char(8202)||char(8232)||char(8233)||char(8239)||char(8287)||char(12288)))=0
          or length(cast(value as blob))>128)
      then 'reported_bug'
    when num=0 then 'discovered_bug'
    else 'issue_bug' end
    when num=0 then 'discovered_bug'
    else 'issue_bug' end
  else 'other' end"#;

// One read supplies queue and cadence observations for every candidate repo.
// Capacity remains a live per-repository policy check in the existing admission path.
#[derive(Debug)]
struct IdleIntakeObservation {
    queued: i64,
    recent_fix_jobs: i64,
    recent_nonterminal_fix_jobs: i64,
    last_scan: Option<String>,
    last_attempt: Option<String>,
}

fn idle_intake_observations(
    a: &Ax,
    repos: &[String],
    scout: bool,
    at: i64,
) -> rusqlite::Result<std::collections::HashMap<String, IdleIntakeObservation>> {
    if repos.iter().any(|repo| repo.trim().is_empty())
        || repos.iter().collect::<std::collections::HashSet<_>>().len() != repos.len()
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let encoded = serde_json::to_string(repos).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let scout_sql = r#"
        with input(repo) as (
            select distinct value from json_each(?1) where type='text'
        )
        select input.repo,
               coalesce(sum(case when j.st in ('vet','ready') then 1 else 0 end),0) queued,
               coalesce(sum(case when j.num>0 and j.t0>?2 then 1 else 0 end),0) recent_fix_jobs,
               coalesce(sum(case when j.num>0 and j.t0>?2
                                      and j.st not in ('drop','vet') then 1 else 0 end),0)
                   recent_nonterminal_fix_jobs,
               (select v from kv where k='sc:' || input.repo) last_scan,
               (select v from kv where k='sc_attempt:' || input.repo) last_attempt
          from input
          left join jobs j on j.repo=input.repo and j.kind='fix'
         group by input.repo
    "#;
    let hunter_sql = r#"
        with input(repo) as (
            select distinct value from json_each(?1) where type='text'
        )
        select input.repo,
               coalesce(sum(case when j.st in ('vet','ready') then 1 else 0 end),0) queued,
               0 recent_fix_jobs,
               0 recent_nonterminal_fix_jobs,
               null last_scan,
               null last_attempt
          from input
          left join jobs j on j.repo=input.repo and j.kind='fix'
         group by input.repo
    "#;
    let rows = if scout {
        a.db.try_all(scout_sql, pa![encoded, at.saturating_sub(14 * 86_400_000)])?
    } else {
        a.db.try_all(hunter_sql, pa![encoded])?
    };
    let mut observations = std::collections::HashMap::with_capacity(repos.len());
    for row in rows {
        let repo = row["repo"]
            .as_str()
            .filter(|repo| !repo.trim().is_empty())
            .ok_or(rusqlite::Error::InvalidQuery)?
            .to_string();
        let count = |key: &str| {
            row[key]
                .as_i64()
                .filter(|count| *count >= 0)
                .ok_or(rusqlite::Error::InvalidQuery)
        };
        let raw_marker = |key: &str| match &row[key] {
            Value::Null => Ok(None),
            Value::String(raw) => Ok(Some(raw.clone())),
            _ => Err(rusqlite::Error::InvalidQuery),
        };
        let observation = IdleIntakeObservation {
            queued: count("queued")?,
            recent_fix_jobs: count("recent_fix_jobs")?,
            recent_nonterminal_fix_jobs: count("recent_nonterminal_fix_jobs")?,
            last_scan: raw_marker("last_scan")?,
            last_attempt: raw_marker("last_attempt")?,
        };
        if observations.insert(repo, observation).is_some() {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    if observations.len() != repos.len() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(observations)
}

fn idle_intake_marker(raw: Option<&str>) -> rusqlite::Result<Option<Value>> {
    raw.map(|value| serde_json::from_str(value).map_err(|_| rusqlite::Error::InvalidQuery))
        .transpose()
}

fn setup_blocked_hosts_from_rows(
    host_rows: &[Value],
    active: &std::collections::HashSet<String>,
    uncertain: &std::collections::HashSet<String>,
) -> std::collections::HashSet<String> {
    host_rows
        .iter()
        .filter_map(|row| {
            let id = row["id"].as_str()?;
            let database_pending = row["setup_pending"].as_i64().unwrap_or(1) != 0;
            (database_pending || active.contains(id) || uncertain.contains(id))
                .then(|| id.to_owned())
        })
        .collect()
}

#[cfg(test)]
fn capture_setup_blocked_hosts(
    a: &Ax,
    hosts: &[crate::sh::Ho],
) -> rusqlite::Result<std::collections::HashSet<String>> {
    let rows = a.db.try_all(
        "select hs.id,
                exists(select 1 from kv where k='host_setup:' || hs.id) setup_pending
         from hs",
        pa![],
    )?;
    let active = a.host_setup.lock().unwrap().clone();
    let uncertain = a.host_setup_uncertain.lock().unwrap().clone();
    let known: std::collections::HashSet<&str> =
        hosts.iter().map(|host| host.id.as_str()).collect();
    Ok(setup_blocked_hosts_from_rows(&rows, &active, &uncertain)
        .into_iter()
        .filter(|id| known.contains(id.as_str()))
        .collect())
}

// Explain a lack of new intake even when there are no ready jobs. This is
// an observation, never permission to start a provider or clear a CI hold.
#[cfg(test)]
fn idle_intake_reason(
    a: &Ax,
    scout: bool,
    blocked_hunts: &std::collections::HashSet<&str>,
) -> rusqlite::Result<&'static str> {
    let host_inventory = crate::sh::try_hosts(a)?;
    idle_intake_reason_with_host_snapshot(a, scout, blocked_hunts, &host_inventory)
}

#[cfg(test)]
fn idle_intake_reason_with_host_snapshot(
    a: &Ax,
    scout: bool,
    blocked_hunts: &std::collections::HashSet<&str>,
    host_inventory: &[crate::sh::Ho],
) -> rusqlite::Result<&'static str> {
    let telemetry_snapshot = {
        let live = a.lv.lock().unwrap();
        json!(live.hst)
    };
    let (_, capacity_snapshot) = crate::resources::status_with_hosts_and_capacity_snapshot(
        a,
        host_inventory,
        &telemetry_snapshot,
    );
    let setup_blocked_hosts = capture_setup_blocked_hosts(a, host_inventory)?;
    idle_intake_reason_with_capacity_snapshot(
        a,
        scout,
        blocked_hunts,
        host_inventory,
        &capacity_snapshot,
        &setup_blocked_hosts,
    )
}

fn idle_intake_reason_with_capacity_snapshot(
    a: &Ax,
    scout: bool,
    blocked_hunts: &std::collections::HashSet<&str>,
    host_inventory: &[crate::sh::Ho],
    capacity_snapshot: &crate::resources::HostCapacitySnapshot,
    setup_blocked_hosts: &std::collections::HashSet<String>,
) -> rusqlite::Result<&'static str> {
    let sql = if scout {
        "select full from rp where on_=1 and iss=1 and trim(ci)<>''"
    } else {
        "select full from rp where on_=1 and hunt=1 and trim(ci)<>''"
    };
    let repos = a.db.try_all(sql, pa![])?;
    if repos.is_empty() {
        return Ok("Nenhum repositório ativo com entrada e CI configurados");
    }
    let repo_names = repos
        .iter()
        .map(|row| {
            row["full"]
                .as_str()
                .filter(|repo| !repo.trim().is_empty())
                .map(str::to_owned)
                .ok_or(rusqlite::Error::InvalidQuery)
        })
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let at = now();
    let observations = idle_intake_observations(a, &repo_names, scout, at)?;
    let mut no_capacity = 0;
    let mut full = 0;
    let mut cooling = 0;
    let mut breaker = 0;
    for repo in &repo_names {
        let capacity = crate::pipe::fix_queue_capacity_with_capacity_snapshot(
            a,
            repo,
            4,
            host_inventory,
            capacity_snapshot,
            setup_blocked_hosts,
        )?;
        if capacity == 0 {
            no_capacity += 1;
            continue;
        }
        let observation = observations
            .get(repo)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        if capacity.saturating_sub(observation.queued).max(0) == 0 {
            full += 1;
            continue;
        }
        if scout {
            let interval = crate::wk::scout_interval_from_counts(
                observation.recent_fix_jobs,
                observation.recent_nonterminal_fix_jobs,
            );
            let last = idle_intake_marker(observation.last_scan.as_deref())?;
            if crate::wk::scout_cooling(interval, last.as_ref(), at)
                .map_err(|_| rusqlite::Error::InvalidQuery)?
            {
                cooling += 1;
                continue;
            }
            let attempt = idle_intake_marker(observation.last_attempt.as_deref())?;
            if crate::wk::scout_cooling(crate::wk::SCOUT_ATTEMPT_INTERVAL, attempt.as_ref(), at)
                .map_err(|_| rusqlite::Error::InvalidQuery)?
            {
                cooling += 1;
                continue;
            }
        } else if blocked_hunts.contains(repo.as_str()) {
            breaker += 1;
            continue;
        }
        return Ok("Sem tarefa atribuída; entrada de trabalho disponível para avaliação");
    }
    if no_capacity == repos.len() {
        Ok("Entrada bloqueada: CI ou capacidade dos hosts")
    } else if full == repos.len() {
        Ok("Entrada em espera: fila de correções cheia")
    } else if cooling == repos.len() {
        Ok("Scout em espera pelo intervalo de retentativa")
    } else if breaker == repos.len() {
        Ok("Hunter em espera por recuperação das pesquisas")
    } else {
        Ok("Entrada com bloqueios distintos; consultar diagnóstico dos repositórios")
    }
}

#[cfg(test)]
#[test]
fn idle_intake_batches_queue_and_scout_history_reads() {
    let db = crate::db::Db::mem();
    let at = now();
    db.run(
        "insert into rp(full,ci,on_,iss) values('o/batch','true',1,1),('o/empty','true',1,1)",
        pa![],
    );
    for num in 1..=30 {
        db.run(
            "insert into jobs(repo,num,kind,st,t0,t1) values('o/batch',?,'fix','drop',?,?)",
            pa![num, at - 1_000, at - 1_000],
        );
    }
    db.run(
        "insert into jobs(repo,num,kind,st,t0,t1) values
         ('o/batch',31,'fix','ready',?,?),('o/batch',32,'fix','vet',?,?)",
        pa![at - 1_000, at - 1_000, at - 1_000, at - 1_000],
    );
    db.ks("sc:o/batch", &json!(at - 2_000));
    db.ks("sc_attempt:o/batch", &json!(at - 1_000));

    let app = std::sync::Arc::new(crate::app::App::new(
        db,
        std::env::temp_dir(),
        1,
        "x".into(),
    ));
    let repos = vec!["o/batch".to_string(), "o/empty".to_string()];
    let observations = idle_intake_observations(&app, &repos, true, at).unwrap();
    let batch = observations.get("o/batch").unwrap();
    assert_eq!(batch.queued, 2);
    assert_eq!(batch.recent_fix_jobs, 32);
    assert_eq!(batch.recent_nonterminal_fix_jobs, 1);
    let last_scan = json!(at - 2_000).to_string();
    let last_attempt = json!(at - 1_000).to_string();
    assert_eq!(batch.last_scan.as_deref(), Some(last_scan.as_str()));
    assert_eq!(batch.last_attempt.as_deref(), Some(last_attempt.as_str()));
    let empty = observations.get("o/empty").unwrap();
    assert_eq!(empty.queued, 0);
    let hunter_observations = idle_intake_observations(&app, &repos, false, at).unwrap();
    assert_eq!(hunter_observations["o/batch"].queued, 2);
    assert!(hunter_observations["o/batch"].last_scan.is_none());
    assert!(hunter_observations["o/batch"].last_attempt.is_none());
    assert_eq!(
        crate::wk::scout_interval_from_counts(
            batch.recent_fix_jobs,
            batch.recent_nonterminal_fix_jobs
        ),
        crate::wk::try_ivl(&app, "o/batch").unwrap()
    );
    assert_eq!(
        batch.queued,
        crate::pipe::qn(&app, "o/batch", crate::pipe::FixQueueScope::VetOrReady).unwrap()
    );
}

#[cfg(test)]
#[test]
fn idle_intake_reports_scout_attempt_cooldown() {
    let db = crate::db::Db::mem();
    db.run("insert into hs(id,ln,dk,on_) values('local',1,0,1)", pa![]);
    db.run(
        "insert into rp(full,ci,on_,iss) values('o/attempt-cooldown','true',1,1)",
        pa![],
    );
    let a = std::sync::Arc::new(crate::app::App::new(
        db,
        std::env::temp_dir().join(format!("apollo-idle-attempt-{}", now())),
        1,
        "x".into(),
    ));
    let blocked_hunts = std::collections::HashSet::new();
    a.db.ks(
        "sc_attempt:o/attempt-cooldown",
        &json!(now().saturating_sub(1_000)),
    );
    assert_eq!(
        idle_intake_reason(&a, true, &blocked_hunts).unwrap(),
        "Scout em espera pelo intervalo de retentativa"
    );

    a.db.ks(
        "sc_attempt:o/attempt-cooldown",
        &json!(now().saturating_sub(crate::wk::SCOUT_ATTEMPT_INTERVAL + 1)),
    );
    assert_eq!(
        idle_intake_reason(&a, true, &blocked_hunts).unwrap(),
        "Sem tarefa atribuída; entrada de trabalho disponível para avaliação"
    );

    a.db.ks("sc_attempt:o/attempt-cooldown", &json!("invalid"));
    assert!(idle_intake_reason(&a, true, &blocked_hunts).is_err());
}

#[cfg(test)]
#[test]
fn idle_hunter_intake_reuses_the_state_health_snapshot() {
    let db = crate::db::Db::mem();
    db.run("insert into hs(id,ln,dk,on_) values('local',1,0,1)", pa![]);
    db.run(
        "insert into rp(full,ci,on_,hunt) values('o/idle-snapshot','true',1,1)",
        pa![],
    );
    let dir = std::env::temp_dir().join(format!("apollo-idle-snapshot-{}", now()));
    let a = std::sync::Arc::new(crate::app::App::new(db, dir, 1, "x".into()));
    let until = now().saturating_add(60_000);
    a.db.ks(
        "hunt-fail:o/idle-snapshot",
        &json!({"failures":3,"until":until,"stage":"fixture","exit_code":17}),
    );

    let snapshot = crate::hunt_health::blocked_repos(&a);
    let blocked_hunts: std::collections::HashSet<&str> = snapshot
        .iter()
        .filter_map(|row| row["repo"].as_str())
        .collect();
    assert!(blocked_hunts.contains("o/idle-snapshot"));

    // The full response already observed this hold. Reusing the snapshot keeps
    // both diagnostics consistent and avoids a second health query.
    a.db.kd("hunt-fail:o/idle-snapshot");
    assert_eq!(
        idle_intake_reason(&a, false, &blocked_hunts).unwrap(),
        "Hunter em espera por recuperação das pesquisas"
    );
    let no_blocked_hunts = std::collections::HashSet::new();
    assert_eq!(
        idle_intake_reason(&a, false, &no_blocked_hunts).unwrap(),
        "Sem tarefa atribuída; entrada de trabalho disponível para avaliação"
    );
}

#[cfg(test)]
#[test]
fn idle_intake_diagnostic_reuses_captured_host_snapshot() {
    let db = crate::db::Db::mem();
    db.run("insert into hs(id,ln,dk,on_) values('local',1,0,1)", pa![]);
    db.run(
        "insert into rp(full,ci,on_,iss) values('o/host-snapshot','true',1,1)",
        pa![],
    );
    let a = std::sync::Arc::new(crate::app::App::new(
        db,
        std::env::temp_dir(),
        1,
        "x".into(),
    ));
    let host_inventory = crate::sh::try_hosts(&a).unwrap();
    a.db.ks("set", &json!({"resource_profile":"performance"}));
    a.lv.lock().unwrap().hst.insert(
        "local".into(),
        json!({"t":now(),"cpu":8,"load":0,"mem":[16000,8000],"temp":60}),
    );
    let telemetry_snapshot = json!(a.lv.lock().unwrap().hst);
    let (_, capacity_snapshot) = crate::resources::status_with_hosts_and_capacity_snapshot(
        &a,
        &host_inventory,
        &telemetry_snapshot,
    );
    let blocked_hunts = std::collections::HashSet::new();
    let setup_blocked_hosts = std::collections::HashSet::new();
    a.db.ks("host_setup:local", &json!(true));

    assert_eq!(
        idle_intake_reason_with_capacity_snapshot(
            &a,
            true,
            &blocked_hunts,
            &host_inventory,
            &capacity_snapshot,
            &setup_blocked_hosts,
        )
        .unwrap(),
        "Sem tarefa atribuída; entrada de trabalho disponível para avaliação"
    );
    assert_eq!(
        idle_intake_reason(&a, true, &blocked_hunts).unwrap(),
        "Entrada bloqueada: CI ou capacidade dos hosts"
    );
    a.db.kd("host_setup:local");
    a.db.run("update hs set on_=0 where id='local'", pa![]);
    a.lv.lock().unwrap().hst.get_mut("local").unwrap()["temp"] = json!(96);
    assert_eq!(
        idle_intake_reason_with_capacity_snapshot(
            &a,
            true,
            &blocked_hunts,
            &host_inventory,
            &capacity_snapshot,
            &setup_blocked_hosts,
        )
        .unwrap(),
        "Sem tarefa atribuída; entrada de trabalho disponível para avaliação"
    );
}

#[cfg(test)]
#[test]
fn idle_intake_reports_ci_holds_even_with_empty_queue() {
    let db = crate::db::Db::mem();
    db.run("insert into hs(id,ln,dk,on_) values('local',1,0,1)", pa![]);
    db.run(
        "insert into rp(full,ci,on_,iss,hunt) values('o/r','true',1,1,1)",
        pa![],
    );
    let a = std::sync::Arc::new(crate::app::App::new(
        db,
        std::env::temp_dir(),
        1,
        "x".into(),
    ));
    a.db.ks("cired:o/r", &json!({"sha":"a".repeat(40)}));
    let blocked_hunts = std::collections::HashSet::new();
    for scout in [true, false] {
        assert_eq!(
            idle_intake_reason(&a, scout, &blocked_hunts).unwrap(),
            "Entrada bloqueada: CI ou capacidade dos hosts"
        );
    }
    assert_eq!(a.db.n("select count(*) from jobs", pa![]), 0);
    a.db.kd("cired:o/r");
    assert_eq!(
        idle_intake_reason(&a, true, &blocked_hunts).unwrap(),
        "Sem tarefa atribuída; entrada de trabalho disponível para avaliação"
    );
    a.db.run("update rp set iss=0", pa![]);
    assert_eq!(
        idle_intake_reason(&a, true, &blocked_hunts).unwrap(),
        "Nenhum repositório ativo com entrada e CI configurados"
    );
}

// The queue snapshot is diagnostic only. Report a common reason only when it
// applies to every unassigned job, and distinguish missing observations.
fn idle_queue_reason(summary: Option<&Value>) -> &'static str {
    let Some(summary) = summary else {
        return "Diagnóstico da fila indisponível";
    };
    let Some(total) = summary["unassigned_total"].as_u64() else {
        return "Diagnóstico da fila indisponível";
    };
    if total == 0 {
        return "Sem trabalho pendente de admissão";
    }
    if summary["eligible_total"].as_u64().unwrap_or(0) > 0 {
        return "Fila com candidatos; a aguardar verificações de admissão";
    }
    for (key, message) in [
        ("retry_cooldown", "Fila bloqueada: prazo de retentativa"),
        (
            "dependencies_pending",
            "Fila bloqueada: dependências pendentes",
        ),
        ("repository_quota", "Fila bloqueada: limites de PRs"),
        (
            "repository_quota_unavailable",
            "Fila bloqueada: quotas indisponíveis",
        ),
        (
            "ci_or_host_capacity",
            "Fila bloqueada: CI ou capacidade dos hosts",
        ),
        (
            "repository_disabled",
            "Fila bloqueada: repositórios desativados",
        ),
        (
            "repository_without_ci",
            "Fila bloqueada: CI não configurado",
        ),
        ("budget", "Fila bloqueada: orçamento"),
        ("hunter_quota", "Fila bloqueada: quota do Hunter"),
        ("paused", "Fila em pausa"),
        ("draining", "A terminar trabalhos antes da atualização"),
    ] {
        if summary["blocked_counts"][key].as_u64() == Some(total) {
            return message;
        }
    }
    "Fila com bloqueios distintos; consultar diagnóstico da fila"
}

#[cfg(test)]
#[test]
fn idle_queue_reason_distinguishes_common_mixed_and_unknown_blocks() {
    assert_eq!(idle_queue_reason(None), "Diagnóstico da fila indisponível");
    let summary =
        json!({"unassigned_total":2,"eligible_total":0,"blocked_counts":{"repository_quota":2}});
    assert_eq!(
        idle_queue_reason(Some(&summary)),
        "Fila bloqueada: limites de PRs"
    );
    let mixed = json!({"unassigned_total":2,"eligible_total":0,"blocked_counts":{"repository_quota":1,"retry_cooldown":1}});
    assert_eq!(
        idle_queue_reason(Some(&mixed)),
        "Fila com bloqueios distintos; consultar diagnóstico da fila"
    );
    let ready =
        json!({"unassigned_total":2,"eligible_total":1,"blocked_counts":{"repository_quota":1}});
    assert_eq!(
        idle_queue_reason(Some(&ready)),
        "Fila com candidatos; a aguardar verificações de admissão"
    );
}

// Deduplicate completed fix jobs by PR before checking target metadata.
// Compute the three delivery counters against one SQLite snapshot. Keep the
// independent per-counter reads for query errors. Invalid target metadata
// is excluded per PR, without erasing confirmed merges.
fn try_delivery_counts(db: &crate::db::Db) -> rusqlite::Result<Value> {
    let mut rows = db.try_all(
        "with linked as (select distinct repo,pr from jobs where kind='fix' and st='done')
         select count(case when j.pr>0 then 1 end) published_fixes,
         count(case when p.st='open' then 1 end) open_fixes,
         count(case when p.st='merged' and typeof(p.d)='text' and json_valid(p.d) then case
           when json_type(p.d)='object' and json_type(p.d,'$.base')='text' and json_type(p.d,'$.default_branch')='text' and trim(json_extract(p.d,'$.base'))<>'' and trim(json_extract(p.d,'$.default_branch'))<>'' and (select count(*) from json_each(p.d) where key='base')=1 and (select count(*) from json_each(p.d) where key='default_branch')=1 and json_extract(p.d,'$.base')=json_extract(p.d,'$.default_branch')
           then 1 end end) merged_fixes
         from linked j join prs p on p.repo=j.repo and p.num=j.pr",
        pa![],
    )?;
    if rows.len() != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(rows.remove(0))
}

#[cfg(test)]
fn delivery_counts(db: &crate::db::Db) -> Value {
    try_delivery_counts(db).expect("delivery fixtures read successfully")
}

fn try_state(a: &Ax) -> rusqlite::Result<Value> {
    let d = crate::db::day();
    let mut tk = json!({});
    for t in
        a.db.try_all("select w, tin+tout n from tok where day=?", pa![d.clone()])?
    {
        tk[t["w"].as_str().unwrap_or("")] = t["n"].clone();
    }
    let (w, fl, ln, cil) = {
        let l = a.lv.lock().unwrap();
        (
            json!(l.w),
            json!(l
                .fl
                .iter()
                .filter(|f| now() - f.t < 8000)
                .collect::<Vec<_>>()),
            json!(l
                .ln
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect::<std::collections::HashMap<_, _>>()),
            json!(l
                .cil
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect::<std::collections::HashMap<_, _>>()),
        )
    };
    let mut cs = json!({});
    for t in a.db.try_all("select w, sum(case when sub=0 then usd end) a, sum(case when sub=1 then usd end) v from cost where day=? group by w", pa![d.clone()])? {
        cs[t["w"].as_str().unwrap_or("")] = json!([t["a"], t["v"]]);
    }
    let mut wv = w;
    for x in WS {
        wv[*x]["tk"] = tk[*x].clone();
        wv[*x]["cs"] = cs[*x].clone();
        if wv[*x]["md"].as_str().map(|s| s.is_empty()).unwrap_or(true)
            && *x != "ci"
            && *x != "submit"
        {
            wv[*x]["md"] = json!(a.md(x));
        }
    }
    // A queued submission is not running merely because its state is 'submit'.
    // Snapshot IDs before DB reads to avoid reversing the lock order.
    let admitted_ids: Vec<i64> = a.lk.lock().unwrap().iter().copied().collect();
    let active_submits: Vec<i64> =
        a.db.try_all(
            "select id from jobs where st='submit' and id in (select value from json_each(?))",
            pa![json!(admitted_ids).to_string()],
        )?
        .into_iter()
        .filter_map(|job| job["id"].as_i64())
        .collect();
    for x in a.db.try_all("select st, count(*) n, max(id) j from jobs where st in ('hunt','repro','fix','ci','review','gate','submit') group by st", pa![])? {
        let w = match x["st"].as_str().unwrap_or("") {
            "hunt" => "hunter",
            "fix" => "fixer",
            "review" => "reviewer",
            "gate" => "submit",
            s => s,
        };
        let is_submit = x["st"] == "submit";
        let count = if is_submit {
            active_submits.len() as i64
        } else {
            x["n"].as_i64().unwrap_or(0)
        };
        if wv[w].is_object() && count > 0 {
            wv[w]["n"] = json!(wv[w]["n"].as_i64().unwrap_or(0) + count);
            if wv[w]["st"] != "work" {
                wv[w]["st"] = json!("work");
                wv[w]["job"] = if is_submit {
                    json!(active_submits.iter().max())
                } else {
                    x["j"].clone()
                };
            }
        }
    }
    // Distinguish an available agent from one that is deliberately paused,
    // waiting for admission or blocked by an environment failure.
    // Count directly in SQLite instead of materializing a JSON object for
    // every queued row. Use the same admission snapshot as active_submits;
    // json_each binds the integer IDs without an unbounded placeholder list.
    let waiting = a.db.try_n(
        "select count(*) from jobs where st in ('ready','submit')
         and id not in (select value from json_each(?))",
        pa![json!(admitted_ids).to_string()],
    )?;
    let blocked_hunts = crate::hunt_health::try_blocked_repos(a)?;
    let blocked_hunt_repos: std::collections::HashSet<&str> = blocked_hunts
        .iter()
        .filter_map(|row| row["repo"].as_str())
        .collect();
    // Diagnostics: a host may be ready or still running `ensure`; a repository
    // may have hunting or issue intake switched off. These were previously
    // invisible, leaving the office looking idle for no stated reason.
    let (host_rows, host_ens, host_ing, host_setup, host_setup_uncertain, hst, o) = {
        let _transition = a.update_transition.lock().unwrap();
        let host_rows = a.db.try_all(
            "select hs.*,
                    exists(select 1 from kv where k='host_setup:' || hs.id) setup_pending,
                    exists(select 1 from kv where k='up:' || hs.id and v='true') ready
             from hs order by id='local' desc, id",
            pa![],
        )?;
        let host_ens = a.host_ens.lock().unwrap().clone();
        let host_ing = a.host_ing.lock().unwrap().clone();
        let host_setup = a.host_setup.lock().unwrap().clone();
        let host_setup_uncertain = a.host_setup_uncertain.lock().unwrap().clone();
        let (hst, o) = {
            let live = a.lv.lock().unwrap();
            (json!(live.hst), json!(live.o))
        };
        (
            host_rows,
            host_ens,
            host_ing,
            host_setup,
            host_setup_uncertain,
            hst,
            o,
        )
    };
    let paused = o["man"] == true || o["pause"].as_str().is_some_and(|reason| !reason.is_empty());
    let host_inventory: Vec<crate::sh::Ho> = host_rows.iter().map(crate::sh::Ho::of).collect();
    let setup_blocked_hosts =
        setup_blocked_hosts_from_rows(&host_rows, &host_setup, &host_setup_uncertain);
    let (ens_ids, ing_ids) = crate::pipe::ensure_state(&host_inventory, &host_ens, &host_ing);
    let hs: Vec<Value> = host_rows
        .iter()
        .map(|host| json!({"id":host["id"],"ln":host["ln"],"dk":host["dk"],"on_":host["on_"]}))
        .collect();
    let hosts_diag: Vec<Value> = host_rows
        .iter()
        .map(|h| {
            let id = h["id"].as_str().unwrap_or("").to_string();
            let setup_uncertain = host_setup_uncertain.contains(&id);
            let setup_active = host_setup.contains(&id) && !setup_uncertain;
            let setup_pending =
                !setup_active && !setup_uncertain && h["setup_pending"].as_i64().unwrap_or(1) != 0;
            let up = h["ready"].as_i64().unwrap_or(0) == 1 || ens_ids.contains(&id);
            json!({
                "id": id,
                "dk": h["dk"].as_i64().unwrap_or(0) == 1,
                "on": h["on_"].as_i64().unwrap_or(0) == 1,
                "up": up,
                "preparing": setup_active || ing_ids.contains(&id),
                "setup_pending": setup_pending,
                "setup_uncertain": setup_uncertain,
            })
        })
        .collect();
    let hunt_off: Vec<Value> = a.db.try_all(
        "select full from rp where on_=1 and (hunt=0 or ci='')",
        pa![],
    )?;
    let iss_off: Vec<Value> =
        a.db.try_all("select full from rp where on_=1 and iss=0", pa![])?;
    let hunt_enabled = a.db.try_n(
        "select count(*) from rp where on_=1 and hunt=1 and ci<>''",
        pa![],
    )?;
    let preparing_hosts: Vec<&str> = hosts_diag
        .iter()
        .filter(|h| h["on"] == true && h["preparing"] == true)
        .filter_map(|h| h["id"].as_str())
        .collect();
    let (resources, host_capacity_snapshot) =
        crate::resources::status_with_hosts_and_capacity_snapshot(a, &host_inventory, &hst);
    let enabled_hosts = hosts_diag.iter().filter(|h| h["on"] == true).count();
    let all_preparing = enabled_hosts > 0 && preparing_hosts.len() == enabled_hosts;
    let all_offline = enabled_hosts > 0
        && hosts_diag
            .iter()
            .filter(|h| h["on"] == true)
            .all(|h| h["id"].as_str().is_some_and(|id| !a.net(id)));
    let no_capacity = resources["hosts"]
        .as_array()
        .is_some_and(|hosts| !hosts.is_empty() && hosts.iter().all(|h| h["effective_lanes"] == 0));
    let queue_summary = if waiting > 0 && !paused {
        Some(crate::pipe::queue_summary(a)?)
    } else {
        None
    };
    for role in WS {
        let idle = wv[*role]["st"] != "work";
        let reason = if !idle {
            ""
        } else if wv[*role]["hold"] == true {
            "Agente pausado"
        } else if paused {
            "Escritório em pausa"
        } else if matches!(
            *role,
            "hunter" | "repro" | "fixer" | "ci" | "reviewer" | "submit"
        ) && all_preparing
        {
            "A preparar o ambiente de build; a aguardar que a máquina fique pronta"
        } else if matches!(
            *role,
            "hunter" | "repro" | "fixer" | "ci" | "reviewer" | "submit"
        ) && all_offline
        {
            "Todos os hosts ativos estão offline"
        } else if matches!(
            *role,
            "hunter" | "repro" | "fixer" | "ci" | "reviewer" | "submit"
        ) && no_capacity
        {
            "Sem capacidade efetiva para novos trabalhos; consultar recursos"
        } else if *role == "hunter" && hunt_enabled == 0 {
            "Caça desligada: nenhum repositório com caça ativa"
        } else if wv[*role]["st"] == "sleep" {
            "Em espera; consultar o último evento do agente"
        } else if *role == "hunter" && !blocked_hunts.is_empty() {
            "Existem pesquisas suspensas por falhas de preparação"
        } else if *role == "hunter" && crate::routing::enabled(a) {
            "Hunter suspenso pela política de routing"
        } else if *role == "hunter" && a.hunter_quota_blocked() {
            "Hunter em espera pela quota do fornecedor"
        } else if waiting > 0
            && matches!(
                *role,
                "hunter" | "repro" | "fixer" | "ci" | "reviewer" | "submit"
            )
        {
            idle_queue_reason(queue_summary.as_ref())
        } else if *role == "scout" || *role == "hunter" {
            idle_intake_reason_with_capacity_snapshot(
                a,
                *role == "scout",
                &blocked_hunt_repos,
                &host_inventory,
                &host_capacity_snapshot,
                &setup_blocked_hosts,
            )
            .unwrap_or("Diagnóstico da entrada indisponível")
        } else {
            "Sem tarefa atribuída"
        };
        wv[*role]["idle_reason"] = json!(reason);
    }
    let lm = a.db.try_kg("lm")?.unwrap_or(Value::Null);
    let q = a.db.try_all(&format!("select id,repo,num,kind,title,url,st,why,pr,t0,t1,{WORK_CLASS_SQL} work_class,json_extract(d,'$.h') h,json_extract(d,'$.staged_red.stage') red_stage,json_extract(d,'$.staged_red.test_commit') red_commit,json_extract(d,'$.staged_green.commit') green_commit from jobs where st not in ('done','drop') order by st in ('hunt','repro','fix','ci','review','gate','submit') desc, st='approve' desc, st='vet', id limit 60"), pa![])?;
    let dn = a.db.try_all(&format!("select id,repo,num,kind,title,url,st,why,pr,t1,{WORK_CLASS_SQL} work_class from jobs where st in ('done','drop') order by t1 desc limit 25"), pa![])?;
    let (issue_backlog, issue_summary) = try_issue_backlog(a)?;
    let pr_steward = try_pr_steward_state(a)?;
    let mut pr_counts = json!({"open": 0, "merged": 0, "closed": 0});
    for row in
        a.db.try_all("select st,count(*) n from prs group by st", pa![])?
    {
        let status = row["st"].as_str().unwrap_or("");
        if pr_counts.get(status).is_some() {
            pr_counts[status] = row["n"].clone();
        }
    }
    let settings = a.codex_background_settings();
    let mut codex_usage = a
        .codex_usage
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let at = now();
    let day_start = at - 86_400_000;
    let done_by_repo = a.db.try_all(
        "select repo,count(*) n from jobs where st='done' and t1 between ? and ? group by repo",
        pa![day_start, at],
    )?;
    let done_total: i64 = done_by_repo
        .iter()
        .filter_map(|row| row["n"].as_i64())
        .sum();
    codex_usage["background_policy"] = match settings {
        Ok(settings) => {
            let mut status = crate::codex_usage::background_status(&codex_usage, at, &settings);
            status["policy_valid"] = json!(true);
            status
        }
        Err(_) => {
            let mut status = crate::codex_usage::background_status(&codex_usage, at, &json!({}));
            status["reason"] = json!("policy_unavailable");
            status["forecast_enabled"] = Value::Null;
            status["policy_valid"] = json!(false);
            status
        }
    };
    let durable_slot = a.db.codex_background_pending();
    let policy = &mut codex_usage["background_policy"];
    policy["slot_occupied"] =
        json!(a.codex_background_occupied() || matches!(&durable_slot, Ok(true)));
    policy["durable_slot_occupied"] = json!(durable_slot.as_ref().ok());
    if policy["reason"].is_null() {
        policy["reason"] = match durable_slot {
            Ok(true) => json!("durable_slot_occupied"),
            Ok(false) => Value::Null,
            Err(_) => json!("durable_slot_unavailable"),
        };
    }
    Ok(json!({
        "t": at, "v": crate::app::V,
        "codex_usage": codex_usage,
        "providers": a.provider_status(at),
        "me": a.db.try_kg("name")?.unwrap_or(Value::Null),
        "o": o, "w": wv, "fl": fl, "ln": ln, "cil": cil, "hst": hst,
        "delivery": try_delivery_counts(&a.db)?,
        "ops": {"waiting": waiting, "blocked_hunts": blocked_hunts, "paused": paused, "resources": resources, "queue_diagnostics": queue_summary.as_ref().map(|q| json!({"unassigned_total":q["unassigned_total"],"eligible_total":q["eligible_total"],"blocked_counts":q["blocked_counts"],"job_age_known":q["job_age_known"],"oldest_unassigned_job_age_ms":q["oldest_unassigned_job_age_ms"]})), "watcher_outbox": a.db.watcher_outbox_counts()?, "gh_cli": crate::sh::gh_observation()},
        "diag": {"hosts": hosts_diag, "hunt_off": hunt_off, "iss_off": iss_off, "hunt_enabled": hunt_enabled},
        "hs": hs,
        "rp": a.db.try_all("select full repo,on_ from rp order by full", pa![])?,
        "q": q,
        "dn": dn,
        "issue_backlog": issue_backlog,
        "issue_summary": issue_summary,
        "pr": a.db.try_all("select repo,num,st,title,url,upd,merged from prs order by t0 desc limit 40", pa![])?,
        "pr_counts": pr_counts,
        "pr_steward": pr_steward,
        "mg": a.db.try_all("select substr(merged,1,10) d, count(*) n from prs where merged is not null and merged >= date('now','-30 day') group by 1 order by 1", pa![])?,
        "ev": a.db.try_all("select t,w,m,j from ev order by id desc limit 60", pa![])?,
        "n": Value::Object(a.db.try_all("select st, count(*) n from jobs group by st", pa![])?.into_iter().map(|x| (x["st"].as_str().unwrap_or("").to_string(), x["n"].clone())).collect()),
        "byRepo": a.db.try_all("select repo,st,count(*) n from jobs group by repo,st order by repo,st", pa![])?,
        "done24": done_total,
        "done24ByRepo": done_by_repo,
        "prod24": a.db.try_all("select cast((?1 - t1)/3600000 as int) g, count(*) n from jobs where st='done' and t1 between ?2 and ?1 group by g", pa![at, day_start])?,
        "tdd": crate::pipe::staged_ui_config(a),
        "lm": if now() - lm["t"].as_i64().unwrap_or(0) < 180_000 { lm } else { Value::Null },
        "nr": a.db.try_n("select count(*) from rp", pa![])?,
        "star": crate::star::try_show(a)?,
    }))
}

#[cfg(test)]
fn state(a: &Ax) -> Value {
    try_state(a).expect("state fixtures read successfully")
}
async fn provider_version(a: &Ax, id: &str) -> crate::sh::Out {
    let Ok(program) = crate::routing::policy::cli(a, id) else {
        return crate::sh::Out {
            c: -1,
            ..Default::default()
        };
    };
    let private = a.coordinator.is_some();
    let mut result = crate::sh::run(
        &program,
        &["--version".into()],
        crate::sh::Rq {
            t: 30,
            private_helper: private,
            ..Default::default()
        },
    )
    .await;
    if private {
        if !crate::routing::policy::enabled(a, id) {
            result.c = -1;
        }
        result.o = "Authorized CLI is available".into();
    }
    result
}

async fn checks(a: &Ax) -> Value {
    use crate::sh::{run, HostTool, Out, Rq};
    let private = a.coordinator.is_some();
    let v = |tool: HostTool, x: &[&str]| {
        let x: Vec<String> = x.iter().map(|s| s.to_string()).collect();
        async move {
            let Some(p) = tool.resolve(private) else {
                return Out {
                    c: -1,
                    ..Default::default()
                };
            };
            run(
                &p,
                &x,
                Rq {
                    t: 30,
                    private_helper: private,
                    ..Default::default()
                },
            )
            .await
        }
    };
    let github = async {
        if private {
            let ok = crate::gh::authenticated_owner().await;
            json!({"ok":ok,"m":if ok { "GitHub owner authenticated" } else { "GitHub owner unavailable" }})
        } else {
            let h = v(HostTool::Gh, &["api", "user", "--jq", ".login"]).await;
            json!({"ok":h.c == 0,"m":if h.c == 0 { format!("logged in as {}",h.o.trim()) } else { "Install the GitHub CLI and run: gh auth login".into() }})
        }
    };
    let docker = async {
        if private {
            let ok = crate::sh::private::local_engine().await;
            json!({"ok":ok,"m":if ok { "Local Linux engine available" } else { "Local Linux engine required for private jobs" }})
        } else {
            let d = v(
                HostTool::Docker,
                &["info", "--format", "{{.ServerVersion}}"],
            )
            .await;
            json!({"ok":d.c == 0,"m":if d.c == 0 {format!("Docker {}",d.o.trim())} else { "Docker is not running (optional, recommended)".into() }})
        }
    };
    let (g, h, c, d, b, codex) = tokio::join!(
        v(HostTool::Git, &["--version"]),
        github,
        provider_version(a, "cc"),
        docker,
        v(HostTool::Bash, &["-c", "echo ok"]),
        provider_version(a, "codex")
    );
    json!({
        "git": {"ok": g.c == 0, "m": if g.c != 0 { "Install git: https://git-scm.com".into() } else if private { "Git available".into() } else { g.o.trim().to_string() }},
        "gh": h,
        "claude": {"ok": c.c == 0, "m": if c.c == 0 { c.o.trim().to_string() } else if private { "CLI unavailable or not authorized".into() } else { "Install Claude Code and log in: https://claude.com/claude-code".into() }},
        "codex": {"ok": codex.c == 0, "m": if codex.c == 0 { codex.o.trim().to_string() } else if private { "CLI unavailable or not authorized".into() } else { "Install the Codex CLI and log in with codex login".into() }},
        "docker": d,
        "bash": {"ok": b.c == 0, "m": if b.c == 0 { "bash ok".to_string() } else { "bash not found (on Windows it comes with Git for Windows)".to_string() }},
    })
}

fn try_cfg(a: &Ax) -> rusqlite::Result<Value> {
    let mut rs = a.db.try_all("select * from rp order by full", pa![])?;
    for r in &mut rs {
        let repo = r["full"]
            .as_str()
            .ok_or(rusqlite::Error::InvalidQuery)?
            .to_string();
        r["st"] = try_rst(a, &repo)?;
    }
    let mut hosts =
        a.db.try_all("select * from hs order by id='local' desc, id", pa![])?;
    for host in &mut hosts {
        let id = host["id"]
            .as_str()
            .ok_or(rusqlite::Error::InvalidQuery)?
            .to_string();
        let setup_uncertain = a.host_setup_uncertain.lock().unwrap().contains(&id);
        let setup_active = a.host_setup.lock().unwrap().contains(&id) && !setup_uncertain;
        let setup_pending = !setup_active
            && !setup_uncertain
            && a.db.try_n(
                "select exists(select 1 from kv where k=?)",
                pa![host_setup_key(&id)],
            )? != 0;
        host["setup_pending"] = json!(setup_pending);
        host["setup_uncertain"] = json!(setup_uncertain);
    }
    let api = a.db.try_kg_strict("api")?.unwrap_or(Value::Null);
    let hook = a.db.try_kg_strict("hook")?.unwrap_or(Value::Null);
    Ok(json!({
        "repos": rs,
        "hosts": hosts,
        "set": public_settings(a,a.set()),
        "private_installation": a.coordinator.is_some(),
        "data": a.dd.display().to_string(),
        "auto": crate::sys::autostart_on(&a.dd),
        "prov": crate::prov::status(a),
        "google": crate::goog::linked(a)["email"],
        "upd": crate::upd::info(a),
        "asset": crate::upd::asset(),
        "api": {"on": api["h"].is_string(), "t0": api["t0"], "last": api["last"], "port": a.port, "inbound_reports": access::inbound(a), "actions_poll":a.actions_poll},
        "hook": {"on": hook["h"].is_string(), "t0": hook["t0"]}
    }))
}

fn try_rst(a: &Ax, r: &str) -> rusqlite::Result<Value> {
    let t = now() - 14 * 86_400_000;
    let summary = a
        .db
        .try_all(
            "select sum(p.st='merged') mg, sum(p.st='open') op, sum(p.st='open' and p.t0<?) old from prs p where p.repo=? and p.t0>?",
            pa![now() - 7 * 86_400_000, r.to_string(), now() - 90 * 86_400_000],
        )?
        .into_iter()
        .next()
        .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let m14 = a.db.try_n(
        "select count(*) from prs where repo=? and st='merged' and merged>strftime('%Y-%m-%dT%H:%M:%SZ','now','-14 days')",
        pa![r.to_string()],
    )?;
    let is = a.db.try_n(
        "select count(*) from jobs where repo=? and num>0 and kind='fix' and t0>?",
        pa![r.to_string(), t],
    )?;
    let ik = a.db.try_n(
        "select count(*) from jobs j join prs p on p.repo=j.repo and p.num=j.pr where j.repo=? and j.num>0 and j.kind='fix' and j.t0>?",
        pa![r.to_string(), t],
    )?;
    let q = a.db.try_n(
        "select count(*) from jobs where repo=? and st in ('vet','ready')",
        pa![r.to_string()],
    )?;
    let cost_row =
        a.db.try_all(
            "select sum(usd) u from cost where repo=? and t>?",
            pa![r.to_string(), t],
        )?
        .into_iter()
        .next()
        .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let usd = match cost_row["u"].as_f64() {
        Some(value) => value,
        None if cost_row["u"].is_null() => 0.0,
        None => return Err(rusqlite::Error::InvalidQuery),
    };
    let ci_storage = a.db.try_kg_strict(&format!("cired:{r}"))?.is_some();
    Ok(json!({
        "m14":m14,
        "op":summary["op"],
        "old":summary["old"],
        "is":is,
        "ik":ik,
        "q":q,
        "usd":usd,
        "hy":crate::pipe::hy(a,r),
        "iv":crate::wk::ivl(a,r)/60_000,
        "red":crate::pipe::ci_storage_pending(a,r)||ci_storage,
        "hunt_health":crate::hunt_health::status(a,r)
    }))
}

fn cfg_error_response(error: rusqlite::Error) -> Response<Body> {
    eprintln!("configuration read failed: {error}");
    er(
        StatusCode::SERVICE_UNAVAILABLE,
        "configuration is temporarily unavailable",
    )
}

fn cfg_json_response(a: &Ax, mut value: Value) -> Response<Body> {
    match try_cfg(a) {
        Ok(configuration) => {
            value["cfg"] = configuration;
            js(value)
        }
        Err(error) => cfg_error_response(error),
    }
}

fn cfg_response(a: &Ax) -> Response<Body> {
    match try_cfg(a) {
        Ok(value) => js(value),
        Err(error) => cfg_error_response(error),
    }
}

const COST_STATS_SQL: &str = "select c.repo, c.w, c.md, count(distinct c.job) jobs, count(distinct case when j.pr is not null then c.job end) prs, count(distinct case when p.st='merged' then c.job end) mg, count(distinct case when p.st='closed' then c.job end) cl, sum(c.usd) usd, max(c.sub) sub from cost c join jobs j on j.id=c.job left join prs p on p.repo=j.repo and p.num=j.pr where c.job is not null and c.t>=? group by 1,2,3 order by 1,2,4 desc";

fn try_costs(a: &Ax) -> rusqlite::Result<Value> {
    let at = now();
    let t30 = at - 30 * 86_400_000;
    let t90 = at - 90 * 86_400_000;
    let rows = a.db.try_all(COST_STATS_SQL, pa![t90])?;
    let hints = hints(&rows);
    let mut st = rows;
    for r in &mut st {
        r["nm"] = json!(crate::prov::name(r["md"].as_str().unwrap_or("")));
    }
    let attempts = a.db.try_all(
        "select a.model, count(*) attempts, sum(case when a.outcome='accepted' then 1 else 0 end) accepted, sum(case when a.attempt=1 and a.outcome='accepted' then 1 else 0 end) first_pass, sum(case when a.attempt=1 and exists(select 1 from fix_attempts b where b.job=a.job and b.attempt>1 and b.model<>a.model) then 1 else 0 end) escalated, sum(case when a.gate='verification' and a.outcome in ('rejected','failed') then 1 else 0 end) verification_failures, sum(case when a.gate='ci' and a.outcome in ('rejected','failed') then 1 else 0 end) ci_failures, sum(case when a.gate='review' and a.outcome='rejected' then 1 else 0 end) review_rejections, avg(a.elapsed_ms) avg_ms from fix_attempts a where a.started>=? group by a.model order by attempts desc, a.model",
        pa![t90],
    )?;
    let mut fm = attempts;
    for r in &mut fm {
        r["nm"] = json!(crate::prov::name(r["model"].as_str().unwrap_or("")));
    }
    let settings = a.set();
    let lesson = lesson_metrics(a, at)?;
    let ops_metrics = {
        let c = a.db.0.lock().unwrap();
        crate::metrics::ops_metrics(&c, at)?
    };
    let today = a
        .db
        .try_all(
            "select sum(case when sub=0 then usd end) usd, sum(case when sub=1 then usd end) val, sum(case when usd is null then 1 else 0 end) unk from cost where day=?",
            pa![crate::db::day()],
        )?
        .into_iter()
        .next()
        .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    Ok(json!({
        "ops_metrics": ops_metrics,
        "today": today,
        "days": a.db.try_all("select day, sum(case when sub=0 then usd end) usd, sum(case when sub=1 then usd end) val from cost where day>=date('now','localtime','-13 day') group by day order by day desc", pa![])?,
        "repos": a.db.try_all("select repo, sum(case when sub=0 then usd end) usd, sum(case when sub=1 then usd end) val, count(distinct job) jobs from cost where t>=? and repo<>'' group by repo order by 2 desc", pa![t30])?,
        "stats": st,
        "fixer_metrics": fm,
        "first_pass_by_repo": lesson.first_pass,
        "lesson_exposure_metrics": lesson.exposure,
        "lesson_effect": lesson.effect,
        "hints": hints,
        "budday": settings["budday"],
        "px": settings["px"],
    }))
}

struct LessonMetrics {
    first_pass: Value,
    exposure: Value,
    effect: Value,
}

/// Minimum first attempts per side before a difference is reported.
pub(crate) const LESSON_MIN_SAMPLES: i64 = 5;

/// F13.2: association between lessons actually placed in the Fixer prompt and
/// first-attempt outcomes. Samples are comparable only within the same
/// repository, model, job kind, attempt ordinal and 90-day window; a
/// difference is shown only with enough samples on both sides. It is an
/// observed association, never a causal effect.
fn lesson_metrics(a: &Ax, at: i64) -> rusqlite::Result<LessonMetrics> {
    #[derive(Default, Clone, Copy)]
    struct Side {
        n: i64,
        accepted: i64,
        verification_failures: i64,
        review_rejections: i64,
    }
    impl Side {
        fn add(&mut self, other: Self) {
            self.n += other.n;
            self.accepted += other.accepted;
            self.verification_failures += other.verification_failures;
            self.review_rejections += other.review_rejections;
        }
        fn json(&self) -> Value {
            json!({"samples":self.n,"accepted":self.accepted,"verification_failures":self.verification_failures,
                "review_rejections":self.review_rejections,
                "acceptance_rate": if self.n > 0 { json!(self.accepted as f64 / self.n as f64) } else { Value::Null }})
        }
    }
    // Keyed by repository, model and process (staged vs non-staged): different
    // development processes are never compared as equivalent.
    type Group = (Side, Side, Side, i64);
    let mut groups: std::collections::BTreeMap<(String, String, Option<bool>), Group> =
        Default::default();
    let mut per_lesson: std::collections::BTreeMap<String, Side> = Default::default();
    #[derive(Default)]
    struct Totals {
        outcomes: Side,
        elapsed_total: f64,
        elapsed_count: i64,
    }
    use std::collections::BTreeMap;
    let mut first = BTreeMap::<(Option<&str>, &str), Totals>::new();
    let mut exposures = BTreeMap::<(Option<&str>, &str, &str), Side>::new();
    struct AttemptGroup {
        repo: Option<String>,
        model: String,
        exposure: Option<String>,
        counts: Side,
        elapsed_total: f64,
        elapsed_count: i64,
    }
    let rows = {
        let c = a.db.0.lock().unwrap();
        // Use the same completed, unambiguous attempts in all three reports.
        // Transfer one row per distinct receipt instead of one per job.
        let mut stmt = c.prepare_cached(
            "select j.repo,f.model,case when typeof(k.v)='text' then k.v end exposure,count(*) samples,
            sum(f.outcome='accepted') accepted,
            sum(f.gate='verification' and f.outcome in ('failed','rejected')) verification_failures,
            sum(f.gate='review' and f.outcome='rejected') review_rejections,
            total(f.elapsed_ms) elapsed_total,count(f.elapsed_ms) elapsed_count
         from fix_attempts f join jobs j on j.id=f.job
         left join kv k on k.k=printf('lesson_exposure:%lld:%lld:%lld',f.id,f.job,f.started)
         where j.kind='fix' and f.attempt=1 and f.started>=?1 and f.started>0
         and typeof(f.started)='integer' and typeof(f.finished)='integer'
         and f.finished>=f.started and f.finished<=?2
         and f.outcome in ('accepted','failed','rejected')
         and not exists(select 1 from fix_attempts other where other.job=f.job and other.attempt=1 and other.id<>f.id)
         group by j.repo,f.model,k.v",
        )?;
        let results = stmt.query_map(rusqlite::params![at - 90 * 86_400_000, at], |r| {
            Ok(AttemptGroup {
                repo: r.get(0)?,
                model: r.get(1)?,
                exposure: r.get(2)?,
                counts: Side {
                    n: r.get(3)?,
                    accepted: r.get(4)?,
                    verification_failures: r.get(5)?,
                    review_rejections: r.get(6)?,
                },
                elapsed_total: r.get(7)?,
                elapsed_count: r.get(8)?,
            })
        })?;
        results.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for row in &rows {
        // Only structurally valid receipts are measurable; older boolean,
        // missing or inconsistent receipts are counted as unknown exposure.
        let exposure = row
            .exposure
            .as_deref()
            .and_then(|raw| crate::codex_usage::unique_json(raw).ok());
        let repo = row.repo.as_deref();
        let model = row.model.as_str();
        let totals = first.entry((repo, model)).or_default();
        totals.outcomes.add(row.counts);
        totals.elapsed_total += row.elapsed_total;
        totals.elapsed_count += row.elapsed_count;
        // Keep legacy included booleans for the descriptive breakdown only.
        let label = match exposure.as_ref().and_then(|e| e["included"].as_bool()) {
            Some(true) => "included",
            Some(false) => "not_included",
            None => "unknown",
        };
        exposures
            .entry((repo, model, label))
            .or_default()
            .add(row.counts);
        let exposure = exposure.filter(valid_lesson_receipt);
        let staged = exposure.as_ref().and_then(|e| e["staged"].as_bool());
        let key = (repo.unwrap_or("").to_string(), model.to_string(), staged);
        let g = groups.entry(key).or_default();
        match exposure.as_ref().and_then(|e| e["used"].as_array()) {
            Some(used) if !used.is_empty() => {
                g.0.add(row.counts);
                for k in used {
                    per_lesson
                        .entry(k.as_str().unwrap_or("").to_string())
                        .or_default()
                        .add(row.counts);
                }
            }
            Some(_) => {
                g.1.add(row.counts);
                if exposure
                    .as_ref()
                    .and_then(|e| e["available"].as_u64())
                    .is_some_and(|n| n > 0)
                {
                    g.3 += row.counts.n;
                }
            }
            None => g.2.add(row.counts),
        }
    }
    let comparisons = groups.into_iter().map(|((repo, model, staged), (with, without, unknown, available_unused))| {
        let comparable = staged.is_some() && with.n >= LESSON_MIN_SAMPLES && without.n >= LESSON_MIN_SAMPLES;
        json!({"repo":repo,"model":model,
            "process":match staged { Some(true) => "staged", Some(false) => "non_staged", None => "unknown" },
            "with_lessons":with.json(),"without_lessons":without.json(),
            "unknown_exposure":unknown.n,"without_lessons_but_available":available_unused,
            "comparable":comparable,
            "acceptance_difference": if comparable {
                json!(with.accepted as f64 / with.n as f64 - without.accepted as f64 / without.n as f64)
            } else { Value::Null }})
    }).collect::<Vec<_>>();
    let first_pass = first
        .into_iter()
        .map(|((repo, model), totals)| {
            let avg = (totals.elapsed_count > 0)
                .then(|| totals.elapsed_total / totals.elapsed_count as f64);
            json!({"repo":repo,"model":model,"samples":totals.outcomes.n,
            "accepted":totals.outcomes.accepted,"avg_ms":avg})
        })
        .collect();
    let exposure = exposures
        .into_iter()
        .map(|((repo, model, label), counts)| {
            json!({"repo":repo,"model":model,"exposure":label,"samples":counts.n,
            "accepted":counts.accepted,"verification_failures":counts.verification_failures,
            "review_rejections":counts.review_rejections})
        })
        .collect();
    Ok(LessonMetrics {
        first_pass: Value::Array(first_pass),
        exposure: Value::Array(exposure),
        effect: json!({"min_samples":LESSON_MIN_SAMPLES,"comparisons":comparisons,
        "lessons": per_lesson.into_iter().map(|(k, s)| { let mut v = s.json(); v["key"] = json!(k); v }).collect::<Vec<_>>(),
        "interpretation":"observed_association_not_causal"}),
    })
}

fn valid_lesson_receipt(e: &Value) -> bool {
    let Some(used) = e["used"].as_array() else {
        return false;
    };
    let mut unique = std::collections::BTreeSet::new();
    used.len() <= 5
        && used.iter().all(|k| {
            k.as_str()
                .is_some_and(|k| k.starts_with("lesson:") && unique.insert(k))
        })
        && e["available"]
            .as_u64()
            .is_some_and(|n| n as usize >= used.len())
        && e["included"].as_bool() == Some(!used.is_empty())
        && e["staged"].is_boolean()
        && e["phases"].as_array().is_some_and(|p| {
            !p.is_empty()
                && p.iter()
                    .all(|x| matches!(x.as_str(), Some("fix" | "red" | "green")))
        })
}

pub fn hints(rows: &[Value]) -> Vec<String> {
    let f = |v: &Value, k: &str| v[k].as_f64().unwrap_or(0.0);
    let mut o = vec![];
    fn key(r: &Value) -> (Option<&str>, Option<&str>) {
        (r["repo"].as_str(), r["w"].as_str())
    }
    let mut peers = std::collections::HashMap::new();
    let eligible = rows.iter().filter(|r| f(r, "jobs") >= 5.0);
    for row in eligible.clone() {
        peers.entry(key(row)).or_insert_with(Vec::new).push(row);
    }
    for x in eligible {
        for &y in &peers[&key(x)] {
            if x["md"] == y["md"] {
                continue;
            }
            let (cx, cy) = (f(x, "usd") / f(x, "jobs"), f(y, "usd") / f(y, "jobs"));
            let (rx, ry) = (f(x, "mg") / f(x, "jobs"), f(y, "mg") / f(y, "jobs"));
            if cy > 0.0 && cx >= cy * 2.0 && ry + 0.05 >= rx {
                o.push(format!(
                    "{} on {}: {} gets as many merges per job as {} at {:.0}× lower cost",
                    x["w"].as_str().unwrap_or(""),
                    x["repo"].as_str().unwrap_or(""),
                    crate::prov::name(y["md"].as_str().unwrap_or("")),
                    crate::prov::name(x["md"].as_str().unwrap_or("")),
                    cx / cy
                ));
            }
        }
    }
    o
}

fn save_settings(tx: &rusqlite::Transaction<'_>, b: &Value) -> rusqlite::Result<()> {
    let raw: String = tx.query_row(
        "select coalesce((select v from kv where k='set'),'{}')",
        [],
        |r| r.get(0),
    )?;
    let mut s: Value = serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
    if !s.is_object() {
        s = json!({});
    }
    if let Some(m) = b["md"].as_object() {
        let valid_model = regex::Regex::new(r"^[A-Za-z0-9._:/\[\]-]{0,120}$").unwrap();
        for (k, v) in m {
            if let Some(x) = v.as_str() {
                if valid_model.is_match(x.trim()) {
                    s["md"][k] = json!(x.trim());
                }
            }
        }
    }
    if let Some(x) = b["supervised_lessons"].as_bool() {
        s["supervised_lessons"] = json!(x);
    }
    if let Some(x) = b["adaptive_routing"].as_bool() {
        s["adaptive_routing"] = json!(x);
    }
    if let Some(x) = b["adaptive_support_routing"].as_bool() {
        s["adaptive_support_routing"] = json!(x);
    }
    if let Some(x) = b["big"].as_bool() {
        s["big"] = json!(x);
    }
    if let Some(x) = b["resource_profile"]
        .as_str()
        .filter(|p| crate::resources::PROFILES.contains(p))
    {
        s["resource_profile"] = json!(x);
    }
    if let Some(x) = b["codex_forecast_deferral"].as_bool() {
        s["codex_forecast_deferral"] = json!(x);
    }
    if let Some(x) = b["codex_hunt_reserve_percent"]
        .as_f64()
        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
    {
        s["codex_hunt_reserve_percent"] = json!(x);
    }
    if let Some(x) = b["hunters"].as_i64() {
        s["hunters"] = json!(x.clamp(0, 12));
    }
    if let Some(x) = b["updates"].as_bool() {
        s["updates"] = json!(x && crate::upd::configured());
    }
    if let Some(x) = b["cckc"].as_str() {
        if regex::Regex::new(r"^[A-Za-z0-9._ -]{0,100}$")
            .unwrap()
            .is_match(x.trim())
        {
            s["prov"]["cc"]["kc"] = json!(x.trim());
        }
    }
    if let Some(x) = b["octx"].as_i64() {
        s["prov"]["ollama"]["ctx"] = json!(x.clamp(2048, 1_048_576));
    }
    if let Some(x) = b["ollama"].as_str() {
        let x = x.trim();
        if x.is_empty() || x.starts_with("http://") || x.starts_with("https://") {
            s["prov"]["ollama"]["base"] = json!(x);
        }
    }
    if let Some(x) = b["tokday"].as_i64() {
        s["tokday"] = json!(x.max(0));
    }
    if let Some(x) = b["budday"].as_f64() {
        s["budday"] = json!(x.clamp(0.0, 100_000.0));
    }
    if let Some(o) = b["px"].as_object() {
        let valid_price_key = regex::Regex::new(r"^[a-z0-9._:/-]{1,100}$").unwrap();
        let mut px = json!({});
        for (k, v) in o.iter().take(100) {
            let k = k.trim().to_lowercase();
            let x: Vec<f64> = v
                .as_array()
                .map(|v| {
                    v.iter()
                        .filter_map(|x| x.as_f64())
                        .filter(|x| x.is_finite() && *x >= 0.0 && *x < 10_000.0)
                        .collect()
                })
                .unwrap_or_default();
            if valid_price_key.is_match(&k) && (x.len() == 2 || x.len() == 4) {
                px[k] = json!(x);
            }
        }
        s["px"] = px;
    }
    for k in ["ntfy", "discord"] {
        if let Some(x) = b[k].as_str() {
            let x = x.trim();
            if x.is_empty() || x.starts_with("https://") || k == "ntfy" && x.starts_with("http://")
            {
                s[k] = json!(x);
            }
        }
    }
    if let Some(w) = b["wh"].as_object() {
        let re = regex::Regex::new(r"^([01]\d|2[0-3]):[0-5]\d$").unwrap();
        let (f, t) = (
            w.get("from").and_then(|x| x.as_str()).unwrap_or(""),
            w.get("to").and_then(|x| x.as_str()).unwrap_or(""),
        );
        if re.is_match(f) && re.is_match(t) {
            s["wh"] = json!({"on": w.get("on").and_then(|x| x.as_bool()).unwrap_or(false), "from": f, "to": t});
        }
    }
    tx.execute(
        "insert into kv(k,v) values('set',?) on conflict(k) do update set v=excluded.v",
        [s.to_string()],
    )?;
    Ok(())
}

fn public_settings(a: &Ax, mut settings: Value) -> Value {
    if a.coordinator.is_some() {
        if let Some(fields) = settings.as_object_mut() {
            for name in ["ntfy", "discord", "prov"] {
                fields.remove(name);
            }
        }
    }
    settings
}

fn private_settings(a: &Ax, b: &Value) -> rusqlite::Result<()> {
    if a.coordinator.is_none() {
        return Ok(());
    }
    if ["ntfy", "discord", "ollama", "cckc", "octx", "prov", "auto"]
        .iter()
        .any(|key| b.get(*key).is_some())
        || b.get("test").is_some_and(|v| v != false)
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if let Some(md) = b.get("md") {
        let defaults = crate::app::dset();
        for (role, value) in md.as_object().ok_or(rusqlite::Error::InvalidQuery)? {
            let model = value.as_str().ok_or(rusqlite::Error::InvalidQuery)?;
            if defaults["md"].get(role).is_none()
                || model.len() > 120
                || crate::routing::validate(a, model).is_err()
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
        }
    }
    Ok(())
}

fn sets(a: &Ax, b: &Value) -> rusqlite::Result<()> {
    private_settings(a, b)?;
    {
        let _transition = a.update_transition.lock().unwrap();
        if a.drain.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let mut c = a.db.0.lock().unwrap();
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        save_settings(&tx, b)?;
        tx.commit()?;
    }
    crate::app::chg();
    a.tick();
    Ok(())
}

fn pr_lang(value: &str) -> &'static str {
    if value == "pt-PT" {
        "pt-PT"
    } else {
        "en"
    }
}

const RPF: &[&str] = &[
    "iss",
    "hunt",
    "feat",
    "nm",
    "on_",
    "merge",
    "auto_merge",
    "local_merge",
    "steward_repair",
    "steward_close",
    "auto_recover_drops",
    "maxo",
    "maxd",
    "bud",
    "ci",
    "setup",
    "rules",
    "mode",
    "lang",
    "skl",
    "trust",
];
const HSF: &[&str] = &[
    "id", "ssh", "dk", "ln", "ci", "gb", "raw", "no", "cpu", "trust",
];

fn export(a: &Ax) -> Value {
    let mut s = public_settings(a, a.db.kg("set"));
    if let Some(o) = s.as_object_mut() {
        o.remove("ntfy");
        o.remove("discord");
    }
    let pick = |r: &Value, ks: &[&str]| {
        Value::Object(ks.iter().map(|k| (k.to_string(), r[*k].clone())).collect())
    };
    json!({
        "apollo_office": crate::app::V,
        "t": now(),
        "set": s,
        "repos": a.db.all("select * from rp order by full", pa![]).iter().map(|r| { let mut x = pick(r, RPF); x["full"] = r["full"].clone(); x }).collect::<Vec<_>>(),
        "hosts": a.db.all("select * from hs order by id", pa![]).iter().map(|r| pick(r, HSF)).collect::<Vec<_>>(),
    })
}

fn import(a: &Ax, b: &Value) -> Result<String, String> {
    if !b["apollo_office"].is_string() {
        return Err("this is not an ApolloOffice export".into());
    }
    let s = &b["set"];
    let mut x = json!({});
    for k in ["md", "hunters", "tokday", "budday", "updates", "px", "wh"] {
        if !s[k].is_null() {
            x[k] = s[k].clone();
        }
    }
    if let Some(v) = s["prov"]["ollama"]["base"].as_str() {
        x["ollama"] = json!(v);
    }
    if let Some(v) = s["prov"]["ollama"]["ctx"].as_i64() {
        x["octx"] = json!(v);
    }
    if let Some(v) = s["prov"]["cc"]["kc"].as_str() {
        x["cckc"] = json!(v);
    }
    let (nr, nh) = import_config(a, b, &x)
        .map_err(|e| format!("configuration import failed; no changes saved: {e}"))?;
    crate::app::chg();
    a.tick();
    a.sw.notify_one();
    Ok(format!("Imported settings, {nr} new repositories and {nh} new machines. Machines come in switched off: check them under Machines, then switch them on."))
}

fn import_config(a: &Ax, b: &Value, x: &Value) -> rusqlite::Result<(usize, usize)> {
    private_settings(a, x)?;
    let _transition = a.update_transition.lock().unwrap();
    if a.drain.load(std::sync::atomic::Ordering::SeqCst) || !a.host_setup.lock().unwrap().is_empty()
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let mut c = a.db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    save_settings(&tx, x)?;
    let mut nr = 0;
    for r in b["repos"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .take(500)
    {
        let Some(f) = rid(r["full"].as_str().unwrap_or("")) else {
            continue;
        };
        if crate::gh::reserved_repository(&f) {
            continue;
        }
        if tx.query_row(
            "select count(*) from rp where full=? collate nocase",
            [&f],
            |row| row.get::<_, i64>(0),
        )? > 0
        {
            continue;
        }
        tx.execute(
            "insert into rp(full,t0,on_) values(?,?,0)",
            rusqlite::params![f, now()],
        )?;
        for k in RPF {
            // Automatic closing must be enabled explicitly on each
            // installation after importing a backup.
            if matches!(*k, "steward_close" | "on_") {
                continue;
            }
            let v = &r[*k];
            if *k == "trust" && !v.is_null() && !v.is_string() {
                return Err(rusqlite::Error::InvalidQuery);
            }
            // Impedir que valores numéricos contaminem o idioma persistido.
            if *k == "lang" && !v.is_string() {
                continue;
            }
            match v {
                Value::Number(n) if n.is_i64() && *k != "bud" => {
                    tx.execute(
                        &format!("update rp set {k}=? where full=?"),
                        rusqlite::params![n.as_i64().unwrap().clamp(0, 10000), f],
                    )?;
                }
                Value::Number(n) => {
                    tx.execute(
                        &format!("update rp set {k}=? where full=?"),
                        rusqlite::params![n.as_f64().unwrap_or(0.0).clamp(0.0, 100_000.0), f],
                    )?;
                }
                Value::String(t) if *k == "trust" => {
                    if !matches!(t.as_str(), "trusted" | "untrusted") {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    tx.execute(
                        "update rp set trust=? where full=?",
                        rusqlite::params![t, f],
                    )?;
                }
                Value::String(t) if ["ci", "setup", "rules", "mode", "lang"].contains(k) => {
                    let t = if *k == "mode" && t != "auto" {
                        "ask".to_string()
                    } else if *k == "lang" {
                        pr_lang(t).to_string()
                    } else {
                        crate::sh::head(t.trim(), 4000)
                    };
                    tx.execute(
                        &format!("update rp set {k}=? where full=?"),
                        rusqlite::params![t, f],
                    )?;
                }
                _ => {}
            }
        }
        if !tx.query_row("select on_=0 from rp where full=?", [&f], |row| {
            row.get::<_, bool>(0)
        })? {
            return Err(rusqlite::Error::InvalidQuery);
        }
        nr += 1;
    }
    let mut nh = 0;
    let idr = regex::Regex::new(r"^[A-Za-z0-9._-]{1,40}$").unwrap();
    let shr = regex::Regex::new(r"^[A-Za-z0-9._@-]{0,100}$").unwrap();
    for h in b["hosts"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .take(50)
    {
        let id = h["id"].as_str().unwrap_or("");
        let ssh = if id == "local" {
            ""
        } else {
            h["ssh"].as_str().unwrap_or("")
        };
        if !idr.is_match(id)
            || !shr.is_match(ssh)
            || tx.query_row("select count(*) from hs where id=?", [id], |row| {
                row.get::<_, i64>(0)
            })? > 0
        {
            continue;
        }
        let i = |k: &str, d: i64, lo: i64, hi: i64| h[k].as_i64().unwrap_or(d).clamp(lo, hi);
        // F12.1: a machine's accepted tiers are restored exactly; a backup
        // from before trust tiers means "any". Anything else aborts the import.
        let trust = match &h["trust"] {
            Value::Null => "any".to_string(),
            Value::String(t) if matches!(t.as_str(), "any" | "trusted" | "untrusted") => t.clone(),
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        tx.execute(
            "insert into hs(id,ssh,dk,ln,ci,gb,raw,on_,t0,no,cpu,trust) values(?,?,?,?,?,?,?,0,?,?,?,?)",
            rusqlite::params![
                id.to_string(),
                ssh.to_string(),
                i("dk", 0, 0, 1),
                i("ln", 1, 1, 8),
                i("ci", 1, 1, 8),
                i("gb", 50, 5, 10000),
                i("raw", 0, 0, 1),
                now(),
                crate::sh::head(h["no"].as_str().unwrap_or(""), 2000),
                i("cpu", 0, 0, 256),
                trust
            ],
        )?;
        nh += 1;
    }
    crate::db::sync_trust_schema_version(&tx)?;
    tx.commit()?;
    Ok((nr, nh))
}

async fn health(a: &Ax, f: bool) -> Value {
    if let Some(v) = crate::gh::cg(a, "health", 300_000).filter(|_| !f && a.coordinator.is_none()) {
        return v;
    }
    let ck = checks(a).await;
    let s = a.set();
    let mut us: Vec<&str> = vec![];
    if let Some(m) = s["md"].as_object() {
        for v in m.values() {
            let p = crate::prov::parse(v.as_str().unwrap_or("")).0;
            if !us.contains(&p) {
                us.push(p);
            }
        }
    }
    let ps = crate::prov::status(a);
    let mut ai = vec![];
    for p in &us {
        let st = ps
            .as_array()
            .and_then(|x| x.iter().find(|y| y["id"] == *p))
            .cloned()
            .unwrap_or(json!({}));
        let nm = st["nm"].as_str().unwrap_or(p).to_string();
        let authorized = a.coordinator.is_none()
            || s["md"].as_object().is_some_and(|rows| {
                rows.values()
                    .filter_map(Value::as_str)
                    .filter(|md| crate::prov::parse(md).0 == *p)
                    .all(|md| crate::routing::validate(a, md).is_ok())
            });
        let (ok, m) = match *p {
            _ if !authorized => (
                false,
                "Model not authorized for this installation".to_owned(),
            ),
            "cc" => (
                ck["claude"]["ok"].as_bool().unwrap_or(false),
                if ck["claude"]["ok"] == true {
                    "Claude Code found".to_string()
                } else {
                    "Claude Code is not installed or not on PATH. Install it and log in with claude.".to_string()
                },
            ),
            "codex" => (
                ck["codex"]["ok"] == true,
                if ck["codex"]["ok"] == true {
                    "Codex CLI found".to_owned()
                } else {
                    "Codex CLI unavailable or not authorized".to_owned()
                },
            ),
            "ollama" => (true, "local, checked when used".to_string()),
            _ => (
                st["has"] == true,
                if st["has"] == true {
                    "API key saved".to_string()
                } else {
                    format!("No API key for {nm}. Add it under Settings → Providers.")
                },
            ),
        };
        ai.push(json!({"k": nm, "ok": ok, "m": m}));
    }
    let net = a.lv.lock().unwrap().o.net.clone();
    let hs = a.db.all("select id, dk from hs where on_=1", pa![]);
    let ms: Vec<Value> = hs.iter().map(|h| { let id = h["id"].as_str().unwrap_or(""); let ok = *net.get(id).unwrap_or(&true); json!({"k": id, "ok": ok, "m": if ok { "reachable".to_string() } else if id == "local" { "this computer reports a problem, see the log".to_string() } else { format!("{id} is not reachable over ssh. Check that it is on and that ssh {id} works.") }}) }).collect();
    let dk = hs.iter().any(|h| h["dk"] == 1 && h["id"] == "local");
    let v = json!({
        "gh": {"ok": ck["gh"]["ok"], "m": ck["gh"]["m"]},
        "ai": {"ok": ai.iter().all(|x| x["ok"] == true), "m": ai},
        "docker": {"ok": !dk || ck["docker"]["ok"] == true, "m": if dk { ck["docker"]["m"].clone() } else { json!("not used on this computer") }},
        "hosts": {"ok": !ms.is_empty() && ms.iter().all(|x| x["ok"] == true), "m": if ms.is_empty() { json!([{"k": "none", "ok": false, "m": "No machine is switched on. Add one under Machines."}]) } else { json!(ms) }},
        "t": now(),
    });
    crate::gh::cs(a, "health", &v);
    v
}

fn th(t: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(t.as_bytes()))
}

fn cut(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let h = crate::sh::head(s, n / 5);
    let mut i = s.len() - (n - n / 5);
    while !s.is_char_boundary(i) {
        i += 1;
    }
    format!("{h}\n[...]\n{}", &s[i..])
}

// Serialize report admission, including deduplication and the global cap.
fn admit_report(
    db: &crate::db::Db,
    proof: &access::Proof,
    repo: &str,
    issue: i64,
    title: &str,
    why: &str,
    data: &Value,
) -> Result<(i64, bool), (StatusCode, String)> {
    use rusqlite::OptionalExtension;
    let storage = |error: rusqlite::Error| {
        eprintln!("report admission: {error}");
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "report storage unavailable".to_string(),
        )
    };
    let conflict = || (StatusCode::CONFLICT, "report admission changed".to_string());
    let mut c = db.0.lock().unwrap();
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(storage)?;
    let enabled = || {
        if !proof.current(&tx) {
            return Err((StatusCode::UNAUTHORIZED, "report credential changed".into()));
        }
        tx.query_row(
            "select exists(select 1 from rp where full=? and on_=1)",
            [repo],
            |row| row.get::<_, bool>(0),
        )
        .map_err(storage)
    };
    if !enabled()? {
        return Err((
            StatusCode::BAD_REQUEST,
            "this repository is not added to the office or is switched off".into(),
        ));
    }
    let fp = data["ext"]["fp"].as_str().unwrap_or("");
    type Duplicate = (i64, String, String, i64, Option<i64>);
    let duplicate: Option<Duplicate> = if issue > 0 {
        tx.query_row(
            "select id,d,st,t0,pr from jobs where repo=? and num=? and kind='fix' and st<>'drop' order by id limit 1",
            rusqlite::params![repo, issue], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        ).optional().map_err(storage)?
    } else if !fp.is_empty() {
        tx.query_row(
            "select id,d,st,t0,pr from jobs where repo=? and num=0 and kind='fix'
             and json_extract(d,'$.api')=1 and json_extract(d,'$.ext.fp')=?
             and st not in ('done','drop') order by id limit 1",
            rusqlite::params![repo, fp],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(storage)?
    } else {
        None
    };
    if let Some((id, raw, state, created, pr)) = duplicate {
        let mut current = crate::codex_usage::unique_json(&raw).map_err(|_| conflict())?;
        // A report token cannot obtain the identity of an unrelated internal job.
        if current["api"] != 1 {
            return Err(conflict());
        }
        if issue == 0 {
            let count = match current["ext"].get("n") {
                None => 1,
                Some(value) => value.as_i64().filter(|n| *n > 0).ok_or_else(conflict)?,
            };
            current["ext"]["n"] = json!(count.checked_add(1).ok_or_else(conflict)?);
            let expected = current.to_string();
            let at = now();
            let changed = tx
                .execute(
                    "update jobs set d=?,t1=? where id=? and repo=? and num=0 and kind='fix'
                     and st=? and t0=? and pr is ? and d=?",
                    rusqlite::params![expected, at, id, repo, state, created, pr, raw],
                )
                .map_err(storage)?;
            let exact = tx.query_row(
                "select exists(select 1 from jobs where id=? and repo=? and num=0 and kind='fix'
                 and st=? and t0=? and pr is ? and d=? and t1=?)",
                rusqlite::params![id, repo, state, created, pr, expected, at], |row| row.get::<_, bool>(0),
            ).map_err(storage)?;
            if changed != 1 || !exact || !enabled()? {
                return Err(conflict());
            }
        }
        tx.commit().map_err(storage)?;
        return Ok((id, false));
    }
    let count: i64 = tx.query_row(
        "select count(*) from jobs where json_extract(d,'$.api')=1 and st not in ('done','drop')",
        [], |row| row.get(0),
    ).map_err(storage)?;
    if count >= 20 {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "20 reports are already open, try again later".into(),
        ));
    }
    let url = if issue > 0 {
        format!("https://github.com/{repo}/issues/{issue}")
    } else {
        format!("https://github.com/{repo}")
    };
    let at = now();
    let raw = data.to_string();
    let changed = tx
        .execute(
            "insert into jobs(repo,num,kind,title,url,st,why,d,prio,t0,t1)
         values(?,?,'fix',?,?,'vet',?,?,-0.7,?,?)",
            rusqlite::params![repo, issue, title, url, why, raw, at, at],
        )
        .map_err(storage)?;
    let id = tx.last_insert_rowid();
    let exact = tx
        .query_row(
            "select exists(select 1 from jobs where id=? and repo=? and num=? and kind='fix'
         and title=? and url=? and st='vet' and why=? and d=? and pr is null
         and prio=-0.7 and t0=? and t1=?)",
            rusqlite::params![id, repo, issue, title, url, why, raw, at, at],
            |row| row.get::<_, bool>(0),
        )
        .map_err(storage)?;
    if changed != 1 || id <= 0 || !exact || !enabled()? {
        return Err(conflict());
    }
    tx.commit().map_err(storage)?;
    Ok((id, true))
}

fn rep(a: &Ax, proof: &access::Proof, b: &Value) -> Result<Value, (StatusCode, String)> {
    let bad = |m: &str| Err((StatusCode::BAD_REQUEST, m.to_string()));
    let Some(r) = rid(b["repo"].as_str().unwrap_or("")) else {
        return bad("repo must be owner/name");
    };
    let src: String = b["src"]
        .as_str()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || " ._-".contains(*c))
        .take(40)
        .collect::<String>()
        .trim()
        .to_string();
    if let Some(n) = b["issue"].as_i64() {
        if n <= 0 {
            return bad("issue must be a positive number");
        }
        let why = format!(
            "sent through the API{}",
            if src.is_empty() {
                String::new()
            } else {
                format!(" by {src}")
            }
        );
        let (id, new) = admit_report(
            &a.db,
            proof,
            &r,
            n,
            &format!("Issue #{n}"),
            &why,
            &json!({"api":1,"gi":true}),
        )?;
        if !new {
            return Ok(json!({"id":id,"new":false}));
        }
        a.flow("scout", "vet", &format!("{r}#{n}"));
        a.say(
            "scout",
            &format!("{r}#{n} sent through the API → Vet"),
            Some(id),
        );
        return Ok(json!({"id": id, "new": true}));
    }
    let ti: String = b["title"]
        .as_str()
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect();
    let bd = b["body"].as_str().unwrap_or("").trim().to_string();
    if ti.is_empty() || bd.is_empty() {
        return bad("title and body are required (or issue)");
    }
    let fp: String = b["fp"]
        .as_str()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    let wh: String = b["where"]
        .as_str()
        .unwrap_or("")
        .trim()
        .chars()
        .take(300)
        .collect();
    let lg = b["logs"].as_str().unwrap_or("").trim();
    let mut body = cut(&bd, 20000);
    if !wh.is_empty() {
        body.push_str(&format!("\n\nWhere: {wh}"));
    }
    if !lg.is_empty() {
        body.push_str(&format!("\n\nLogs:\n```\n{}\n```", cut(lg, 20000)));
    }
    let why = format!(
        "reported{}",
        if src.is_empty() {
            String::new()
        } else {
            format!(" by {src}")
        }
    );
    let data = json!({"api":1,"ext":{"src":if src.is_empty() {"an external tool".to_string()} else {src.clone()},"where":wh,"fp":fp},"title":ti,"body":body});
    let (id, new) = admit_report(&a.db, proof, &r, 0, &ti, &why, &data)?;
    if !new {
        return Ok(json!({"id":id,"new":false}));
    }
    a.flow("scout", "vet", &r);
    a.say(
        "scout",
        &format!(
            "{r} report {id} received{}: {ti}",
            if src.is_empty() {
                String::new()
            } else {
                format!(" from {src}")
            }
        ),
        Some(id),
    );
    Ok(json!({"id": id, "new": true}))
}

// Report tokens may submit reports but do not grant private source/review access.
fn repst(a: &Ax, id: i64) -> Option<Value> {
    let mut j=a.db.one("select id,repo,num,st,why,pr,t0,t1,json_extract(d,'$.acceptance_proof.ok') acceptance_ok from jobs where id=? and json_extract(d,'$.api')=1",pa![id])?;
    j["routing_models"] = json!(a
        .db
        .all(
            "select distinct json_extract(v,'$.model') model from kv where k like ? limit 32",
            pa![format!("routing:{id}:%")]
        )
        .iter()
        .filter_map(|r| r["model"].as_str().map(str::to_string))
        .collect::<Vec<_>>());
    Some(j)
}

fn repdetail(a: &Ax, id: i64) -> Option<Value> {
    let j = a.db.one(
        "select id,repo,num,st,why,pr,t0,t1 from jobs where id=? and json_extract(d,'$.api')=1",
        pa![id],
    )?;
    let pu = j["pr"].as_i64().map(|n| {
        format!(
            "https://github.com/{}/pull/{n}",
            j["repo"].as_str().unwrap_or("")
        )
    });
    let detail = a.db.jg(id).map(|j| j.d).unwrap_or(Value::Null);
    let lessons =
        a.db.all(
            "select v from kv where k like ?",
            pa![format!("lesson:{id}:%")],
        )
        .iter()
        .filter_map(|r| serde_json::from_str::<Value>(r["v"].as_str()?).ok())
        .collect::<Vec<_>>();
    let routing =
        a.db.all(
            "select v from kv where k like ?",
            pa![format!("routing:{id}:%")],
        )
        .iter()
        .filter_map(|r| serde_json::from_str::<Value>(r["v"].as_str()?).ok())
        .collect::<Vec<_>>();
    let evidence =
        crate::routing::evidence_summary(&routing, &detail, j["st"].as_str().unwrap_or(""));
    Some(
        json!({"evidence_summary":evidence,"requirements":{"base":detail["preflight"]["base"],"tools":detail["preflight"]["tools"],"min_sdk":detail["preflight"]["min_sdk"],"unresolved_dependencies":detail["preflight"]["unresolved_dependencies"]},"acceptance":detail["acceptance_proof"],"diff":detail["df"],"proof":detail["proof"],"result":detail["f"],"review":detail["last_review"],"lessons":lessons,"routing":routing,"id": j["id"], "repo": j["repo"], "issue": if j["num"].as_i64().unwrap_or(0) > 0 { j["num"].clone() } else { Value::Null }, "st": j["st"], "why": j["why"], "pr": pu, "t0": j["t0"], "t1": j["t1"]}),
    )
}

pub fn trk(v: &Value) -> Option<Value> {
    let s = |x: &Value| x.as_str().unwrap_or("").trim().to_string();
    if let Some(at) = v["attachments"].as_array().and_then(|x| x.first()) {
        let ti = s(&at["title"]);
        if ti.is_empty() {
            return None;
        }
        let mut b = format!("Error tracker alert from GlitchTip: {ti}");
        if !s(&at["text"]).is_empty() {
            b.push_str(&format!("\n\nCulprit: {}", s(&at["text"])));
        }
        for f in at["fields"].as_array().cloned().unwrap_or_default() {
            b.push_str(&format!("\n{}: {}", s(&f["title"]), s(&f["value"])));
        }
        let ln = s(&at["title_link"]);
        if !ln.is_empty() {
            b.push_str(&format!("\nLink: {ln}"));
        }
        return Some(
            json!({"title": ti, "body": b, "where": s(&at["text"]), "src": "GlitchTip", "fp": format!("gt:{ln}")}),
        );
    }
    let d = &v["data"];
    let e = if d["event"].is_object() {
        &d["event"]
    } else {
        &d["error"]
    };
    let i = &d["issue"];
    let ti = [s(&e["title"]), s(&i["title"])]
        .into_iter()
        .find(|x| !x.is_empty())?;
    let wh = [s(&e["culprit"]), s(&i["culprit"]), s(&e["location"])]
        .into_iter()
        .find(|x| !x.is_empty())
        .unwrap_or_default();
    let mut b = format!("Error tracker alert from Sentry: {ti}");
    if !wh.is_empty() {
        b.push_str(&format!("\n\nCulprit: {wh}"));
    }
    let msg = [s(&e["message"]), s(&e["logentry"]["formatted"])]
        .into_iter()
        .find(|x| !x.is_empty())
        .unwrap_or_default();
    if !msg.is_empty() && msg != ti {
        b.push_str(&format!("\nMessage: {msg}"));
    }
    for (k, n) in [
        ("release", "Release"),
        ("environment", "Environment"),
        ("platform", "Platform"),
    ] {
        if !s(&e[k]).is_empty() {
            b.push_str(&format!("\n{n}: {}", s(&e[k])));
        }
    }
    let mut st = String::new();
    for x in e["exception"]["values"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        st.push_str(&format!("\n{}: {}", s(&x["type"]), s(&x["value"])));
        let fr = x["stacktrace"]["frames"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let ap: Vec<&Value> = fr
            .iter()
            .filter(|f| f["in_app"].as_bool().unwrap_or(false))
            .collect();
        let fs: Vec<&Value> = if ap.is_empty() {
            fr.iter().collect()
        } else {
            ap
        };
        for f in fs.iter().rev().take(15) {
            st.push_str(&format!(
                "\n  at {} ({}:{})",
                s(&f["function"]),
                [s(&f["filename"]), s(&f["abs_path"]), s(&f["module"])]
                    .into_iter()
                    .find(|x| !x.is_empty())
                    .unwrap_or_default(),
                f["lineno"]
                    .as_i64()
                    .map(|n| n.to_string())
                    .unwrap_or_default()
            ));
        }
    }
    if st.is_empty() && i["metadata"].is_object() {
        let m = &i["metadata"];
        st = format!(
            "\n{}: {} in {} ({})",
            s(&m["type"]),
            s(&m["value"]),
            s(&m["function"]),
            s(&m["filename"])
        );
    }
    let ln = [s(&e["web_url"]), s(&i["web_url"]), s(&i["permalink"])]
        .into_iter()
        .find(|x| !x.is_empty())
        .unwrap_or_default();
    if !ln.is_empty() {
        b.push_str(&format!("\nLink: {ln}"));
    }
    let id = [
        s(&i["id"]),
        s(&e["issue_id"]),
        s(&e["groupID"]),
        e["issue_id"]
            .as_i64()
            .map(|n| n.to_string())
            .unwrap_or_default(),
        i["id"].as_i64().map(|n| n.to_string()).unwrap_or_default(),
    ]
    .into_iter()
    .find(|x| !x.is_empty())
    .unwrap_or_else(|| ti.clone());
    Some(
        json!({"title": ti, "body": b, "where": wh, "logs": st.trim(), "src": "Sentry", "fp": format!("sentry:{id}")}),
    )
}

async fn hook(a: &Ax, q: &str, hd: &HeaderMap, b: Body) -> Response<Body> {
    let Some(proof) = access::hook(&a.db, hd, q) else {
        return er(
            StatusCode::UNAUTHORIZED,
            "missing or wrong key (Settings → Error trackers)",
        );
    };
    let Ok(Some(repo)) = access::parameter(q, "repo") else {
        return er(StatusCode::BAD_REQUEST, "expected one repository");
    };
    let Ok(by) = to_bytes(b, 1 << 20).await else {
        return er(StatusCode::PAYLOAD_TOO_LARGE, "body larger than 1 MB");
    };
    let Some(v) = access::report(&by) else {
        return er(
            StatusCode::BAD_REQUEST,
            "body must be an unambiguous JSON object",
        );
    };
    if v["action"]
        .as_str()
        .is_some_and(|x| !matches!(x, "created" | "triggered"))
    {
        return js(json!({"ok": true, "skip": "action"}));
    }
    let Some(mut r) = trk(&v) else {
        return js(json!({"ok": true, "skip": "no error in payload"}));
    };
    r["repo"] = json!(repo.replace("%2F", "/").replace("%2f", "/"));
    match rep(a, &proof, &r) {
        Ok(x) => js(x),
        Err((c, e)) => er(c, &e),
    }
}

async fn v1(a: &Ax, m: &Method, p: &str, q: &str, hd: &HeaderMap, b: Body) -> Response<Body> {
    if !access::inbound(a) && m == Method::POST && matches!(p, "/v1/report" | "/v1/hook") {
        return er(StatusCode::FORBIDDEN, "inbound reports disabled");
    }
    if m == Method::POST && p == "/v1/hook" {
        return hook(a, q, hd, b).await;
    }
    let Some(proof) = access::api(&a.db, hd) else {
        return er(
            StatusCode::UNAUTHORIZED,
            "missing or wrong API token (Settings → API)",
        );
    };
    match (m.as_str(), p) {
        ("POST", "/v1/report") => {
            let Ok(by) = to_bytes(b, 1 << 20).await else {
                return er(StatusCode::PAYLOAD_TOO_LARGE, "body larger than 1 MB");
            };
            let Some(v) = access::report(&by) else {
                return er(
                    StatusCode::BAD_REQUEST,
                    "body must be an unambiguous JSON object",
                );
            };
            match rep(a, &proof, &v) {
                Ok(r) => js(r),
                Err((c, e)) => er(c, &e),
            }
        }
        ("GET", "/v1/report") => match access::parameter(q, "id")
            .ok()
            .flatten()
            .and_then(|id| id.parse().ok())
            .and_then(|id| repst(a, id))
        {
            Some(v) => js(v),
            None => er(StatusCode::NOT_FOUND, "no report with this id"),
        },
        ("GET", "/v1/reports") => js(json!(a
            .db
            .all(
                "select id from jobs where json_extract(d,'$.api')=1 order by id desc limit 50",
                pa![]
            )
            .iter()
            .filter_map(|x| repst(a, x["id"].as_i64().unwrap_or(0)))
            .collect::<Vec<_>>())),
        ("GET", "/v1/repos") => js(json!(a
            .db
            .all("select full from rp where on_=1 order by full", pa![])
            .iter()
            .filter_map(|x| x["full"].as_str().map(String::from))
            .collect::<Vec<_>>())),
        _ => er(StatusCode::NOT_FOUND, "unknown endpoint"),
    }
}

type DashboardSender = tokio::sync::watch::Sender<Option<Message>>;

/// One lazily started producer per office, not per authenticated socket.
/// The weak slot keeps neither a task nor the last private snapshot alive
/// after the final subscriber disconnects.
#[derive(Default)]
pub(crate) struct DashboardStream {
    sender: std::sync::Mutex<std::sync::Weak<DashboardSender>>,
}

impl DashboardStream {
    fn subscribe(&self, a: &Ax) -> tokio::sync::watch::Receiver<Option<Message>> {
        let mut slot = self.sender.lock().unwrap();
        if let Some(sender) = slot.upgrade() {
            return sender.subscribe();
        }
        let (sender, receiver) = tokio::sync::watch::channel(None);
        let sender = std::sync::Arc::new(sender);
        *slot = std::sync::Arc::downgrade(&sender);
        tokio::spawn(dashboard_frames(a.clone(), sender));
        receiver
    }

    fn retire_if_idle(&self, sender: &DashboardSender) -> bool {
        // Serialize retirement with subscription: a reconnect that wins this
        // lock joins the current producer; one after retirement starts a new one.
        let mut slot = self.sender.lock().unwrap();
        if sender.receiver_count() != 0 {
            return false;
        }
        *slot = std::sync::Weak::new();
        true
    }
}

// The SQLite change counter is connection-relative. It only detects commits
// from other connections, so it supplements (never replaces) CHG and the
// periodic rebuild for clock-derived state and missed in-process events.
fn dashboard_data_version(db: &crate::db::Db, wait_for_snapshot: bool) -> Option<i64> {
    let conn = if wait_for_snapshot {
        // Already on the blocking snapshot executor. Do not lose the
        // change baseline just because another database user holds the lock.
        db.0.lock().ok()?
    } else {
        // Background probes must not queue behind a busy database.
        db.0.try_lock().ok()?
    };
    conn.pragma_query_value(None, "data_version", |row| row.get(0))
        .ok()
}

async fn dashboard_external_change(a: &Ax, previous: Option<i64>) {
    let Some(previous) = previous else {
        std::future::pending::<()>().await;
        return;
    };
    let period = std::time::Duration::from_millis(250);
    let mut probe = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        probe.tick().await;
        let office = a.clone();
        let observed =
            tokio::task::spawn_blocking(move || dashboard_data_version(&office.db, false))
                .await
                .ok()
                .flatten();
        if observed.is_some_and(|version| version != previous) {
            return;
        }
    }
}

async fn dashboard_frames(a: Ax, sender: std::sync::Arc<DashboardSender>) {
    let mut last = String::new();
    let quit = a.quit.notified();
    tokio::pin!(quit);
    quit.as_mut().enable();
    loop {
        if a.dashboard_stream.retire_if_idle(&sender) {
            return;
        }
        // Subscribe before building the snapshot so changes during its SQLite
        // reads cannot be lost. Retain the former debounce and clock fallback.
        let n = crate::app::CHG.notified();
        tokio::pin!(n);
        n.as_mut().enable();
        let office = a.clone();
        let result = tokio::task::spawn_blocking(move || {
            // Observe before reading state, so an external commit during the
            // snapshot is not silently treated as already represented.
            let version = dashboard_data_version(&office.db, true);
            let mut value = match try_state(&office) {
                Ok(value) => value,
                Err(error) => {
                    eprintln!("dashboard state snapshot read failed: {error}");
                    return Err(error);
                }
            };
            value["t"] = json!(0);
            let comparison = value.to_string();
            let frame = if comparison != last {
                value["t"] = json!(now());
                Some(Message::Text(value.to_string().into()))
            } else {
                None
            };
            Ok((comparison, frame, version))
        })
        .await;
        let Ok(Ok((comparison, frame, version))) = result else {
            // Dropping the producer closes its receivers; reconnect can retry.
            return;
        };
        last = comparison;
        if let Some(frame) = frame {
            let _ = sender.send_replace(Some(frame));
        }
        tokio::select! {
            _ = &mut quit => return,
            _ = sender.closed() => {},
            _ = &mut n => tokio::time::sleep(std::time::Duration::from_millis(200)).await,
            _ = dashboard_external_change(&a, version) => {},
            _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {},
        }
    }
}

async fn ws(
    a: Ax,
    mut s: WebSocket,
    session: crate::session::Session,
    tunnel: Option<tokio::sync::watch::Receiver<bool>>,
) {
    use std::time::Duration;
    let active = || session.active(&a.db) && tunnel.as_ref().is_none_or(auth::tunnel_online);
    if !active() {
        return;
    }
    let quit = a.quit.notified();
    tokio::pin!(quit);
    quit.as_mut().enable();
    let mut frames = a.dashboard_stream.subscribe(&a);
    let mut check = tokio::time::interval(Duration::from_secs(1));
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        // Release the watch borrow before network I/O. Only the in-flight
        // frame can outlive the session check that authorized it.
        let frame = frames.borrow_and_update().clone();
        if let Some(frame) = frame {
            if !active() {
                return;
            }
            tokio::select! {
                result = tokio::time::timeout(Duration::from_secs(5), s.send(frame)) => {
                    if !matches!(result, Ok(Ok(()))) { return; }
                },
                _ = &mut quit => return,
            }
        }
        loop {
            tokio::select! {
                result = frames.changed() => {
                    if result.is_err() { return; }
                    break;
                },
                _ = check.tick() => if !active() { return; },
                m = s.recv() => {
                    if !matches!(m, Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Text(_) | Message::Binary(_)))) {
                        return;
                    }
                },
                _ = &mut quit => return,
            }
        }
    }
}

fn rid(s: &str) -> Option<String> {
    let s = s
        .trim()
        .trim_start_matches("https://github.com/")
        .trim_end_matches('/')
        .trim_end_matches(".git");
    if crate::repository::valid_name(s) {
        Some(s.to_string())
    } else {
        None
    }
}

fn branch_update_matches_pr(update: &Value, head: &Value, base: &Value) -> bool {
    let same_sha = |left: &Value, right: &Value| {
        left.as_str()
            .is_some_and(|sha| !sha.is_empty() && right.as_str() == Some(sha))
    };
    match update["status"].as_str() {
        Some("attempted" | "accepted" | "uncertain" | "error" | "blocked") => {
            same_sha(&update["head"], head)
        }
        Some("observed") => same_sha(&update["observed_head"], head),
        // Legacy success records did not include the observed HEAD.
        Some("updated") => same_sha(&update["head"], head) || same_sha(&update["base"], base),
        _ => false,
    }
}

fn steward_report(a: &Ax, repo: &str) -> Value {
    let mut report = a.db.kg(&format!("steward:{repo}"));
    if !report.is_object() {
        return report;
    }
    let jobs = a.db.all(
        "select id,st,t0,t1,why,d,pr from jobs where repo=? and kind='mergecheck' and (st not in ('done','drop') or t0>=?) order by id desc",
        pa![repo.to_string(), now() - 90 * 86_400_000],
    );
    let at = now();
    let active: Vec<_> = jobs
        .iter()
        .filter(|j| !matches!(j["st"].as_str(), Some("done" | "drop")))
        .collect();
    if let Some(prs) = report["prs"].as_array_mut() {
        for pr in prs {
            let number = pr["number"].as_i64().unwrap_or(0);
            let latest = jobs.iter().find(|j| j["pr"].as_i64() == Some(number));
            pr["recheck"] = latest.map(|job| {
                let expected_head = job["d"]["expected_head"].as_str().unwrap_or("");
                let expected_base = job["d"]["expected_base"].as_str().unwrap_or("");
                let started_at = job["t0"].as_i64().unwrap_or(at);
                let age_ms = if matches!(job["st"].as_str(), Some("done" | "drop")) {
                    job["t1"]
                        .as_i64()
                        .filter(|updated| *updated > 0)
                        .map(|updated| updated.saturating_sub(started_at))
                        .unwrap_or_else(|| at.saturating_sub(started_at))
                } else {
                    at.saturating_sub(started_at)
                };
                json!({
                    "id":job["id"], "state":job["st"], "started_at":job["t0"], "updated_at":job["t1"],
                    "age_ms":age_ms, "why":job["why"],
                    "expected_head":expected_head, "expected_base":expected_base,
                    "matches_head":expected_head == pr["head_sha"].as_str().unwrap_or(""),
                    "matches_base":expected_base == pr["base_sha"].as_str().unwrap_or("")
                })
            }).unwrap_or(Value::Null);
            let update = a.db.kg(&format!("steward:update:{repo}#{number}"));
            let blocked = a.db.kg(&format!("steward:update_blocked:{repo}#{number}"));
            let matches =
                |record: &Value| branch_update_matches_pr(record, &pr["head_sha"], &pr["base_sha"]);
            pr["branch_update"] = if matches(&update) {
                update
            } else if matches(&blocked) {
                blocked
            } else {
                Value::Null
            };
        }
    }
    report["queue"] = json!({
        "pending_rechecks":active.len(),
        "oldest_age_ms":active.iter().map(|j| at.saturating_sub(j["t0"].as_i64().unwrap_or(at))).max().unwrap_or(0)
    });
    report
}

#[cfg(test)]
pub(crate) async fn api_for_test(a: &Ax, path: &str) -> StatusCode {
    api(a, &Method::GET, path, "", Value::Null).await.status()
}

#[cfg(test)]
pub(crate) async fn repository_for_test(a: &Ax, body: Value) -> (StatusCode, Value) {
    let response = api(a, &Method::POST, "/api/repo", "", body).await;
    let status = response.status();
    let raw = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&raw).unwrap())
}

fn cost_response(a: &Ax) -> Response<Body> {
    match try_costs(a) {
        Ok(value) => js(value),
        Err(error) => {
            eprintln!("cost report read failed: {error}");
            er(
                StatusCode::SERVICE_UNAVAILABLE,
                "cost report is temporarily unavailable",
            )
        }
    }
}

fn state_response(a: &Ax) -> Response<Body> {
    match try_state(a) {
        Ok(value) => js(value),
        Err(error) => {
            eprintln!("state snapshot read failed: {error}");
            er(
                StatusCode::SERVICE_UNAVAILABLE,
                "state is temporarily unavailable",
            )
        }
    }
}

/// Routes authenticated application commands, including safe manual updates.
async fn api(a: &Ax, m: &Method, p: &str, q: &str, b: Value) -> Response<Body> {
    let qv = |k: &str| {
        q.split('&')
            .find_map(|x| x.strip_prefix(&format!("{k}=")))
            .unwrap_or("")
            .to_string()
    };
    match (m.as_str(), p) {
        ("GET", "/api/state") => {
            let office = a.clone();
            match tokio::task::spawn_blocking(move || state_response(&office)).await {
                Ok(response) => response,
                Err(error) => {
                    eprintln!("state snapshot task failed: {error}");
                    er(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "state is temporarily unavailable",
                    )
                }
            }
        }
        ("GET", "/api/cfg") => cfg_response(a),
        ("GET", "/api/actions") => match crate::actions::status(&a.db, &qv("repo")) {
            Ok(value) => js(value),
            Err(crate::github_http::Error::Revoked) => {
                er(StatusCode::FORBIDDEN, "repository not authorized")
            }
            Err(_) => er(
                StatusCode::SERVICE_UNAVAILABLE,
                "Actions inventory unavailable",
            ),
        },
        ("GET", "/api/check") => js(checks(a).await),
        ("GET", "/api/queue") => match crate::pipe::queue_explain(a, 50) {
            Ok(value) => js(value),
            Err(_) => er(
                StatusCode::SERVICE_UNAVAILABLE,
                "queue could not be read; retry when the database recovers",
            ),
        },
        ("GET", "/api/failures") => js(json!({
            "jobs": a.db.all(
                "select id,repo,kind,title,why,t1, json_extract(d,'$.failure.stage') stage, json_extract(d,'$.failure.exit_code') exit_code from jobs where st='drop' and coalesce(why,'') not in ('dropped by the owner','repository removed') order by t1 desc limit 80",
                pa![],
            ),
            "blocked": crate::hunt_health::blocked_repos(a),
        })),
        ("GET", "/api/report") => match repdetail(a, qv("id").parse().unwrap_or(0)) {
            Some(value) => js(value),
            None => er(StatusCode::NOT_FOUND, "no report with this id"),
        },
        ("GET", "/api/job") => {
            let id: i64 = qv("id").parse().unwrap_or(0);
            // F08.2: one strict read (`try_jg`: single row, typed columns,
            // object `d` without duplicate keys). A read failure is 503,
            // never "no such job" or "no decision".
            let job = match a.db.try_jg(id) {
                Ok(job) => job,
                Err(_) => {
                    return er(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "job could not be read; retry when the database recovers",
                    )
                }
            };
            let rows: Vec<Value> = job
                .into_iter()
                .map(|job| {
                    json!({"id": job.id, "repo": job.repo, "num": job.num, "kind": job.kind,
                        "revision": crate::pipe::approval::revision(&job),
                        "title": job.title, "url": job.url, "st": job.st, "why": job.why,
                        "d": job.d, "pr": job.pr, "t0": job.t0})
                })
                .collect();
            match rows.as_slice() {
                [j] => {
                    let (route, route_status) = match j["d"].get("adaptive_route") {
                        None | Some(Value::Null) => (Value::Null, "none"),
                        Some(r) if r.is_object() && r["model"].is_string() => {
                            (r.clone(), "recorded")
                        }
                        Some(_) => {
                            return er(
                                StatusCode::SERVICE_UNAVAILABLE,
                                "adaptive route record is unreadable",
                            )
                        }
                    };
                    js(
                        json!({"id": j["id"], "repo": j["repo"], "num": j["num"], "kind": j["kind"], "work_class": work_class(j), "title": j["title"], "url": j["url"], "st": j["st"], "why": j["why"], "schedule": a.db.one("select manual_priority,retry_after,retry_reason from job_schedule where job=?",pa![id]), "adaptive_route": route, "adaptive_route_status": route_status, "schedule_editable": j["st"]=="ready" && j["kind"]=="fix" && j["d"]["rs"]!=true && j["d"]["rp"]!=true && !a.lk.lock().unwrap().contains(&id), "dependencies": a.db.all("select d.prerequisite,j.st,p.st pr_state from job_dependencies d left join jobs j on j.id=d.prerequisite left join prs p on p.repo=j.repo and p.num=j.pr where d.job=? order by d.prerequisite",pa![id]), "failure": j["d"]["failure"], "pt": j["d"]["pt"], "pb": j["d"]["pb"], "df": j["d"]["df"], "revision": j["revision"], "proof": j["d"]["proof"], "known": j["d"]["known"], "h": j["d"]["h"], "ext": external_job_source(j), "cost": a.db.one("select sum(case when sub=0 then usd end) usd, sum(case when sub=1 then usd end) val, sum(tin+tcw+tcr) ti, sum(tout) tou, count(*) n from cost where job=?", pa![id]), "ev": a.db.all("select t,w,m from ev where j=? order by id desc limit 80", pa![id])}),
                    )
                }
                _ => er(StatusCode::NOT_FOUND, "no such job"),
            }
        }
        ("POST", "/api/act") => {
            let id = b["id"].as_i64().unwrap_or(0);
            match b["a"].as_str().unwrap_or("") {
                "schedule" => {
                    let priority = if b["priority"].is_null() {
                        None
                    } else {
                        match b["priority"].as_i64().filter(|p| (0..=3).contains(p)) {
                            Some(p) => Some(p),
                            None => {
                                return er(StatusCode::BAD_REQUEST, "priority must be 0–3 or null")
                            }
                        }
                    };
                    let Some(dependencies) = b["dependencies"].as_array().and_then(|rows| {
                        rows.iter().map(Value::as_i64).collect::<Option<Vec<_>>>()
                    }) else {
                        return er(
                            StatusCode::BAD_REQUEST,
                            "dependencies must be an array of job ids",
                        );
                    };
                    let result = {
                        let _transition = a.update_transition.lock().unwrap();
                        if a.lk.lock().unwrap().contains(&id)
                            || a.drain.load(std::sync::atomic::Ordering::SeqCst)
                        {
                            return er(
                                StatusCode::CONFLICT,
                                "job already assigned or office draining",
                            );
                        }
                        a.db.set_job_schedule(id, priority, &dependencies)
                    };
                    if let Err(error) = result {
                        eprintln!("job schedule {id}: {error}");
                        return er(
                            StatusCode::CONFLICT,
                            "invalid job, dependencies, cycle, or scheduling database unavailable",
                        );
                    }
                    a.sw.notify_one();
                }
                "reset-hunt" => {
                    let repo = b["repo"].as_str().unwrap_or("");
                    if a.db.n(
                        "select count(*) from rp where full=?",
                        pa![repo.to_string()],
                    ) != 1
                    {
                        return er(StatusCode::BAD_REQUEST, "unknown repository");
                    }
                    if crate::hunt_health::reset(a, repo).is_err() {
                        return er(StatusCode::CONFLICT, "Hunter reset was not saved");
                    }
                }
                "pause" => {
                    let Some(on) = b["on"].as_bool() else {
                        return er(StatusCode::BAD_REQUEST, "pause requires a boolean");
                    };
                    let _transition = a.update_transition.lock().unwrap();
                    if let Err(error) = a.db.try_ks("man", &json!(on)) {
                        eprintln!("office pause: {error}");
                        return er(StatusCode::CONFLICT, "office pause was not saved");
                    }
                    a.lv.lock().unwrap().o.man = on;
                    a.say(
                        "scout",
                        if on {
                            "office paused"
                        } else {
                            "office resumed"
                        },
                        None,
                    );
                }
                "hold" => {
                    let w = b["w"].as_str().unwrap_or("");
                    let Some(on) = b["on"].as_bool() else {
                        return er(StatusCode::BAD_REQUEST, "hold requires a boolean");
                    };
                    if !WS.contains(&w) {
                        return er(StatusCode::BAD_REQUEST, "unknown agent");
                    }
                    let _transition = a.update_transition.lock().unwrap();
                    if let Err(error) = a.db.try_update_agent_hold(w, on) {
                        eprintln!("agent hold {w}: {error}");
                        return er(StatusCode::CONFLICT, "agent hold was not saved");
                    }
                    if let Some(x) = a.lv.lock().unwrap().w.get_mut(w) {
                        x.hold = on;
                    }
                }
                "drop" | "approve" => {
                    let _transition = a.update_transition.lock().unwrap();
                    if a.drain.load(std::sync::atomic::Ordering::SeqCst) {
                        return er(StatusCode::CONFLICT, "update is in progress");
                    }
                    let approve = b["a"] == "approve";
                    if a.vtk.lock().unwrap().contains(&id) {
                        return er(StatusCode::CONFLICT, "Vet is processing this job");
                    }
                    let assigned = a.lk.lock().unwrap().contains(&id);
                    if owner_job_transition(&a.db, id, approve, assigned, &b).is_err() {
                        return er(StatusCode::CONFLICT, "job transition was not saved");
                    }
                    if approve {
                        // Only a committed owner decision may interrupt lane coalescing.
                        a.approval_wake.notify_waiters();
                    }
                    a.sw.notify_one();
                }
                "requeue" => match crate::drop_recovery::retry_manual(a, id).await {
                    Ok(true) => {}
                    Ok(false) => {
                        return er(StatusCode::CONFLICT, "Job alterado durante a recuperação");
                    }
                    Err(reason) => return er(StatusCode::CONFLICT, &reason),
                },
                _ => return er(StatusCode::BAD_REQUEST, "unknown action"),
            }
            state_response(a)
        }
        ("POST", "/api/repo") => {
            let op = b["op"].as_str().unwrap_or("");
            let Some(r) = rid(b["full"].as_str().unwrap_or("")) else {
                return er(StatusCode::BAD_REQUEST, "use owner/name");
            };
            match op {
                "add" => {
                    let (identity, c, s) = if let Some(profile) = &a.coordinator {
                        let Ok(remote) =
                            crate::repository::detection::identity(&a.db, profile, &r).await
                        else {
                            return er(StatusCode::FORBIDDEN, "repository ownership not confirmed");
                        };
                        (remote, String::new(), String::new())
                    } else {
                        let Ok(remote) = crate::gh::verify_owned_repository(&r).await else {
                            return er(StatusCode::FORBIDDEN, "repository ownership not confirmed");
                        };
                        let (c, s) = crate::gh::detect(&remote.full).await;
                        (remote, c, s)
                    };
                    let r = &identity.full;
                    let pin = a.coordinator.as_ref().map(|profile| (profile, &identity));
                    if add_inactive_repo(&a.db, r, &c, &s, pin).is_err() {
                        return er(StatusCode::CONFLICT, "repository was not added");
                    }
                    a.sw.notify_one();
                    cfg_json_response(a, json!({"full": r, "ci": c, "setup": s}))
                }
                "set" => {
                    let mut approval = None;
                    if let Some(enabled) = b.get("on_") {
                        match (enabled.as_bool(), enabled.as_i64()) {
                            (Some(false), _) | (_, Some(0)) => {}
                            (Some(true), _) | (_, Some(1)) => {
                                let Ok(verified) = crate::repository::activation(&a.db, &r).await
                                else {
                                    return er(
                                        StatusCode::FORBIDDEN,
                                        "repository ownership not confirmed",
                                    );
                                };
                                approval = Some(verified);
                            }
                            _ => {
                                return er(StatusCode::BAD_REQUEST, "invalid repository activation")
                            }
                        }
                    }
                    // Never move a repository between worker containers while
                    // one of its jobs is running. The check and the write share
                    // the admission mutex, so no job can be admitted in between.
                    enum Saved {
                        Ok,
                        Busy,
                        Failed,
                    }
                    let saved = with_update_transition(a, || {
                        let changes_trust = b["trust"].as_str().is_some_and(|t| {
                            crate::sh::repo_trust(a, &r).map_or(true, |current| current != t)
                        });
                        if changes_trust
                            && a.act
                                .lock()
                                .unwrap()
                                .iter()
                                .any(|e| e.split_once(' ').is_some_and(|(repo, _)| repo == r))
                        {
                            return Saved::Busy;
                        }
                        if save_repo_settings(&a.db, &r, &b, approval.as_ref()).is_ok() {
                            Saved::Ok
                        } else {
                            Saved::Failed
                        }
                    });
                    match saved {
                        Saved::Ok => {}
                        Saved::Busy => {
                            return er(
                                StatusCode::CONFLICT,
                                "trust cannot change while a job of this repository is running",
                            )
                        }
                        Saved::Failed => {
                            return er(StatusCode::CONFLICT, "repository settings were not saved")
                        }
                    }
                    a.sw.notify_one();
                    a.steward_wake.notify_one();
                    cfg_response(a)
                }
                "detect" => {
                    if let Some(profile) = &a.coordinator {
                        return match crate::repository::detection::preview(&a.db, profile, &r, &b)
                            .await
                        {
                            Ok(suggestion) => js(suggestion),
                            Err(_) => er(
                                StatusCode::FORBIDDEN,
                                "Repository or source not confirmed. Reload before trying again.",
                            ),
                        };
                    }
                    let Ok(identity) = crate::gh::verify_owned_repository(&r).await else {
                        return er(StatusCode::FORBIDDEN, "repository ownership not confirmed");
                    };
                    let (c, s) = crate::gh::detect(&identity.full).await;
                    js(json!({"ci": c, "setup": s}))
                }
                "del" => {
                    let _transition = a.update_transition.lock().unwrap();
                    if !repository_removal_idle(a, &r) {
                        return er(StatusCode::CONFLICT, "wait for repository work to finish");
                    }
                    if remove_repository(&a.db, &r).is_err() {
                        return er(StatusCode::CONFLICT, "repository was not removed");
                    }
                    cfg_response(a)
                }
                _ => er(StatusCode::BAD_REQUEST, "unknown op"),
            }
        }
        ("POST", "/api/host") => {
            let op = b["op"].as_str().unwrap_or("");
            let id = b["id"].as_str().unwrap_or("").trim().to_string();
            if !regex::Regex::new(r"^[A-Za-z0-9._-]{1,40}$")
                .unwrap()
                .is_match(&id)
            {
                return er(StatusCode::BAD_REQUEST, "name: letters, digits, . _ - only");
            }
            if crate::net::reserved_host_id(&id) && op != "del" {
                return er(StatusCode::BAD_REQUEST, "gh and an are reserved host IDs");
            }
            match op {
                "add" | "set" => {
                    let ssh = if id == "local" {
                        String::new()
                    } else {
                        b["ssh"].as_str().unwrap_or(&id).trim().to_string()
                    };
                    if !ssh.is_empty()
                        && !regex::Regex::new(r"^[A-Za-z0-9._@-]{1,100}$")
                            .unwrap()
                            .is_match(&ssh)
                    {
                        return er(
                            StatusCode::BAD_REQUEST,
                            "ssh: use a host alias from ~/.ssh/config or user@host",
                        );
                    }
                    let dk = b["dk"].as_bool().unwrap_or(false);
                    if a.coordinator.is_some() {
                        let invalid_ssh = b.get("ssh").is_some_and(|s| s.as_str() != Some(""));
                        let invalid_raw = b.get("raw").is_some_and(|v| v.as_bool() != Some(false));
                        if id != "local"
                            || !dk
                            || invalid_ssh
                            || invalid_raw
                            || b.get("on").is_some_and(|v| !v.is_boolean())
                        {
                            return er(
                                StatusCode::BAD_REQUEST,
                                "private workers require local Docker",
                            );
                        }
                        if b["on"] != false && crate::sh::private::approved(a).is_err() {
                            return er(
                                StatusCode::CONFLICT,
                                "a pinned worker with current signed approval is required",
                            );
                        }
                    }
                    if !dk && !b["raw"].as_bool().unwrap_or(false) {
                        return er(StatusCode::BAD_REQUEST, "without Docker the workers run repository code directly on this machine; confirm that first");
                    }
                    let no = crate::sh::head(b["no"].as_str().unwrap_or("").trim(), 2000);
                    let requested = HostRecord {
                        id: id.clone(),
                        ssh,
                        dk: dk as i64,
                        ln: b["ln"].as_i64().unwrap_or(1).clamp(1, 8),
                        ci: b["ci"].as_i64().unwrap_or(1).clamp(1, 8),
                        gb: b["gb"].as_i64().unwrap_or(50).clamp(5, 10000),
                        raw: (!dk) as i64,
                        on: b["on"].as_bool().unwrap_or(true) as i64,
                        t0: now(),
                        no,
                        cpu: b["cpu"].as_i64().unwrap_or(0).clamp(0, 256),
                        trust: match b["trust"].as_str().unwrap_or("any") {
                            t @ ("any" | "trusted" | "untrusted") => t.to_string(),
                            _ => {
                                return er(
                                    StatusCode::BAD_REQUEST,
                                    "trust: any, trusted or untrusted",
                                )
                            }
                        },
                    };
                    let (host, mut setup_guard) = {
                        let _transition = a.update_transition.lock().unwrap();
                        if a.drain.load(std::sync::atomic::Ordering::SeqCst)
                            || !a.act.lock().unwrap().is_empty()
                            || !a.cache_maintenance.lock().unwrap().is_empty()
                        {
                            return er(StatusCode::CONFLICT,"wait until active workers and maintenance finish before changing machines");
                        }
                        let Some(setup_guard) = HostSetupGuard::claim(a, &id) else {
                            return er(
                                StatusCode::CONFLICT,
                                "machine setup is already in progress",
                            );
                        };
                        match save_host_config(&a.db, requested) {
                            Ok(host) => {
                                crate::net::forget_host(a, &id);
                                a.host_ens.lock().unwrap().remove(&id);
                                (host, setup_guard)
                            }
                            Err(error) => {
                                eprintln!("host configuration persistence failed: {error}");
                                return er(
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    "could not save machine",
                                );
                            }
                        }
                    };
                    match crate::sh::ensure_configured_for_setup(a, &host.worker_config()).await {
                        Ok(()) => {
                            let finalized = {
                                let _transition = a.update_transition.lock().unwrap();
                                complete_host_setup(&a.db, &host).map(|()| {
                                    if host.dk == 1 && (a.coordinator.is_none() || host.on == 1) {
                                        a.host_ens
                                            .lock()
                                            .unwrap()
                                            .insert(host.id.clone(), host.worker_config());
                                    }
                                })
                            };
                            if let Err(error) = finalized {
                                eprintln!("host readiness persistence failed: {error}");
                                if !matches!(
                                    a.db.try_n(
                                        "select exists(select 1 from kv where k=?)",
                                        pa![host_setup_key(&host.id)],
                                    ),
                                    Ok(1)
                                ) {
                                    setup_guard.retain_after_unconfirmed_recovery();
                                }
                                return er(
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    "machine readiness could not be confirmed; verify before retrying",
                                );
                            }
                            a.lv.lock()
                                .unwrap()
                                .o
                                .net
                                .insert(host.id.clone(), a.coordinator.is_none() || host.on == 1);
                            cfg_json_response(a, json!({"ok": true}))
                        }
                        Err(m) => cfg_json_response(a, json!({"ok": false, "m": m})),
                    }
                }
                "del" => {
                    {
                        let _transition = a.update_transition.lock().unwrap();
                        if a.drain.load(std::sync::atomic::Ordering::SeqCst)
                            || !a.act.lock().unwrap().is_empty()
                            || !a.cache_maintenance.lock().unwrap().is_empty()
                            || a.host_setup.lock().unwrap().contains(&id)
                        {
                            return er(StatusCode::CONFLICT,"wait until active workers and maintenance finish before removing machines");
                        }
                        if let Err(error) = remove_host_config(&a.db, &id) {
                            eprintln!("host configuration removal failed: {error}");
                            return er(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                "could not remove machine",
                            );
                        }
                        a.host_ens.lock().unwrap().remove(&id);
                        crate::net::forget_host(a, &id);
                    }
                    cfg_response(a)
                }
                _ => er(StatusCode::BAD_REQUEST, "unknown op"),
            }
        }
        ("POST", "/api/set") => {
            if sets(a, &b).is_err() {
                return er(StatusCode::CONFLICT, "settings were not saved");
            }
            if b["test"].as_bool().unwrap_or(false) {
                crate::ntf::send(a, "ApolloOffice", "Test notification", 3).await;
            }
            if let Some(x) = b["auto"].as_bool() {
                let _ = crate::sys::autostart(x, &a.me, &a.dd, a.port);
            }
            cfg_response(a)
        }
        ("POST", "/api/prov") => {
            let id = b["id"].as_str().unwrap_or("");
            if crate::prov::pv(id).is_none() {
                return er(StatusCode::BAD_REQUEST, "unknown provider");
            }
            if !crate::vault::accepts(id, "") {
                return er(StatusCode::BAD_REQUEST, "this provider has no API key");
            }
            let Some(key) = b["key"].as_str().filter(|v| crate::vault::accepts(id, v)) else {
                return er(StatusCode::BAD_REQUEST, "invalid provider credential");
            };
            if let Err(e) = crate::vault::put(a, id, key) {
                return er(StatusCode::INTERNAL_SERVER_ERROR, &e);
            }
            cfg_response(a)
        }
        ("GET", "/api/models") => match crate::prov::models(a, &qv("p")).await {
            Ok(v) => js(json!({"ms": v})),
            Err(e) => js(json!({"ms": [], "error": e})),
        },
        ("POST", "/api/test") => {
            let md = b["md"].as_str().unwrap_or("").to_string();
            match crate::prov::test(a, &md).await {
                Ok(t) => js(json!({"ok": true, "m": t})),
                Err(e) => js(json!({"ok": false, "m": crate::wk::errm(&e)})),
            }
        }
        ("GET", "/api/steward") => js(json!({
            "repos": a.db.all("select full from rp where on_=1 order by full", pa![])
                .iter()
                .map(|row| {
                    let repo = row["full"].as_str().unwrap_or("");
                    json!({
                        "repo": repo,
                        "report": steward_report(a, repo),
                        "error": a.db.kg(&format!("steward:error:{repo}")),
                        "merge_error": a.db.kg(&format!("steward:merge_error:{repo}")),
                        "repair_error": a.db.kg(&format!("steward:repair_error:{repo}")),
                        "close_error": a.db.kg(&format!("steward:close_error:{repo}")),
                        "drops": crate::drop_recovery::report(a, repo)
                    })
                })
                .collect::<Vec<Value>>()
        })),
        ("GET", "/api/watcher-outbox") => {
            let offset = if qv("offset").is_empty() {
                0
            } else {
                match qv("offset").parse::<i64>() {
                    Ok(n) if (0..=100_000).contains(&n) => n,
                    _ => return er(StatusCode::BAD_REQUEST, "invalid page offset"),
                }
            };
            match (
                a.db.watcher_outbox_page(offset),
                a.db.watcher_outbox_counts(),
            ) {
                (Ok(mut rows), Ok(counts)) => {
                    let more = rows.len() > 50;
                    rows.truncate(50);
                    js(json!({"rows":rows,"counts":counts,"offset":offset,"more":more}))
                }
                _ => er(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "outbox inventory unavailable",
                ),
            }
        }
        ("POST", "/api/watcher-outbox") => {
            let Some(id) = b["id"]
                .as_str()
                .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            else {
                return er(StatusCode::BAD_REQUEST, "invalid reply identifier");
            };
            match b["action"].as_str() {
                Some("cancel") => {
                    // CAS refuses cancellation once a worker has claimed a send.
                    let rows = match a.db.try_all(
                        "select * from watcher_outbox where id=? and state='pending'",
                        pa![id.to_string()],
                    ) {
                        Ok(rows) => rows,
                        Err(_) => {
                            return er(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                "outbox inventory unavailable",
                            )
                        }
                    };
                    let Some(row) = rows.first() else {
                        return er(StatusCode::CONFLICT, "reply is no longer pending");
                    };
                    match a
                        .db
                        .finish_watcher_reply_for_snapshot(row, "cancelled", None)
                    {
                        Ok(true) => {
                            a.say("watcher", "owner cancelled a pending reply", None);
                            js(json!({"ok":true,"state":"cancelled"}))
                        }
                        Ok(false) => er(StatusCode::CONFLICT, "reply is no longer pending"),
                        Err(_) => er(StatusCode::INTERNAL_SERVER_ERROR, "could not cancel reply"),
                    }
                }
                Some("verify") => {
                    let rows = match a.db.try_all(
                        "select * from watcher_outbox where id=? and state='uncertain'",
                        pa![id.to_string()],
                    ) {
                        Ok(rows) => rows,
                        Err(_) => {
                            return er(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                "outbox inventory unavailable",
                            )
                        }
                    };
                    let Some(row) = rows.first() else {
                        return er(StatusCode::CONFLICT, "reply is no longer uncertain");
                    };
                    let origin = match crate::wk::confirm_watcher_delivery(a, row).await {
                        Ok(Some(origin)) => origin,
                        Ok(None) => {
                            return js(json!({"ok":true,"state":"uncertain","confirmed":false}))
                        }
                        Err(_) => {
                            return er(
                                StatusCode::BAD_GATEWAY,
                                "could not verify the exact GitHub reply",
                            )
                        }
                    };
                    match a
                        .db
                        .finish_watcher_reply_for_snapshot(row, "sent", Some(&origin))
                    {
                        Ok(true) => {
                            a.say("watcher", "owner verified reply delivery on GitHub", None);
                            js(json!({"ok":true,"state":"sent","confirmed":true}))
                        }
                        Ok(false) => er(
                            StatusCode::CONFLICT,
                            "reply state changed; refresh inventory",
                        ),
                        Err(_) => er(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "could not persist confirmation",
                        ),
                    }
                }
                _ => er(StatusCode::BAD_REQUEST, "unsupported outbox action"),
            }
        }
        ("GET", "/api/lessons") => match crate::routing::lessons(a) {
            Ok(rows) => js(json!({"lessons":rows})),
            Err(error) => {
                eprintln!("lesson inventory: {error}");
                er(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "lesson inventory unavailable",
                )
            }
        },
        ("POST", "/api/lessons") => match crate::routing::review_lesson(
            a,
            b["key"].as_str().unwrap_or(""),
            b["action"].as_str().unwrap_or(""),
            b["note"].as_str().unwrap_or(""),
            b["days"].as_i64().unwrap_or(30),
        ) {
            Ok(()) => js(json!({"ok":true})),
            Err(error) => er(StatusCode::CONFLICT, &error),
        },
        ("GET", "/api/cost") => cost_response(a),
        ("GET", "/api/provider-reconciliation") => {
            let raw = qv("after");
            let after = if raw.is_empty() {
                None
            } else {
                match raw.parse::<i64>() {
                    Ok(id) => Some(id),
                    Err(_) => return er(StatusCode::BAD_REQUEST, "invalid receipt cursor"),
                }
            };
            match a.db.unresolved_provider_usage_page(after) {
                Ok(page) => js(page),
                Err(_) => er(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "provider receipt inventory unavailable",
                ),
            }
        }
        ("GET", "/api/health") => js(health(a, qv("f") == "1").await),
        ("GET", "/api/export") => js(export(a)),
        ("POST", "/api/import") => match import(a, &b) {
            Ok(m) => cfg_json_response(a, json!({"ok": true, "m": m})),
            Err(e) => er(StatusCode::BAD_REQUEST, &e),
        },
        ("POST", "/api/danger") => {
            let op = b["op"].as_str().unwrap_or("");
            match op {
                "logout" => {
                    if crate::goog::logout(a).is_err() {
                        return er(StatusCode::CONFLICT, "sessions were not revoked");
                    }
                    a.say("scout", "signed out everywhere", None);
                }
                "history" => {
                    if clear_job_history(&a.db).is_err() {
                        return er(StatusCode::CONFLICT, "job history was not cleared");
                    }
                    a.say(
                        "scout",
                        "job history cleared; active prerequisites retained",
                        None,
                    );
                }
                "reset" => {
                    {
                        let _transition = a.update_transition.lock().unwrap();
                        if a.drain.load(std::sync::atomic::Ordering::SeqCst) {
                            return er(StatusCode::CONFLICT, "update is in progress");
                        }
                        if let Err(error) = a.db.try_reset_control_settings() {
                            eprintln!("settings reset: {error}");
                            return er(StatusCode::CONFLICT, "settings were not reset");
                        }
                        let mut l = a.lv.lock().unwrap();
                        l.o.man = false;
                        for w in l.w.values_mut() {
                            w.hold = false;
                        }
                    }
                    a.tick();
                    a.say("scout", "settings reset to defaults", None);
                }
                "wipe" => {
                    if b["sure"].as_str() != Some("delete") {
                        return er(StatusCode::BAD_REQUEST, "type delete to confirm");
                    }
                    if a.coordinator.is_some() {
                        return er(StatusCode::CONFLICT,
                            "private installation history must be retained for shared task recovery");
                    }
                    let _transition = a.update_transition.lock().unwrap();
                    if a.drain.load(std::sync::atomic::Ordering::SeqCst)
                        || !crate::upd::manually_paused(a)
                        || !crate::upd::idle(a)
                        || !a.cache_maintenance.lock().unwrap().is_empty()
                        || !a.host_setup.lock().unwrap().is_empty()
                    {
                        return er(
                            StatusCode::CONFLICT,
                            "pause the office and wait for active work before deleting data",
                        );
                    }
                    if wipe_office_data(&a.db).is_err() {
                        return er(
                            StatusCode::CONFLICT,
                            "data deletion blocked or failed. Reconcile pending provider receipts and remote operations first. Office remains paused.",
                        );
                    }
                    crate::net::forget_all_hosts(a);
                    a.host_ens.lock().unwrap().clear();
                    a.host_ing.lock().unwrap().clear();
                    a.host_setup_uncertain.lock().unwrap().clear();
                    *a.vk.lock().unwrap() = None;
                    for worker in a.lv.lock().unwrap().w.values_mut() {
                        worker.hold = false;
                    }
                    a.say("scout", "all data deleted, the office is paused", None);
                }
                _ => return er(StatusCode::BAD_REQUEST, "unknown op"),
            }
            js(json!({"ok": true}))
        }
        ("POST", "/api/hooktok") => access::Purpose::Hook.manage(a, &b),
        ("POST", "/api/apitok") => access::Purpose::Api.manage(a, &b),
        ("POST", "/api/star") => match b["op"].as_str().unwrap_or("") {
            "star" => match crate::star::star(a).await {
                Ok(()) => state_response(a),
                Err(e) => er(StatusCode::BAD_GATEWAY, &e),
            },
            "later" => {
                crate::star::later(a);
                state_response(a)
            }
            _ => er(StatusCode::BAD_REQUEST, "unknown op"),
        },
        ("POST", "/api/update") => match b["op"].as_str().unwrap_or("") {
            "check-main" => match crate::upd::check_main().await {
                Ok(v) => js(json!({"ok": true, "r": v})),
                Err(e) => js(json!({"ok": false, "m": e})),
            },
            "check" => match crate::upd::check(a).await {
                Ok(v) => cfg_json_response(a, json!({"ok": true, "r": v})),
                Err(e) => cfg_json_response(a, json!({"ok": false, "m": e})),
            },
            "apply" => {
                if !crate::upd::ready(a) {
                    return er(StatusCode::CONFLICT, "no trusted update downloaded");
                }
                if !crate::upd::manually_paused(a) {
                    return er(
                        StatusCode::CONFLICT,
                        "Select Pause office before installing an update",
                    );
                }
                if !crate::upd::idle(a) {
                    return er(
                        StatusCode::CONFLICT,
                        "Wait for all running jobs and merges to finish",
                    );
                }
                if !crate::upd::apply(a, true) {
                    return er(StatusCode::CONFLICT, "Update interrupted by a running task");
                }
                js(json!({"ok": true}))
            }
            _ => er(StatusCode::BAD_REQUEST, "unknown op"),
        },
        _ => er(StatusCode::NOT_FOUND, "not found"),
    }
}

pub async fn h(State(a): State<Ax>, req: Request<Body>) -> Response<Body> {
    serve_dashboard(a, req, Audience::Local, None).await
}

pub(crate) async fn serve_dashboard(
    a: Ax,
    req: Request<Body>,
    scope: Audience,
    tunnel: Option<tokio::sync::watch::Receiver<bool>>,
) -> Response<Body> {
    use axum::http::HeaderValue;
    let vpn = matches!(scope, Audience::Vpn { .. });
    if req.uri().authority().is_some() || !auth::host(&a, &scope, req.headers()) {
        return er(StatusCode::MISDIRECTED_REQUEST, "unrecognized address");
    }
    if vpn
        && (!tunnel.as_ref().is_some_and(auth::tunnel_online)
            || req.headers().keys().any(|k| {
                k.as_str().starts_with("x-forwarded-")
                    || matches!(k.as_str(), "forwarded" | "x-real-ip")
            }))
    {
        return er(StatusCode::FORBIDDEN, "forbidden");
    }
    let host = auth::single(req.headers(), "host").unwrap_or_default();
    let protocol = if vpn { "wss" } else { "ws" };
    let policy = format!("default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src 'self' {protocol}://{host}; frame-ancestors 'none'; form-action 'self'; base-uri 'none'; object-src 'none'");
    let mut res = dashboard(a, req, scope, tunnel).await;
    let headers = res.headers_mut();
    headers.insert(
        "content-security-policy",
        HeaderValue::from_str(&policy).expect("validated IP or localhost"),
    );
    headers.insert("referrer-policy", HeaderValue::from_static("same-origin"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("cache-control", HeaderValue::from_static("no-store"));
    if vpn {
        headers.insert(
            "strict-transport-security",
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    res
}

async fn dashboard(
    a: Ax,
    req: Request<Body>,
    scope: Audience,
    tunnel: Option<tokio::sync::watch::Receiver<bool>>,
) -> Response<Body> {
    let (mut pt, b) = req.into_parts();
    let vpn = matches!(scope, Audience::Vpn { .. });
    let path = pt.uri.path();
    if vpn {
        if path == "/auth/vpn" && pt.uri.query().is_none() {
            let Some(signal) = tunnel.as_ref() else {
                return er(StatusCode::FORBIDDEN, "forbidden");
            };
            return auth::vpn_login(&a, &scope, &pt.method, &pt.headers, b, signal).await;
        }
        if path.starts_with("/v1/")
            || path.starts_with("/int/")
            || path.starts_with("/auth/")
            || matches!(
                path,
                "/api/apitok" | "/api/hooktok" | "/api/google" | "/api/star"
            )
        {
            return er(StatusCode::FORBIDDEN, "forbidden");
        }
    }
    if path == "/api/ws" {
        let Some(session) = auth::session(&a, &scope, &pt.headers) else {
            return er(StatusCode::UNAUTHORIZED, "login");
        };
        if !auth::origin(&scope, &pt.headers, true) || pt.uri.query().is_some() {
            return er(StatusCode::FORBIDDEN, "forbidden");
        }
        return match WebSocketUpgrade::from_request_parts(&mut pt, &a).await {
            Ok(u) => u
                .max_message_size(64 * 1024)
                .max_frame_size(64 * 1024)
                .on_upgrade(move |s| ws(a, s, session, tunnel))
                .into_response(),
            Err(_) => er(StatusCode::BAD_REQUEST, "upgrade failed"),
        };
    }
    if pt.uri.path().starts_with("/v1/") {
        let (m, p, q) = (
            pt.method.clone(),
            pt.uri.path().to_string(),
            pt.uri.query().unwrap_or("").to_string(),
        );
        return v1(&a, &m, &p, &q, &pt.headers, b).await;
    }
    let m = pt.method.clone();
    let p = pt.uri.path().to_string();
    let q = pt.uri.query().unwrap_or("").to_string();
    let hd = pt.headers;
    if p == "/int/mcp" && m == Method::POST {
        let Some(t) = auth::single(&hd, "x-run").filter(|t| crate::mcp::active(&a, t)) else {
            return er(StatusCode::UNAUTHORIZED, "invalid session");
        };
        if pt.uri.query().is_some()
            || hd.contains_key("origin")
            || hd.contains_key("content-encoding")
            || auth::single(&hd, "content-type") != Some("application/json")
            || auth::single(&hd, "host") != Some(format!("127.0.0.1:{}", a.port).as_str())
        {
            return er(StatusCode::FORBIDDEN, "forbidden");
        }
        let Ok(Ok(by)) = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            to_bytes(b, crate::mcp::REQUEST_LIMIT),
        )
        .await
        else {
            return er(StatusCode::BAD_REQUEST, "body");
        };
        let Some(v) = crate::mcp::request(&by) else {
            return er(StatusCode::BAD_REQUEST, "body");
        };
        return js(crate::mcp::handle(&a, t, &v).await);
    }
    if p == "/auth/google" && m == Method::GET {
        return google::login(&a, &hd);
    }
    if p == "/auth/google/cb" && m == Method::GET {
        return google::callback(&a, &hd, &q).await;
    }
    if p == "/auth/link" {
        let c = q.strip_prefix("c=").unwrap_or_default();
        if !crate::session::valid_code(c) {
            return page("This login link is not valid. Run <code>apollo-office login-link</code> for a new one.");
        }
        if m == Method::GET {
            return page(&format!("<p>Log in to ApolloOffice on this computer?</p><form method=post action='/auth/link?c={c}'><button>Log in</button></form>"));
        }
        if m == Method::POST && auth::origin(&scope, &hd, true) {
            let s = match redeem_login_link(&a.db, c) {
                Ok(Some(s)) => s,
                Ok(None) => return page("This login link was already used or has expired. Run <code>apollo-office login-link</code> for a new one."),
                Err(_) => return er(StatusCode::SERVICE_UNAVAILABLE, "login could not be saved; retry the link"),
            };
            return auth::signed_in(&s, &scope);
        }
        return er(StatusCode::FORBIDDEN, "forbidden");
    }
    if p.starts_with("/api/") {
        let Some(session) = auth::session(&a, &scope, &hd) else {
            return er(StatusCode::UNAUTHORIZED, "login");
        };
        if !auth::origin(&scope, &hd, m != Method::GET)
            || (m != Method::GET && (m != Method::POST || !auth::json(&hd)))
        {
            return er(StatusCode::FORBIDDEN, "forbidden");
        }
        let b = if m == Method::POST {
            let Ok(Ok(bytes)) =
                tokio::time::timeout(std::time::Duration::from_secs(10), to_bytes(b, 1 << 20))
                    .await
            else {
                return er(StatusCode::BAD_REQUEST, "body");
            };
            let Some(value) = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|raw| crate::codex_usage::unique_json(raw).ok())
                .filter(Value::is_object)
            else {
                return er(StatusCode::BAD_REQUEST, "body");
            };
            if !session.active(&a.db) || !tunnel.as_ref().is_none_or(auth::tunnel_online) {
                return er(StatusCode::UNAUTHORIZED, "login");
            }
            value
        } else {
            Value::Null
        };
        if p == "/api/google" && m == Method::POST {
            return google::configure(&a, &hd, &b, session);
        }
        return api(&a, &m, &p, &q, b).await;
    }
    let f = if p == "/" {
        "index.html".to_string()
    } else {
        p.trim_start_matches('/').to_string()
    };
    if (vpn || f == "index.html") && auth::session(&a, &scope, &hd).is_none() {
        if vpn {
            if m == Method::GET && f == "index.html" {
                return auth::vpn_form();
            }
            return er(StatusCode::UNAUTHORIZED, "login");
        }
        let g = if crate::goog::linked(&a)["sub"].is_string() {
            "<p><a href='/auth/google'><button>Sign in with Google</button></a></p><p>or, in a terminal, run</p>"
        } else {
            "<p>Not logged in. In a terminal, run</p>"
        };
        return page(&format!("<p><b>ApolloOffice</b></p>{g}<p><code>apollo-office login-link</code></p><p>and open the link it prints.</p>"));
    }
    match Ui::get(&f) {
        Some(x) => rs(
            StatusCode::OK,
            mime_guess::from_path(&f).first_or_octet_stream().as_ref(),
            x.data.into_owned(),
        ),
        None => er(StatusCode::NOT_FOUND, "not found"),
    }
}

#[cfg(test)]
mod t {
    use super::*;

    pub(super) async fn dashboard_socket(
        port: u16,
        cookie: &str,
        origin: &str,
    ) -> (String, tokio::io::BufReader<tokio::net::TcpStream>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let request = format!(
            "GET /api/ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {origin}\r\nCookie: ao={cookie}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut stream = tokio::io::BufReader::new(stream);
        let mut status = String::new();
        stream.read_line(&mut status).await.unwrap();
        let mut size = status.len();
        loop {
            let mut line = String::new();
            assert!(stream.read_line(&mut line).await.unwrap() > 0);
            size += line.len();
            assert!(size <= 16 * 1024, "oversized handshake");
            if line == "\r\n" {
                break;
            }
        }
        (status, stream)
    }

    async fn dashboard_wire_state(
        stream: &mut tokio::io::BufReader<tokio::net::TcpStream>,
        expected: &str,
    ) -> Value {
        use tokio::io::AsyncReadExt;
        loop {
            // Server text frames are unmasked. Bound fixture reads and accept
            // all three payload length encodings, including large dashboards.
            let mut header = [0; 2];
            stream.read_exact(&mut header).await.unwrap();
            assert_eq!(header[0], 0x81);
            assert_eq!(header[1] & 0x80, 0);
            let length = match header[1] {
                126 => u64::from(stream.read_u16().await.unwrap()),
                127 => stream.read_u64().await.unwrap(),
                n => u64::from(n),
            };
            assert!(length <= 8 * 1024 * 1024);
            let mut body = vec![0; length as usize];
            stream.read_exact(&mut body).await.unwrap();
            let state: Value = serde_json::from_slice(&body).unwrap();
            assert!(state["t"].as_i64().is_some_and(|at| at > 0));
            if state["me"] == expected {
                return state;
            }
        }
    }

    #[tokio::test]
    async fn dashboard_websocket_transport_shares_authenticated_state() {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            let a = std::sync::Arc::new(crate::app::App::new(
                crate::db::Db::mem(),
                std::env::temp_dir(),
                port,
                std::env::temp_dir(),
            ));
            a.db.run(
                "insert into ses(id,exp) values(?,?)",
                pa!["dashboard-fixture", now() + 60_000],
            );
            a.db.ks("name", &json!("wire-first"));
            let router = axum::Router::new().fallback(h).with_state(a.clone());
            let server = tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap();
            });
            let origin = format!("http://127.0.0.1:{port}");
            let (status, _) = dashboard_socket(port, "invalid", &origin).await;
            assert!(status.starts_with("HTTP/1.1 401 "));
            let (status, _) =
                dashboard_socket(port, "dashboard-fixture", "https://invalid.example").await;
            assert!(status.starts_with("HTTP/1.1 403 "));
            assert!(a
                .dashboard_stream
                .sender
                .lock()
                .unwrap()
                .upgrade()
                .is_none());

            let mut sockets = Vec::new();
            for _ in 0..10 {
                let (status, mut socket) =
                    dashboard_socket(port, "dashboard-fixture", &origin).await;
                assert!(status.starts_with("HTTP/1.1 101 "));
                let frame = dashboard_wire_state(&mut socket, "wire-first").await;
                assert_eq!(frame["v"], crate::app::V);
                assert!(frame["w"].is_object());
                sockets.push(socket);
            }
            {
                let sender = a.dashboard_stream.sender.lock().unwrap().upgrade().unwrap();
                assert_eq!(sender.receiver_count(), 10);
            }
            let direct: Value =
                a.hc.get(format!("{origin}/api/state"))
                    .header("Cookie", "ao=dashboard-fixture")
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
            assert_eq!(direct["me"], "wire-first");
            assert_eq!(direct["v"], crate::app::V);

            // Leave one client unread while the others consume the update.
            // It must not prevent the shared producer from reaching them.
            a.db.ks("name", &json!("wire-second"));
            crate::app::chg();
            for socket in sockets.iter_mut().skip(1) {
                let frame = dashboard_wire_state(socket, "wire-second").await;
                assert_eq!(frame["v"], direct["v"]);
                assert_eq!(frame["w"].as_object().unwrap().len(), WS.len());
            }
            dashboard_wire_state(&mut sockets[0], "wire-second").await;
            drop(sockets);
            loop {
                let retired = a
                    .dashboard_stream
                    .sender
                    .lock()
                    .unwrap()
                    .upgrade()
                    .is_none();
                if retired {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            a.db.ks("name", &json!("wire-reconnect"));
            let (status, mut socket) = dashboard_socket(port, "dashboard-fixture", &origin).await;
            assert!(status.starts_with("HTTP/1.1 101 "));
            dashboard_wire_state(&mut socket, "wire-reconnect").await;
            drop(socket);
            server.abort();
        })
        .await
        .expect("WebSocket transport acceptance timed out");
    }

    async fn dashboard_name(
        receiver: &mut tokio::sync::watch::Receiver<Option<Message>>,
        expected: &str,
    ) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let frame = receiver.borrow_and_update().clone();
                if let Some(Message::Text(text)) = frame {
                    let value: Value = serde_json::from_str(text.as_str()).unwrap();
                    assert!(value["t"].as_i64().is_some_and(|at| at > 0));
                    assert!(value["w"].is_object());
                    if value["me"] == expected {
                        break;
                    }
                }
                receiver.changed().await.unwrap();
            }
        })
        .await
        .expect("dashboard did not publish the expected state");
    }

    #[tokio::test]
    async fn dashboard_external_change_detects_commits_not_rollbacks_or_reads() {
        let root = std::env::temp_dir().join(format!(
            "apollo-dashboard-version-{}",
            rand::random::<u64>()
        ));
        std::fs::create_dir(&root).unwrap();
        let _cleanup = crate::test_support::TempDirGuard::new(root.clone());
        let database = root.join("office.db");
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::open(&database).unwrap(),
            root.clone(),
            1,
            root.clone(),
        ));
        let mut writer = rusqlite::Connection::open(&database).unwrap();
        let initial = dashboard_data_version(&a.db, false).unwrap();
        assert_eq!(dashboard_data_version(&a.db, false), Some(initial));
        a.db.0
            .lock()
            .unwrap()
            .execute(
                "insert into kv(k,v) values('dashboard-version-fixture','1')",
                [],
            )
            .unwrap();
        assert_eq!(dashboard_data_version(&a.db, false), Some(initial));
        {
            let tx = writer.transaction().unwrap();
            tx.execute(
                "update kv set v='2' where k='dashboard-version-fixture'",
                [],
            )
            .unwrap();
            tx.rollback().unwrap();
        }
        assert_eq!(dashboard_data_version(&a.db, false), Some(initial));
        let snapshot = {
            let locked = a.db.0.lock().unwrap();
            assert_eq!(dashboard_data_version(&a.db, false), None);
            let office = a.clone();
            let (started, ready) = std::sync::mpsc::channel();
            let snapshot = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                dashboard_data_version(&office.db, true)
            });
            ready
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            assert!(!snapshot.is_finished());
            drop(locked);
            snapshot
        };
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(5), snapshot)
                .await
                .unwrap()
                .unwrap(),
            Some(initial)
        );
        writer
            .execute(
                "update kv set v='3' where k='dashboard-version-fixture'",
                [],
            )
            .unwrap();
        assert_ne!(dashboard_data_version(&a.db, false), Some(initial));
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            dashboard_external_change(&a, Some(initial)),
        )
        .await
        .expect("external SQLite commit was not observed");
    }

    #[tokio::test]
    async fn dashboard_stream_shares_state_across_clients_and_restarts_after_idle() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            1,
            std::env::temp_dir(),
        ));
        a.db.ks("name", &json!("first"));
        let mut first = a.dashboard_stream.subscribe(&a);
        let mut clients: Vec<_> = (0..9).map(|_| a.dashboard_stream.subscribe(&a)).collect();
        for client in &clients {
            assert!(first.same_channel(client));
        }
        dashboard_name(&mut first, "first").await;
        for client in &mut clients {
            dashboard_name(client, "first").await;
        }
        let mut late = a.dashboard_stream.subscribe(&a);
        assert!(first.same_channel(&late));
        dashboard_name(&mut late, "first").await;

        // A separate office must never see this office's cached frame.
        let other = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            2,
            std::env::temp_dir(),
        ));
        other.db.ks("name", &json!("other"));
        let mut isolated = other.dashboard_stream.subscribe(&other);
        assert!(!first.same_channel(&isolated));
        dashboard_name(&mut isolated, "other").await;

        a.db.ks("name", &json!("second"));
        crate::app::chg();
        dashboard_name(&mut first, "second").await;
        for client in &mut clients {
            dashboard_name(client, "second").await;
        }
        dashboard_name(&mut late, "second").await;
        dashboard_name(&mut isolated, "other").await;
        drop((first, clients, late));

        // Observe actual producer retirement rather than assuming a sleep
        // was long enough. A new subscriber must build from current state.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if a.dashboard_stream
                    .sender
                    .lock()
                    .unwrap()
                    .upgrade()
                    .is_none()
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("producer did not retire after last disconnect");

        a.db.ks("name", &json!("third"));
        let mut restarted = a.dashboard_stream.subscribe(&a);
        assert!(restarted.borrow().is_none());
        dashboard_name(&mut restarted, "third").await;
    }

    fn host_setup_pending(a: &Ax, id: &str) -> bool {
        host_setup_exists(&a.db.0.lock().unwrap(), id).unwrap()
    }

    fn host_config(a: &Ax, id: &str) -> Value {
        a.db.one(
            "select id,ssh,dk,ln,ci,gb,raw,on_,t0,no,cpu from hs where id=?",
            pa![id.to_string()],
        )
        .expect("host row should exist")
    }

    async fn post_host(a: &Ax, body: Value) -> Response<Body> {
        api(a, &Method::POST, "/api/host", "", body).await
    }

    #[tokio::test]
    async fn worker_approval_revocation_rejects_reactivation_before_writing() {
        let ((mut a, _), _) = crate::coordination::tests::two_installations();
        crate::sh::private::tests::configure(&mut a, "local", None);
        a.private_image.as_ref().unwrap().revoke_fixture();
        let off = json!({"op":"set","id":"local","dk":true,"on":false});
        assert_eq!(post_host(&a, off).await.status(), StatusCode::OK);
        let before = host_config(&a, "local");
        assert_eq!(before["on_"], 0);
        for body in [
            json!({"op":"set","id":"local","dk":true,"on":true,"cpu":5}),
            json!({"op":"add","id":"local","dk":true}),
        ] {
            assert_eq!(post_host(&a, body).await.status(), StatusCode::CONFLICT);
            assert_eq!(host_config(&a, "local"), before);
            assert!(!host_setup_pending(&a, "local"));
            assert!(!a.net("local"));
        }
    }

    #[tokio::test]
    async fn private_host_configuration_rejects_before_writing_and_can_disable_without_docker() {
        let ((a, _), _) = crate::coordination::tests::two_installations();
        let base = json!({"op":"add","id":"local","dk":true});
        for invalid in [
            json!({"op":"add","id":"local","dk":false,"raw":true}),
            json!({"op":"add","id":"remote","dk":true,"ssh":"host"}),
            json!({"op":"set","id":"local","dk":true,"ssh":"ignored"}),
            json!({"op":"set","id":"local","dk":true,"raw":true}),
            json!({"op":"set","id":"local","dk":true,"on":"false"}),
        ] {
            assert_eq!(
                post_host(&a, invalid).await.status(),
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            post_host(&a, base.clone()).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(a.db.try_n("select count(*) from hs", pa![]), Ok(0));
        assert!(!host_setup_pending(&a, "local"));
        let mut off = base;
        off["on"] = json!(false);
        a.db.try_ks("up:local", &json!(true)).unwrap();
        assert_eq!(post_host(&a, off).await.status(), StatusCode::OK);
        assert_eq!(host_config(&a, "local")["on_"], 0);
        assert!(!host_setup_pending(&a, "local"));
        assert!(a.db.try_kg("up:local").unwrap().is_none());
        assert!(!a.net("local"));
    }

    #[tokio::test]
    async fn host_route_rejects_reserved_health_keys_and_allows_legacy_cleanup() {
        let db = crate::db::Db::mem();
        db.run("insert into hs(id,ln,ci,on_) values('gh',1,1,1)", pa![]);
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        for id in ["gh", "an"] {
            assert_eq!(
                post_host(&a, json!({"op":"add","id":id,"dk":true}))
                    .await
                    .status(),
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            post_host(&a, json!({"op":"del","id":"gh"})).await.status(),
            StatusCode::OK
        );
        assert_eq!(a.db.n("select count(*) from hs", pa![]), 0);
    }

    #[tokio::test]
    async fn host_removal_clears_live_telemetry_from_state_endpoint() {
        let db = crate::db::Db::mem();
        let host = "telemetry-worker";
        db.run(
            "insert into hs(id,ssh,dk,ln,ci,gb,raw,on_,t0,no,cpu,trust)
             values(?, '',0,1,1,50,1,1,1,'',0,'any')",
            pa![host.to_string()],
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        a.lv.lock().unwrap().hst.insert(
            host.into(),
            json!({"t":now(),"cpu":8,"load":0,"mem":[16000,8000],"temp":60}),
        );
        a.lv.lock().unwrap().o.net.insert(host.into(), true);

        assert_eq!(
            post_host(&a, json!({"op":"del","id":host})).await.status(),
            StatusCode::OK
        );
        let response = api(&a, &Method::GET, "/api/state", "", json!({})).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let state: Value = serde_json::from_slice(&body).unwrap();
        assert!(state["hst"][host].is_null());
        assert!(!state["hs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == host));
        assert!(!state["diag"]["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == host));
        assert!(!a.lv.lock().unwrap().o.net.contains_key(host));
    }

    #[test]
    fn host_setup_completion_requires_exact_readback_and_preserves_pending_state() {
        let db = crate::db::Db::mem();
        let expected = HostRecord {
            id: "docker".into(),
            ssh: "".into(),
            dk: 1,
            ln: 1,
            ci: 1,
            gb: 50,
            raw: 0,
            on: 1,
            t0: 1,
            no: String::new(),
            cpu: 0,
            trust: "any".into(),
        };
        let saved = save_host_config(&db, expected.clone()).unwrap();

        db.0.lock()
            .unwrap()
            .execute_batch(
                "create trigger ignore_host_up before insert on kv when new.k='up:docker'
             begin select raise(ignore); end;",
            )
            .unwrap();
        assert!(complete_host_setup(&db, &saved).is_err());
        assert!(host_setup_exists(&db.0.lock().unwrap(), "docker").unwrap());
        assert!(!host_readiness_exists(&db.0.lock().unwrap(), "docker").unwrap());
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger ignore_host_up")
            .unwrap();

        db.0.lock()
            .unwrap()
            .execute_batch(
                "create trigger mutate_host_after_up after insert on kv when new.k='up:docker'
             begin update hs set cpu=1 where id='docker'; end;",
            )
            .unwrap();
        assert!(complete_host_setup(&db, &saved).is_err());
        assert_eq!(db.n("select cpu from hs where id='docker'", pa![]), 0);
        assert!(host_setup_exists(&db.0.lock().unwrap(), "docker").unwrap());
        assert!(!host_readiness_exists(&db.0.lock().unwrap(), "docker").unwrap());
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger mutate_host_after_up")
            .unwrap();

        db.0.lock()
            .unwrap()
            .execute_batch(
                "create trigger mutate_readiness_after_setup_clear after delete on kv
                 when old.k='host_setup:docker'
                 begin update kv set v='false' where k='up:docker'; end;",
            )
            .unwrap();
        assert!(complete_host_setup(&db, &saved).is_err());
        assert!(host_setup_exists(&db.0.lock().unwrap(), "docker").unwrap());
        assert!(!host_readiness_exists(&db.0.lock().unwrap(), "docker").unwrap());
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger mutate_readiness_after_setup_clear")
            .unwrap();

        complete_host_setup(&db, &saved).unwrap();
        assert!(!host_setup_exists(&db.0.lock().unwrap(), "docker").unwrap());
        assert!(host_readiness_matches(&db.0.lock().unwrap(), "docker", true).unwrap());
    }

    #[tokio::test]
    async fn unconfirmed_host_setup_exposes_restart_recovery_state() {
        let root =
            std::env::temp_dir().join(format!("apollo-host-uncertain-{}", rand::random::<u64>()));
        let db = crate::db::Db::mem();
        db.0.lock()
            .unwrap()
            .execute_batch(
                "insert into hs(id,ssh,dk,ln,ci,gb,raw,on_,t0,no,cpu)
                 values('worker','',0,1,1,50,1,1,1,'',0);",
            )
            .unwrap();
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            root.clone(),
            47304,
            "apollo-office".into(),
        ));
        let mut guard = HostSetupGuard::claim(&a, "worker").unwrap();
        guard.retain_after_unconfirmed_recovery();
        drop(guard);

        let status = try_cfg(&a).unwrap()["hosts"][0].clone();
        assert_eq!(status["setup_pending"], false);
        assert_eq!(status["setup_uncertain"], true);
        assert!(!crate::pipe::admit(&a, "o/r", "worker", 1));
        assert!(a.host_setup.lock().unwrap().contains("worker"));
        let retry = post_host(
            &a,
            json!({
                "op":"set", "id":"worker", "ssh":"", "dk":false, "raw":true,
                "ln":1, "ci":1, "gb":50, "on":true, "no":"", "cpu":0
            }),
        )
        .await;
        assert_eq!(retry.status(), StatusCode::CONFLICT);
        let remove = post_host(&a, json!({"op":"del", "id":"worker"})).await;
        assert_eq!(remove.status(), StatusCode::CONFLICT);
        assert_eq!(host_config(&a, "worker")["id"], "worker");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn host_route_verifies_persistence_before_ensure_and_removal() {
        let root =
            std::env::temp_dir().join(format!("apollo-host-persistence-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let cleanup = crate::test_support::TempDirGuard::new(root.clone());
        let db = crate::db::Db::mem();
        db.0.lock()
            .unwrap()
            .execute_batch(
                "insert into hs(id,ssh,dk,ln,ci,gb,raw,on_,t0,no,cpu)
                 values('worker','',0,1,1,50,1,1,1,'',0);",
            )
            .unwrap();
        db.ks("up:worker", &json!(true));
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            root.clone(),
            47302,
            "apollo-office".into(),
        ));
        let work = root.join("work");
        let original = host_config(&a, "worker");
        let set_worker = || {
            json!({
                "op":"set", "id":"worker", "ssh":"", "dk":false, "raw":true,
                "ln":2, "ci":3, "gb":80, "on":true, "no":"owner/repo", "cpu":4
            })
        };

        a.db.0
            .lock()
            .unwrap()
            .execute_batch(
                "create trigger ignore_host_update before update on hs when old.id='worker'
                 begin select raise(ignore); end;",
            )
            .unwrap();
        assert_eq!(
            post_host(&a, set_worker()).await.status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(host_config(&a, "worker"), original);
        assert_eq!(a.db.kg("up:worker"), json!(true));
        assert!(!work.exists());
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger ignore_host_update")
            .unwrap();

        a.db.0
            .lock()
            .unwrap()
            .execute_batch(
                "create trigger mutate_host_after_update after update on hs when new.id='worker'
                 begin update hs set cpu=99 where id=new.id; end;",
            )
            .unwrap();
        assert_eq!(
            post_host(&a, set_worker()).await.status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(host_config(&a, "worker"), original);
        assert_eq!(a.db.kg("up:worker"), json!(true));
        assert!(!work.exists());
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger mutate_host_after_update")
            .unwrap();

        a.db.0
            .lock()
            .unwrap()
            .execute_batch(
                "create trigger ignore_host_readiness_delete before delete on kv
                 when old.k='up:worker' begin select raise(ignore); end;",
            )
            .unwrap();
        assert_eq!(
            post_host(&a, set_worker()).await.status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(host_config(&a, "worker"), original);
        assert_eq!(a.db.kg("up:worker"), json!(true));
        assert!(!work.exists());
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger ignore_host_readiness_delete")
            .unwrap();

        a.db.0
            .lock()
            .unwrap()
            .execute_batch(
                "create trigger ignore_host_insert before insert on hs when new.id='new-worker'
                 begin select raise(ignore); end;",
            )
            .unwrap();
        assert_eq!(
            post_host(
                &a,
                json!({
                    "op":"add", "id":"new-worker", "ssh":"", "dk":false,
                    "raw":true, "on":true
                }),
            )
            .await
            .status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            a.db.n("select count(*) from hs where id='new-worker'", pa![]),
            0
        );
        assert!(!work.exists());
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger ignore_host_insert")
            .unwrap();

        std::fs::write(&work, "not a directory").unwrap();
        let failed_setup = post_host(&a, set_worker()).await;
        assert_eq!(failed_setup.status(), StatusCode::OK);
        let failed_body = to_bytes(failed_setup.into_body(), 4096).await.unwrap();
        let failed_value: Value = serde_json::from_slice(&failed_body).unwrap();
        assert_eq!(failed_value["ok"], false);
        assert!(host_setup_pending(&a, "worker"));
        assert!(a.host_setup.lock().unwrap().is_empty());
        assert!(a.db.kg("up:worker").is_null());
        std::fs::remove_file(&work).unwrap();

        let success = post_host(&a, set_worker()).await;
        assert_eq!(success.status(), StatusCode::OK);
        let bytes = to_bytes(success.into_body(), 4096).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(host_config(&a, "worker")["ln"], 2);
        assert_eq!(host_config(&a, "worker")["cpu"], 4);
        assert_eq!(host_config(&a, "worker")["t0"], 1);
        assert!(a.db.kg("up:worker").is_null());
        assert!(!host_setup_pending(&a, "worker"));
        assert!(work.is_dir());

        a.db.0
            .lock()
            .unwrap()
            .execute_batch(
                "insert into hs(id,ssh,dk,ln,ci,gb,raw,on_,t0,no,cpu)
                 values('delete-me','',0,1,1,50,1,1,2,'',0);",
            )
            .unwrap();
        a.db.ks("up:delete-me", &json!(true));
        a.db.ks("host_setup:delete-me", &json!({"pending": true}));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch(
                "create trigger ignore_host_delete before delete on hs when old.id='delete-me'
                 begin select raise(ignore); end;",
            )
            .unwrap();
        assert_eq!(
            post_host(&a, json!({"op":"del","id":"delete-me"}))
                .await
                .status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            a.db.n("select count(*) from hs where id='delete-me'", pa![]),
            1
        );
        assert_eq!(a.db.kg("up:delete-me"), json!(true));
        assert!(host_setup_pending(&a, "delete-me"));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger ignore_host_delete")
            .unwrap();

        assert_eq!(
            post_host(&a, json!({"op":"del","id":"delete-me"}))
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            a.db.n("select count(*) from hs where id='delete-me'", pa![]),
            0
        );
        assert!(a.db.kg("up:delete-me").is_null());
        assert!(!host_setup_pending(&a, "delete-me"));
        assert_eq!(
            post_host(&a, json!({"op":"del","id":"delete-me"}))
                .await
                .status(),
            StatusCode::OK
        );

        std::mem::drop(a);
        cleanup.cleanup().unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pending_host_setup_survives_reopen_and_can_be_retried() {
        let root =
            std::env::temp_dir().join(format!("apollo-host-reopen-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let cleanup = crate::test_support::TempDirGuard::new(root.clone());
        let database = root.join("office.db");
        let db = crate::db::Db::open(&database).unwrap();
        db.0.lock()
            .unwrap()
            .execute_batch(
                "insert into hs(id,ssh,dk,ln,ci,gb,raw,on_,t0,no,cpu)
                 values('worker','',0,1,1,50,1,1,1,'',0);
                 insert into rp(full,ci,on_) values('o/r','true',1);",
            )
            .unwrap();
        crate::test_support::bind_scheduler_fixtures(&db);
        let job = db.jnew(
            "o/r",
            1,
            "fix",
            "fixture",
            "",
            "ready",
            "",
            json!({}),
            None,
            0.0,
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            root.clone(),
            47303,
            "apollo-office".into(),
        ));
        let work = root.join("work");
        std::fs::write(&work, "not a directory").unwrap();
        let set_worker = || {
            json!({
                "op":"set", "id":"worker", "ssh":"", "dk":false, "raw":true,
                "ln":2, "ci":3, "gb":80, "on":true, "no":"owner/repo", "cpu":4
            })
        };

        let failed = post_host(&a, set_worker()).await;
        assert_eq!(failed.status(), StatusCode::OK);
        let failed_body = to_bytes(failed.into_body(), 4096).await.unwrap();
        let failed_value: Value = serde_json::from_slice(&failed_body).unwrap();
        assert_eq!(failed_value["ok"], false);
        assert!(host_setup_pending(&a, "worker"));
        assert!(a.host_setup.lock().unwrap().is_empty());
        assert!(!crate::pipe::admit(&a, "o/r", "worker", job));
        assert_eq!(try_cfg(&a).unwrap()["hosts"][0]["setup_pending"], true);
        drop(a);

        std::fs::remove_file(&work).unwrap();
        let reopened = crate::db::Db::open(&database).unwrap();
        let b = std::sync::Arc::new(crate::app::App::new(
            reopened,
            root.clone(),
            47303,
            "apollo-office".into(),
        ));
        assert!(host_setup_pending(&b, "worker"));
        let status = try_cfg(&b).unwrap()["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|host| host["id"] == "worker")
            .unwrap()
            .clone();
        assert_eq!(status["setup_pending"], true);
        assert!(!crate::pipe::admit(&b, "o/r", "worker", job));

        let retry = post_host(&b, set_worker()).await;
        assert_eq!(retry.status(), StatusCode::OK);
        let retry_body = to_bytes(retry.into_body(), 4096).await.unwrap();
        let retry_value: Value = serde_json::from_slice(&retry_body).unwrap();
        assert_eq!(retry_value["ok"], true);
        assert!(!host_setup_pending(&b, "worker"));
        assert!(work.is_dir());
        let ready = try_cfg(&b).unwrap()["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|host| host["id"] == "worker")
            .unwrap()
            .clone();
        assert_eq!(ready["setup_pending"], false);
        assert!(crate::pipe::admit(&b, "o/r", "worker", job));
        drop(b);
        cleanup.cleanup().unwrap();
    }

    #[test]
    fn legacy_merged_followups_keep_reported_bug_provenance() {
        let legacy = json!({
            "id": 1,
            "repo": "o/r",
            "num": 0,
            "kind": "fix",
            "d": {
                "title": "follow-up",
                "body": "verified request",
                "after": 17,
                "source_comments": ["review-comment-1"]
            }
        });
        assert_eq!(work_class(&legacy), "reported_bug");
        assert_eq!(
            external_job_source(&legacy),
            json!("merged PR o/r comments")
        );

        let current = json!({
            "id": 2,
            "repo": "o/r",
            "num": 0,
            "kind": "fix",
            "d": {
                "title": "follow-up",
                "body": "verified request",
                "after": 17,
                "source_comments": ["review-comment-1"],
                "ext": {"src": "merged PR o/r comments"}
            }
        });
        assert_eq!(work_class(&current), "reported_bug");
        assert_eq!(
            external_job_source(&current),
            json!("merged PR o/r comments")
        );

        let malformed = json!({
            "id": 3,
            "repo": "o/r",
            "num": 0,
            "kind": "fix",
            "d": {"title":"follow-up", "body":"verified", "ext":{}}
        });
        assert_eq!(work_class(&malformed), "discovered_bug");
        assert_eq!(external_job_source(&malformed), Value::Null);

        let padded_source = json!({
            "id": 4,
            "repo": "o/r",
            "num": 0,
            "kind": "fix",
            "d": {
                "title": "follow-up",
                "body": "verified request",
                "after": 17,
                "source_comments": ["review-comment-1"],
                "ext": {"src": " merged PR o/r comments "}
            }
        });
        assert_eq!(work_class(&padded_source), "discovered_bug");
        assert_eq!(external_job_source(&padded_source), Value::Null);

        let db = crate::db::Db::mem();
        for (job, expected) in [
            (&legacy, "reported_bug"),
            (&current, "reported_bug"),
            (&malformed, "discovered_bug"),
            (&padded_source, "discovered_bug"),
        ] {
            db.run(
                "insert into jobs(repo,num,kind,st,d) values('o/r',0,'fix','vet',?)",
                pa![job["d"].to_string()],
            );
            let work_class = db.one(
                &format!("select {WORK_CLASS_SQL} as class from jobs order by id desc limit 1"),
                pa![],
            );
            assert_eq!(work_class.unwrap()["class"], expected);
        }
    }

    #[test]
    fn work_class_sql_matches_rust_for_typed_flags_and_invalid_data() {
        let db = crate::db::Db::mem();
        let cases = [
            ("numeric opt", 1_i64, json!({"opt": 1}), "issue_bug"),
            ("numeric feat", 1_i64, json!({"feat": 1}), "issue_bug"),
            ("boolean opt", 1_i64, json!({"opt": true}), "optimization"),
            ("boolean feat", 1_i64, json!({"feat": true}), "feature"),
            ("array data", 0_i64, json!([]), "discovered_bug"),
        ];

        for (label, number, data, expected) in cases {
            let id = db.run(
                "insert into jobs(repo,num,kind,st,d) values('o/r',?,'fix','vet',?)",
                pa![number, data.to_string()],
            );
            let job = db.one("select * from jobs where id=?", pa![id]).unwrap();
            let detail_class = work_class(&job);
            let list_class = db.one(
                &format!("select {WORK_CLASS_SQL} as class from jobs where id=?"),
                pa![id],
            );
            assert_eq!(detail_class, expected, "Rust detail class for {label}");
            assert_eq!(
                list_class.unwrap()["class"],
                expected,
                "list/history SQL class for {label}"
            );
        }

        let id = db.run(
            "insert into jobs(repo,num,kind,st,d) values('o/r',0,'fix','vet',?)",
            pa!["not-json"],
        );
        let job = db.one("select * from jobs where id=?", pa![id]).unwrap();
        assert_eq!(work_class(&job), "discovered_bug");
        let list_class = db.one(
            &format!("select {WORK_CLASS_SQL} as class from jobs where id=?"),
            pa![id],
        );
        assert_eq!(list_class.unwrap()["class"], "discovered_bug");
    }

    #[test]
    fn steward_state_reports_full_totals_even_when_pr_preview_is_limited() {
        let db = crate::db::Db::mem();
        db.run(
            "insert into rp(full,on_) values('o/large',1),('o/legacy',1)",
            pa![],
        );
        let large_prs: Vec<Value> = (1..=60)
            .map(|number| json!({"number":number,"state":"draft","priority":8}))
            .collect();
        db.ks(
            "steward:o/large",
            &json!({
                "summary":{
                    "total":112,"blocked":108,"review_requested":1,"ci_failed":2,
                    "draft":4,"overlap":3,
                    "states":{"draft":4,"conflito":1,"duplicado_possivel":2,"sobreposicao":1,
                        "ci_falhou":2,"ci_pendente":80,"revisao_pendente":18,"revisao_final_necessaria":4}
                },
                "prs":large_prs
            }),
        );
        db.ks(
            "steward:o/legacy",
            &json!({"summary":{"total":2},"prs":[{"state":"conflito"},{"state":"draft"}]}),
        );
        db.ks("steward:error:o/large", &json!("fixture error"));
        db.ks("steward:error:o/legacy", &json!({"code":"fixture"}));
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));

        let state = try_pr_steward_state(&a).unwrap();
        assert_eq!(state["total"], 114);
        assert_eq!(state["blocked"], 110);
        assert_eq!(state["states"]["draft"], 5);
        assert_eq!(state["states"]["ci_pendente"], 80);
        assert_eq!(state["states"]["conflito"], 2);
        assert_eq!(state["prs"].as_array().unwrap().len(), 40);
        assert_eq!(state["repos"][0]["total"], 112);
        assert_eq!(state["repos"][0]["states"]["revisao_pendente"], 18);
        assert_eq!(state["repos"][0]["error"], "fixture error");
        assert_eq!(state["repos"][1]["error"], json!({"code":"fixture"}));
    }

    #[test]
    fn issue_backlog_groups_full_counts_without_leaking_other_repositories() {
        let db = crate::db::Db::mem();
        db.run(
            "insert into rp(full,ci,on_,iss) values
             ('o/b','',1,1),('o/a','true',1,1),('o/empty','true',1,1),
             ('o/off','true',0,1),('o/noissues','true',1,0)",
            pa![],
        );
        for number in 1..=82 {
            db.run(
                "insert into github_issues(repo,num,title,url,updated)
                 values('o/a',?,'issue','','2026-01-01')",
                pa![number],
            );
        }
        db.run(
            "insert into github_issues(repo,num,title,url,updated,skip_reason,is_open)
             values ('o/a',83,'filtered','','2026-01-02','skip',1),
             ('o/a',84,'closed','','2026-01-03','',0),
             ('o/b',1,'waiting','','2026-01-01','',1),
             ('o/b',2,'blocked','','2026-01-02','',1),
             ('o/off',1,'disabled','','2026-01-01','',1),
             ('o/noissues',1,'disabled intake','','2026-01-01','',1)",
            pa![],
        );
        db.run(
            "insert into jobs(repo,num,kind,st) values('o/b',2,'fix','drop')",
            pa![],
        );
        db.ks("iscan:o/b", &json!({"at":123}));
        db.run("insert into kv(k,v) values('iscan:o/empty','{')", pa![]);
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));

        let (rows, summary) = try_issue_backlog(&a).unwrap();
        assert_eq!(rows.len(), 80);
        assert_eq!(summary.len(), 3);
        assert_eq!(summary[0]["repo"], "o/a");
        assert_eq!(summary[0]["open"], 83);
        assert_eq!(summary[0]["waiting"], 82);
        assert_eq!(summary[0]["filtered"], 1);
        assert_eq!(summary[0]["blocked"], 0);
        assert_eq!(summary[0]["intake_ready"], true);
        assert!(summary[0]["scan"].is_null());
        assert_eq!(summary[1]["repo"], "o/b");
        assert_eq!(summary[1]["open"], 2);
        assert_eq!(summary[1]["waiting"], 1);
        assert_eq!(summary[1]["blocked"], 1);
        assert_eq!(summary[1]["filtered"], 0);
        assert_eq!(summary[1]["intake_ready"], false);
        assert_eq!(summary[1]["scan"], json!({"at":123}));
        assert_eq!(summary[2]["repo"], "o/empty");
        assert_eq!(summary[2]["scan"], Value::Null);
        assert_eq!(summary[2]["open"], 0);
        assert_eq!(summary[2]["waiting"], 0);
        assert!(rows
            .iter()
            .all(|row| row["repo"] == "o/a" || row["repo"] == "o/b"));
    }

    #[test]
    fn steward_preview_matches_stable_sort_across_repositories() {
        let db = crate::db::Db::mem();
        db.run(
            "insert into rp(full,on_) values('o/b',1),('o/a',1),('o/off',0)",
            pa![],
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));

        for n in [0, 39, 40, 41, 160] {
            let mut expected = Vec::new();
            for repo in ["o/a", "o/b"] {
                let rows: Vec<Value> = (0..n)
                    .map(|number| {
                        let priority = match number % 6 {
                            0 => json!(-1),
                            1 => json!(1),
                            2 => json!("invalid"),
                            3 => Value::Null,
                            4 => json!(9),
                            _ => json!(0.5),
                        };
                        json!({
                            "number":number,"title":format!("PR {number}"),
                            "url":"https://example.test","state":"draft",
                            "priority":priority,"next_action":"review"
                        })
                    })
                    .collect();
                for pr in &rows {
                    expected.push(json!({
                        "repo":repo,"num":pr["number"],"title":pr["title"],
                        "url":pr["url"],"state":pr["state"],
                        "priority":pr["priority"],"next_action":pr["next_action"]
                    }));
                }
                a.db.ks(&format!("steward:{repo}"), &json!({"prs":rows}));
            }
            a.db.ks(
                "steward:o/off",
                &json!({"prs":[{"number":999,"priority":-100}]}),
            );
            expected.sort_by_key(|pr| pr["priority"].as_i64().unwrap_or(9));
            expected.truncate(40);

            let state = try_pr_steward_state(&a).unwrap();
            assert_eq!(state["prs"], json!(expected));
            assert_eq!(state["total"], 2 * n);
            assert_eq!(state["blocked"], 2 * n);
            assert_eq!(state["states"]["draft"], 2 * n);
        }
    }

    #[test]
    fn state_daily_totals_exclude_future_completions() {
        let db = crate::db::Db::mem();
        let at = now();
        for (repo, stamp) in [
            ("a", at - 1000),
            ("b", at - 2000),
            ("b", at + 600_000),
            ("c", at - 90_000_000),
        ] {
            db.run(
                "insert into jobs(repo,st,t0,t1) values(?,'done',?,?)",
                pa![repo.to_owned(), stamp - 1, stamp],
            );
        }
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let snapshot = state(&a);
        assert_eq!(snapshot["done24"], 2);
        assert_eq!(
            snapshot["done24ByRepo"],
            json!([{"repo":"a","n":1},{"repo":"b","n":1}])
        );
        assert_eq!(snapshot["prod24"], json!([{"g":0,"n":2}]));
    }

    #[test]
    fn state_host_setup_diagnostics_preserve_pending_active_and_uncertain_states() {
        let db = crate::db::Db::mem();
        db.run(
            "insert into hs(id,on_) values('clear',0),('pending',0),('active',0),('uncertain',0)",
            pa![],
        );
        for id in ["pending", "active", "uncertain"] {
            db.ks(&host_setup_key(id), &json!({"host":id}));
        }
        let app = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        app.host_setup.lock().unwrap().insert("active".into());
        app.host_setup_uncertain
            .lock()
            .unwrap()
            .insert("uncertain".into());

        let hosts = state(&app)["diag"]["hosts"].as_array().unwrap().clone();
        let host = |id: &str| {
            hosts
                .iter()
                .find(|entry| entry["id"] == id)
                .unwrap_or_else(|| panic!("missing host {id}"))
        };
        assert_eq!(host("clear")["setup_pending"], false);
        assert_eq!(host("pending")["setup_pending"], true);
        assert_eq!(host("active")["preparing"], true);
        assert_eq!(host("active")["setup_pending"], false);
        assert_eq!(host("uncertain")["setup_uncertain"], true);
        assert_eq!(host("uncertain")["setup_pending"], false);
    }

    #[test]
    fn state_host_diagnostics_batch_setup_and_readiness_lookups() {
        let db = crate::db::Db::mem();
        for id in ["clear", "pending", "active", "uncertain", "ready"] {
            db.run("insert into hs(id,on_) values(?,0)", pa![id.to_string()]);
        }
        for id in ["pending", "active", "uncertain"] {
            db.ks(&format!("host_setup:{id}"), &json!({}));
        }
        db.ks("up:ready", &json!(true));
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        a.host_setup.lock().unwrap().insert("active".into());
        a.host_setup_uncertain
            .lock()
            .unwrap()
            .insert("uncertain".into());

        let snapshot = state(&a);
        let host_state = |id: &str| {
            snapshot["diag"]["hosts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|host| host["id"] == id)
                .unwrap()
        };
        assert_eq!(host_state("clear")["setup_pending"], false);
        assert_eq!(host_state("pending")["setup_pending"], true);
        assert_eq!(host_state("active")["preparing"], true);
        assert_eq!(host_state("active")["setup_pending"], false);
        assert_eq!(host_state("uncertain")["setup_uncertain"], true);
        assert_eq!(host_state("uncertain")["setup_pending"], false);
        assert_eq!(host_state("ready")["up"], true);
        assert_eq!(host_state("clear")["up"], false);
    }

    #[test]
    fn state_queue_summary_matches_detailed_blockers_without_listing() {
        let db = crate::db::Db::mem();
        db.run(
            "insert into rp(full,ci,on_,bud) values('o/off','true',0,0)",
            pa![],
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let oldest = a.db.jnew(
            "o/off",
            1,
            "fix",
            "old",
            "",
            "ready",
            "",
            json!({}),
            None,
            0.0,
        );
        let cooling = a.db.jnew(
            "o/off",
            2,
            "fix",
            "cooling",
            "",
            "ready",
            "",
            json!({}),
            None,
            0.0,
        );
        let assigned = a.db.jnew(
            "o/off",
            3,
            "fix",
            "assigned",
            "",
            "ready",
            "",
            json!({}),
            None,
            0.0,
        );
        let pinned = a.db.jnew(
            "o/off",
            4,
            "fix",
            "pinned",
            "",
            "submit",
            "",
            json!({}),
            None,
            0.0,
        );
        let settled = a.db.jnew(
            "o/off",
            0,
            "hunt",
            "settled",
            "",
            "ready",
            "",
            json!({"hunter_result":{}}),
            None,
            0.0,
        );
        let created = crate::db::now() - 60_000;
        a.db.run("update jobs set t0=? where id=?", pa![created, oldest]);
        a.db.run("update jobs set t0=0 where id=?", pa![cooling]);
        a.db.set_job_schedule(cooling, None, &[oldest]).unwrap();
        a.db.run(
            "update job_schedule set retry_after=?,retry_reason='cooldown' where job=?",
            pa![crate::db::now() + 600_000, cooling],
        );
        a.lk.lock().unwrap().insert(assigned);
        let detailed = crate::pipe::queue_explain(&a, 50).unwrap();
        let summary = crate::pipe::queue_summary(&a).unwrap();
        let limited = crate::pipe::queue_explain(&a, 1).unwrap();
        assert_eq!(limited["jobs"].as_array().unwrap().len(), 1);
        assert_eq!(limited["blocked_counts"], detailed["blocked_counts"]);
        assert_eq!(limited["eligible_total"], detailed["eligible_total"]);
        assert_eq!(limited["next"], detailed["next"]);
        let diagnostics = state(&a)["ops"]["queue_diagnostics"].clone();
        for key in [
            "unassigned_total",
            "eligible_total",
            "blocked_counts",
            "job_age_known",
        ] {
            assert_eq!(summary[key], detailed[key], "{key}");
            assert_eq!(diagnostics[key], detailed[key], "{key}");
        }
        assert_eq!(summary["unassigned_total"], 3);
        assert_eq!(summary["job_age_known"], 2);
        assert_eq!(
            summary["oldest_unassigned_job_age_ms"],
            summary["generated_at"].as_i64().unwrap() - created
        );
        assert_eq!(summary["blocked_counts"]["retry_cooldown"], 1);
        assert_eq!(summary["blocked_counts"]["dependencies_pending"], 1);
        assert_eq!(summary["blocked_counts"]["repository_disabled"], 2);
        assert!(summary.get("jobs").is_none());
        assert!(summary.get("next").is_none());
        assert_eq!(detailed["reconciling_hunter_results"], 1);
        assert!(detailed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|j| j["id"] == pinned));
        assert!(detailed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|j| j["id"] != settled));
        // Both views must still fail closed on unreadable job metadata.
        a.db.0
            .lock()
            .unwrap()
            .execute(
                "update jobs set d=? where id=?",
                rusqlite::params!["{bad", oldest],
            )
            .unwrap();
        assert!(crate::pipe::queue_summary(&a).is_err());
        assert!(crate::pipe::queue_explain(&a, 50).is_err());
    }

    #[test]
    fn state_counts_only_unadmitted_ready_and_submit_jobs() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(full,ci,on_) values('o/r','true',1)", pa![]);
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        assert_eq!(state(&a)["ops"]["waiting"], 0);
        let mut ids = Vec::new();
        for (num, st) in [(1, "ready"), (2, "submit"), (3, "ready"), (4, "done")] {
            ids.push(a.db.jnew("o/r", num, "fix", "test", "", st, "", json!({}), None, 0.0));
        }
        assert_eq!(state(&a)["ops"]["waiting"], 3);
        {
            let mut admitted = a.lk.lock().unwrap();
            admitted.extend([ids[0], ids[1], ids[3], i64::MAX]);
        }
        let admitted = a.lk.lock().unwrap().clone();
        let admitted_state = state(&a);
        assert_eq!(admitted_state["ops"]["waiting"], 1);
        assert_eq!(admitted_state["w"]["submit"]["n"], 1);
        assert_eq!(admitted_state["w"]["submit"]["job"], ids[1]);
        assert_eq!(*a.lk.lock().unwrap(), admitted);
        assert_eq!(a.db.jg(ids[0]).unwrap().st, "ready");
        assert_eq!(a.db.jg(ids[1]).unwrap().st, "submit");
        a.lk.lock().unwrap().insert(ids[2]);
        assert_eq!(state(&a)["ops"]["waiting"], 0);
        a.lk.lock().unwrap().remove(&ids[1]);
        let unsubmitted_state = state(&a);
        assert_eq!(unsubmitted_state["ops"]["waiting"], 1);
        assert!(unsubmitted_state["w"]["submit"]["n"].is_null());
    }

    #[test]
    fn state_exposes_staged_route_and_only_checkpoint_summaries() {
        let db = crate::db::Db::mem();
        db.ks(
            "set",
            &json!({
                "staged_tdd": true,
                "staged_repos": ["o/r"],
                "md": {"fixer": "ollama:qwen3:8b", "reviewer": "cc:opus"}
            }),
        );
        db.run(
            "insert into rp(full,on_) values(?,1)",
            pa!["o/r".to_string()],
        );
        db.jnew("o/r", 1, "fix", "bug", "", "fix", "", json!({
            "staged_red": {"stage": "committed", "test_commit": "red-sha", "test_cmd": "private command"},
            "staged_green": {"commit": "green-sha", "js": {"private": "result"}}
        }), None, 0.0);
        db.run(
            "insert into jobs(id,repo,num,kind,title,url,st,t1) values(?,?,?,?,?,?,?,?)",
            pa![
                99,
                "o/r".to_string(),
                2,
                "fix".to_string(),
                "recent done".to_string(),
                "".to_string(),
                "done".to_string(),
                now()
            ],
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));

        let snapshot = state(&a);
        assert_eq!(snapshot["tdd"]["active"], true);
        assert_eq!(snapshot["tdd"]["primary"], "ollama:qwen3:8b");
        assert_eq!(snapshot["tdd"]["reviewer"], "cc:opus");
        assert_eq!(snapshot["q"][0]["red_stage"], "committed");
        assert_eq!(snapshot["q"][0]["red_commit"], "red-sha");
        assert_eq!(snapshot["q"][0]["green_commit"], "green-sha");
        assert_eq!(snapshot["rp"][0]["repo"], "o/r");
        assert_eq!(snapshot["done24"], 1);
        assert_eq!(snapshot["done24ByRepo"][0]["n"], 1);
        assert_eq!(snapshot["byRepo"][0]["repo"], "o/r");
        assert!(!snapshot.to_string().contains("private command"));
        assert!(!snapshot.to_string().contains("private result"));
    }

    #[test]
    fn history_cleanup_preserves_active_dependencies_and_rolls_back() {
        let db = crate::db::Db::mem();
        db.0.lock().unwrap().execute_batch(
            "insert into jobs(id,repo,st,pr) values(1,'o/r','done',1),(2,'o/r','ready',null),(3,'o/r','done',3);
             insert into prs(repo,num,st) values('o/r',1,'merged');
             insert into job_dependencies(job,prerequisite) values(2,1);
             insert into job_schedule(job) values(1),(2),(3);
             create trigger fail_history before delete on job_schedule begin select raise(abort,'injected'); end;",
        ).unwrap();
        assert!(clear_job_history(&db).is_err());
        assert_eq!(db.n("select count(*) from jobs", pa![]), 3);
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger fail_history")
            .unwrap();
        clear_job_history(&db).unwrap();
        assert_eq!(db.n("select count(*) from jobs", pa![]), 2);
        assert_eq!(db.n("select count(*) from job_schedule", pa![]), 2);
        assert!(db.schedule_eligible(2, "o/r", now()).unwrap());
        db.run("update jobs set st='done' where id=2", pa![]);
        clear_job_history(&db).unwrap();
        assert_eq!(db.n("select count(*) from jobs", pa![]), 0);
        assert_eq!(db.n("select count(*) from job_dependencies", pa![]), 0);
        assert_eq!(db.n("select count(*) from job_schedule", pa![]), 0);
    }

    #[test]
    fn history_cleanup_preserves_receipt_job_evidence() {
        let root =
            std::env::temp_dir().join(format!("apollo-history-receipts-{}", rand::random::<u64>()));
        std::fs::create_dir(&root).unwrap();
        let cleanup = crate::test_support::TempDirGuard::new(root.clone());
        let database = root.join("office.db");
        let writer = crate::db::Db::open(&database).unwrap();
        let reader = crate::db::Db::open(&database).unwrap();
        writer
            .0
            .lock()
            .unwrap()
            .execute_batch(
                "insert into rp(on_,full) values(1,'o/r');
                 insert into jobs(id,repo,st) values(1,'o/r','done'),(2,'o/r','drop');
                 insert into job_schedule(job) values(1),(2);",
            )
            .unwrap();
        let receipt = writer
            .reserve_provider_usage(
                Some(1),
                "o/r".into(),
                "guard".into(),
                "anthropic:fixture".into(),
                false,
            )
            .unwrap();
        let before = writer.try_all("select * from cost", pa![]).unwrap();
        assert!(clear_job_history(&reader).is_err());
        assert_eq!(reader.try_all("select * from cost", pa![]).unwrap(), before);
        assert_eq!(reader.n("select count(*) from jobs", pa![]), 2);
        assert_eq!(reader.n("select count(*) from job_schedule", pa![]), 2);
        writer
            .finish_provider_usage(&receipt, [1, 0, 0, 0], Some(0.0), true)
            .unwrap();

        // Simulate an unresolved or malformed receipt without changing real usage.
        for (state, complete) in [("uncertain", 0), ("settled", 0)] {
            writer.run(
                "update cost set state=?,usage_complete=?",
                pa![state.to_string(), complete],
            );
            let before = writer.try_all("select * from cost", pa![]).unwrap();
            assert!(clear_job_history(&reader).is_err());
            assert_eq!(reader.try_all("select * from cost", pa![]).unwrap(), before);
            assert_eq!(reader.n("select count(*) from jobs", pa![]), 2);
            assert_eq!(reader.n("select count(*) from job_schedule", pa![]), 2);
        }
        writer.run("update cost set usage_complete=1", pa![]);
        writer.run(
            "create trigger inject_pending after delete on jobs when old.id=1 begin insert into cost(job,state,usage_complete) values(old.id,'uncertain',0); end",
            pa![],
        );
        let before = writer.try_all("select * from cost", pa![]).unwrap();
        assert!(clear_job_history(&reader).is_err());
        assert_eq!(reader.try_all("select * from cost", pa![]).unwrap(), before);
        assert_eq!(reader.n("select count(*) from jobs", pa![]), 2);
        writer.run("drop trigger inject_pending", pa![]);
        clear_job_history(&reader).unwrap();
        assert_eq!(writer.n("select count(*) from jobs", pa![]), 0);
        assert_eq!(writer.n("select count(*) from job_schedule", pa![]), 0);
        assert_eq!(writer.try_all("select * from cost", pa![]).unwrap(), before);
        drop(reader);
        drop(writer);
        cleanup.cleanup().unwrap();
    }

    #[tokio::test]
    async fn history_cleanup_rolls_back_if_orphan_quarantine_delete_is_ignored() {
        let db = crate::db::Db::mem();
        db.0.lock()
            .unwrap()
            .execute_batch(
                "insert into jobs(id,repo,st,pr) values(1,'o/r','done',1);
             insert into vet_ready_intent_quarantine(job,reason,payload,record_key,quarantined_at)
               values(999,'fixture','{}','[]',1);
             create trigger ignore_history_quarantine before delete on vet_ready_intent_quarantine
               when old.job=999 begin select raise(ignore); end;",
            )
            .unwrap();
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let request = || {
            api(
                &a,
                &Method::POST,
                "/api/danger",
                "",
                json!({"op":"history"}),
            )
        };

        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        assert_eq!(a.db.n("select count(*) from jobs where id=1", pa![]), 1);
        assert_eq!(
            a.db.n(
                "select count(*) from vet_ready_intent_quarantine where job=999",
                pa![]
            ),
            1
        );
        assert_eq!(
            a.db.n(
                "select count(*) from ev where m like 'job history cleared%'",
                pa![]
            ),
            0
        );

        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger ignore_history_quarantine")
            .unwrap();
        assert_eq!(request().await.status(), StatusCode::OK);
        assert_eq!(a.db.n("select count(*) from jobs where id=1", pa![]), 0);
        assert_eq!(
            a.db.n(
                "select count(*) from vet_ready_intent_quarantine where job=999",
                pa![]
            ),
            0
        );
        assert_eq!(
            a.db.n(
                "select count(*) from ev where m like 'job history cleared%'",
                pa![]
            ),
            1
        );
    }

    #[test]
    fn history_cleanup_rolls_back_and_recovers_for_ignored_delete_targets() {
        let cases = [
            (
                "eligible jobs",
                "insert into jobs(id,repo,st,pr) values(1,'o/r','done',1);",
                "create trigger ignore_history before delete on jobs when old.id=1 begin select raise(ignore); end;",
                "select count(*) from jobs where id=1",
            ),
            (
                "orphan schedules",
                r#"insert into jobs(id,repo,st,pr) values(1,'o/r','done',1);
                   insert into job_schedule(job) values(999);"#,
                r#"create trigger ignore_history before delete on job_schedule
                   when old.job=999 begin select raise(ignore); end;"#,
                "select count(*) from job_schedule where job=999",
            ),
            (
                "orphan dependencies",
                r#"insert into jobs(id,repo,st,pr) values(1,'o/r','done',1);
                   insert into job_dependencies(job,prerequisite) values(999,1);"#,
                r#"create trigger ignore_history before delete on job_dependencies
                   when old.job=999 begin select raise(ignore); end;"#,
                "select count(*) from job_dependencies where job=999",
            ),
            (
                "quarantine records",
                r#"insert into jobs(id,repo,st,pr) values(1,'o/r','done',1);
                   insert into vet_ready_intent_quarantine(job,reason,payload,record_key,quarantined_at)
                   values(999,'fixture','{}','[]',1);"#,
                r#"create trigger ignore_history before delete on vet_ready_intent_quarantine
                   when old.job=999 begin select raise(ignore); end;"#,
                "select count(*) from vet_ready_intent_quarantine where job=999",
            ),
            (
                "Vet intents",
                r#"insert into jobs(id,repo,st,pr) values(1,'o/r','ready',1);
                   insert into vet_ready_intents(
                     job,repo,kind,num,source_title,source_url,source_why,source_d,source_prio,
                     source_t0,source_t1,title,why,data,prio,flow_target,message,created_at
                   ) values(
                     1,'o/r','fix',1,'source','https://example.test/1','','{}',0,1,1,
                     'title','','{}',0,'flow','message',1
                   );"#,
                r#"create trigger ignore_history before delete on vet_ready_intents
                   when old.job=1 begin select raise(ignore); end;"#,
                "select count(*) from vet_ready_intents where job=1",
            ),
            (
                "fix attempts",
                r#"insert into jobs(id,repo,st,pr) values(1,'o/r','done',1);
                   insert into fix_attempts(id,job,attempt,model,started)
                   values(99,999,1,'fixture',1);"#,
                r#"create trigger ignore_history before delete on fix_attempts
                   when old.id=99 begin select raise(ignore); end;"#,
                "select count(*) from fix_attempts where id=99",
            ),
            (
                "lesson exposures",
                r#"insert into jobs(id,repo,st,pr) values(1,'o/r','done',1);
                   insert into kv(k,v) values('lesson_exposure:99:999:1','{}');"#,
                r#"create trigger ignore_history before delete on kv
                   when old.k='lesson_exposure:99:999:1' begin select raise(ignore); end;"#,
                "select count(*) from kv where k='lesson_exposure:99:999:1'",
            ),
            (
                "events",
                r#"insert into jobs(id,repo,st,pr) values(1,'o/r','done',1);
                   insert into ev(id,t,w,m,j) values(99,1,'fixture','fixture',null);"#,
                r#"create trigger ignore_history before delete on ev
                   when old.id=99 begin select raise(ignore); end;"#,
                "select count(*) from ev where id=99",
            ),
        ];

        for (name, setup_sql, trigger_sql, remaining_sql) in cases {
            let db = crate::db::Db::mem();
            {
                let c = db.0.lock().unwrap();
                c.execute_batch(setup_sql).unwrap();
                c.execute_batch(trigger_sql).unwrap();
            }
            assert!(clear_job_history(&db).is_err(), "{name}");
            assert_eq!(db.n(remaining_sql, pa![]), 1, "{name}");
            db.0.lock()
                .unwrap()
                .execute_batch("drop trigger ignore_history")
                .unwrap();
            clear_job_history(&db).unwrap();
            assert_eq!(db.n(remaining_sql, pa![]), 0, "{name}");
        }
    }

    #[test]
    fn history_cleanup_rejects_triggers_that_recreate_deleted_targets() {
        let cases = [
            (
                "terminal job",
                "insert into jobs(id,repo,st,pr) values(1,'o/r','done',1);",
                r#"create trigger restore_history_job after delete on jobs when old.id=1
                   begin insert into jobs(id,repo,st,pr) values(old.id,old.repo,'ready',old.pr); end;"#,
                "select count(*) from jobs where id=1 and st='done'",
                "select count(*) from jobs where id=1",
            ),
            (
                "orphan schedule",
                r#"insert into jobs(id,repo,st,pr) values(1,'o/r','done',1);
                   insert into job_schedule(job) values(999);"#,
                r#"create trigger restore_history_schedule after delete on job_schedule when old.job=999
                   begin
                     insert into jobs(id,repo,st,pr) values(old.job,'o/r','ready',null);
                     insert into job_schedule(job) values(old.job);
                   end;"#,
                "select count(*) from job_schedule where job=999",
                "select count(*) from job_schedule where job=999",
            ),
            (
                "attempt moved to active job",
                r#"insert into jobs(id,repo,st,pr) values(1,'o/r','done',1),(2,'o/r','ready',2);
                   insert into fix_attempts(id,job,attempt,model,started)
                   values(99,1,1,'fixture',1);"#,
                r#"create trigger move_history_attempt after delete on jobs when old.id=1
                   begin update fix_attempts set job=2 where id=99; end;"#,
                "select count(*) from fix_attempts where id=99 and job=1",
                "select count(*) from fix_attempts where id=99",
            ),
            (
                "exposure reattributed by trigger",
                r#"insert into jobs(id,repo,st,pr) values(2,'o/r','ready',2);
                   insert into fix_attempts(id,job,attempt,model,started)
                   values(99,999,1,'fixture',1),(100,2,1,'fixture',1);
                   insert into kv(k,v) values('lesson_exposure:99:999:1','{}');"#,
                r#"create trigger move_history_exposure after delete on fix_attempts when old.id=99
                   begin
                     update kv set rowid=rowid+10000,k='lesson_exposure:100:2:1'
                     where k='lesson_exposure:99:999:1';
                   end;"#,
                "select count(*) from kv where k='lesson_exposure:99:999:1'",
                "select count(*) from kv where k in ('lesson_exposure:99:999:1','lesson_exposure:100:2:1')",
            ),
        ];

        for (name, setup_sql, trigger_sql, rollback_sql, remaining_sql) in cases {
            let db = crate::db::Db::mem();
            {
                let c = db.0.lock().unwrap();
                c.execute_batch(setup_sql).unwrap();
                c.execute_batch(trigger_sql).unwrap();
            }
            assert!(clear_job_history(&db).is_err(), "{name}");
            assert_eq!(db.n(rollback_sql, pa![]), 1, "{name} rollback");
            if name == "orphan schedule" {
                assert_eq!(db.n("select count(*) from jobs where id=999", pa![]), 0);
            }
            if name == "exposure reattributed by trigger" {
                assert_eq!(
                    db.n(
                        "select count(*) from kv where k='lesson_exposure:100:2:1'",
                        pa![]
                    ),
                    0
                );
            }
            db.0.lock()
                .unwrap()
                .execute_batch(
                    "drop trigger if exists restore_history_job;
                     drop trigger if exists restore_history_schedule;
                     drop trigger if exists move_history_attempt;
                     drop trigger if exists move_history_exposure;",
                )
                .unwrap();
            clear_job_history(&db).unwrap();
            assert_eq!(db.n(remaining_sql, pa![]), 0, "{name} recovery");
        }
    }

    #[test]
    fn history_cleanup_preserves_jobs_with_unknown_dependent_state() {
        let db = crate::db::Db::mem();
        db.0.lock()
            .unwrap()
            .execute_batch(
                "insert into jobs(id,repo,st,pr) values(1,'o/r','done',1),(2,'o/r',null,2);
             insert into job_dependencies(job,prerequisite) values(2,1);",
            )
            .unwrap();

        clear_job_history(&db).unwrap();

        assert_eq!(db.n("select count(*) from jobs", pa![]), 2);
    }

    #[test]
    fn owner_cancellation_and_repository_removal_preserve_publication_intents() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(on_,full) values(1,'o/r')", pa![]);
        for (id, key) in [
            (1, "fork_intent"),
            (2, "fix_push_intent"),
            (3, "local_rewrite_intent"),
        ] {
            let mut data = json!({"ap":true});
            data[key] = json!({"uncertain":true});
            db.run(
                "insert into jobs(id,repo,kind,st,d) values(?,'o/r','fix','ready',?)",
                pa![id, data.to_string()],
            );
            owner_job_transition(&db, id, false, false, &json!({})).unwrap();
            assert_eq!(db.jg(id).unwrap().st, "ready");
            assert_eq!(db.jg(id).unwrap().d, data);
            assert_eq!(db.kg(&format!("kill:{id}")), true);
            assert!(remove_repository(&db, "o/r").is_err());
        }
        assert_eq!(db.n("select count(*) from rp where full='o/r'", pa![]), 1);
    }

    #[test]
    fn repository_removal_is_atomic_and_cancels_parked_jobs() {
        let db = crate::db::Db::mem();
        db.0.lock().unwrap().execute_batch(
            "insert into rp(on_,full) values(1,'o/r'),(1,'other/r');
             insert into jobs(repo,st) values('o/r','ready'),('o/r','park'),('other/r','ready');
             create trigger fail_drop before update of st on jobs begin select raise(abort,'injected'); end;",
        ).unwrap();
        assert!(remove_repository(&db, "o/r").is_err());
        assert_eq!(db.n("select count(*) from rp", pa![]), 2);
        assert_eq!(db.n("select count(*) from jobs where st='drop'", pa![]), 0);
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger fail_drop")
            .unwrap();
        remove_repository(&db, "o/r").unwrap();
        assert_eq!(db.n("select count(*) from rp where full='o/r'", pa![]), 0);
        assert_eq!(db.n("select count(*) from jobs where st='drop'", pa![]), 2);
        assert_eq!(
            db.n(
                "select count(*) from jobs where repo='other/r' and st='ready'",
                pa![]
            ),
            1
        );
    }

    #[test]
    fn repository_deactivation_serializes_with_vet_admission() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(full,on_) values('o/r',1)", pa![]);
        db.run("insert into jobs(id,repo,st) values(42,'o/r','vet')", pa![]);
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let settings_app = std::sync::Arc::clone(&a);
        let settings = std::thread::spawn(move || {
            with_update_transition(&settings_app, || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                save_repo_settings(&settings_app.db, "o/r", &json!({"on_": false}), None)
            })
        });
        entered_rx.recv().unwrap();
        assert!(a.update_transition.try_lock().is_err());

        let vet_app = std::sync::Arc::clone(&a);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let vet = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            crate::wk::admit_vet(&vet_app, 42)
        });
        started_rx.recv().unwrap();
        release_tx.send(()).unwrap();

        assert!(settings.join().unwrap().is_ok());
        assert!(!vet.join().unwrap());
        assert_eq!(a.db.n("select on_ from rp where full='o/r'", pa![]), 0);
        assert!(a.vtk.lock().unwrap().is_empty());
    }

    #[test]
    fn vet_admission_finishes_before_repository_deactivation() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(full,on_) values('o/r',1)", pa![]);
        db.run("insert into jobs(id,repo,st) values(42,'o/r','vet')", pa![]);
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let (admitted_tx, admitted_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let vet_app = std::sync::Arc::clone(&a);
        let vet = std::thread::spawn(move || {
            with_update_transition(&vet_app, || {
                let admitted = crate::wk::admit_vet_locked(&vet_app, 42);
                admitted_tx.send(admitted).unwrap();
                release_rx.recv().unwrap();
                admitted
            })
        });
        assert!(admitted_rx.recv().unwrap());

        let settings_app = std::sync::Arc::clone(&a);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (saved_tx, saved_rx) = std::sync::mpsc::channel();
        let settings = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let result = with_update_transition(&settings_app, || {
                save_repo_settings(&settings_app.db, "o/r", &json!({"on_": false}), None)
            });
            saved_tx.send(result.is_ok()).unwrap();
            result
        });
        started_rx.recv().unwrap();
        assert!(saved_rx
            .recv_timeout(std::time::Duration::from_millis(25))
            .is_err());
        assert!(a.update_transition.try_lock().is_err());

        release_tx.send(()).unwrap();
        assert!(vet.join().unwrap());
        assert!(saved_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap());
        assert!(settings.join().unwrap().is_ok());
        assert_eq!(a.db.n("select on_ from rp where full='o/r'", pa![]), 0);
        assert!(a.vtk.lock().unwrap().contains(&42));
    }

    #[tokio::test]
    async fn repository_removal_blocks_reserved_work_and_cancels_queued_submission() {
        let db = crate::db::Db::mem();
        db.run(
            "insert into rp(on_,full) values(1,'o/r'),(1,'other/r')",
            pa![],
        );
        db.run(
            "insert into jobs(id,repo,st) values(1,'o/r','ready'),(2,'o/r','vet'),(3,'o/r','submit'),(4,'other/r','ready')",
            pa![],
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let request = || {
            api(
                &a,
                &Method::POST,
                "/api/repo",
                "",
                json!({"op":"del","full":"o/r"}),
            )
        };
        a.lk.lock().unwrap().insert(1);
        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        a.lk.lock().unwrap().clear();
        a.vtk.lock().unwrap().insert(2);
        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        a.vtk.lock().unwrap().clear();
        a.merge_in_progress.lock().unwrap().insert("o/r".into());
        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        a.merge_in_progress.lock().unwrap().clear();
        a.db.run("update jobs set st='fix' where id=1", pa![]);
        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        a.db.run("update jobs set st='ready' where id=1", pa![]);
        a.lk.lock().unwrap().insert(4);
        assert_eq!(request().await.status(), StatusCode::OK);
        assert_eq!(a.db.n("select count(*) from rp where full='o/r'", pa![]), 0);
        assert_eq!(a.db.jg(3).unwrap().st, "drop");
        assert_eq!(a.db.jg(4).unwrap().st, "ready");
    }

    #[test]
    fn owner_transitions_refuse_stale_approval_and_rollback_on_failure() {
        let db = crate::db::Db::mem();
        db.0.lock().unwrap().execute_batch(
            "insert into jobs(id,st,d) values(1,'approve','{\"h\":\"local\"}'),(2,'park','{}'),(3,'fix','{}');
             create trigger fail_owner before update on jobs begin select raise(abort,'injected'); end;",
        ).unwrap();
        assert!(owner_job_transition(&db, 1, true, false, &json!({"pt":"title"})).is_err());
        assert_eq!(db.jg(1).unwrap().st, "approve");
        assert!(owner_job_transition(&db, 2, false, false, &json!({})).is_err());
        assert_eq!(db.jg(2).unwrap().st, "park");
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger fail_owner")
            .unwrap();
        owner_job_transition(&db, 1, true, false, &json!({"pt":"title"})).unwrap();
        let j = db.jg(1).unwrap();
        assert_eq!(j.st, "submit");
        assert_eq!(j.d["h"], "local");
        assert_eq!(j.d["pt"], "title");
        assert_eq!(j.d["ap"], true);
        assert!(owner_job_transition(&db, 1, true, false, &json!({})).is_err());
        owner_job_transition(&db, 2, false, false, &json!({})).unwrap();
        assert_eq!(db.jg(2).unwrap().st, "drop");
        owner_job_transition(&db, 3, false, false, &json!({})).unwrap();
        assert_eq!(db.kg("kill:3"), json!(true));
        assert!(owner_job_transition(&db, 999, false, false, &json!({})).is_err());
        db.run(
            "insert into jobs(id,st) values(4,'ready'),(5,'approve'),(6,'approve')",
            pa![],
        );
        owner_job_transition(&db, 4, false, true, &json!({})).unwrap();
        assert_eq!(db.jg(4).unwrap().st, "ready");
        assert_eq!(db.kg("kill:4"), true);
        // A worker may still be cleaning the checkout after publishing approval.
        owner_job_transition(&db, 5, true, true, &json!({"pt":"owner title"})).unwrap();
        assert_eq!(db.jg(5).unwrap().st, "submit");
        assert_eq!(db.jg(5).unwrap().d["pt"], "owner title");
        owner_job_transition(&db, 6, false, true, &json!({})).unwrap();
        assert_eq!(db.jg(6).unwrap().st, "drop");
    }

    #[test]
    fn owner_actions_require_exact_persisted_effects() {
        let db = crate::db::Db::mem();
        db.run(
            "insert into jobs(id,st,d) values(1,'approve','{}'),(2,'park','{}'),(3,'fix','{}')",
            vec![],
        );
        for fault in [
            "create trigger owner_fault before update on jobs begin select raise(ignore); end;",
            "create trigger owner_fault after update on jobs begin update jobs set d=old.d,st=old.st where id=new.id; end;",
            "create trigger owner_fault after update on jobs begin delete from jobs where id=new.id; end;",
        ] {
            db.0.lock().unwrap().execute_batch(fault).unwrap();
            assert!(owner_job_transition(&db, 1, true, false, &json!({"pt":"title"})).is_err());
            assert!(owner_job_transition(&db, 2, false, false, &json!({})).is_err());
            assert_eq!(db.jg(1).unwrap().st, "approve");
            assert_eq!(db.jg(1).unwrap().d, json!({}));
            assert_eq!(db.jg(2).unwrap().st, "park");
            db.0.lock()
                .unwrap()
                .execute_batch("drop trigger owner_fault")
                .unwrap();
        }
        for fault in [
            "create trigger owner_fault before insert on kv begin select raise(ignore); end;",
            "create trigger owner_fault after insert on kv begin update kv set v='false' where k=new.k; end;",
            "create trigger owner_fault after insert on kv begin delete from jobs where id=3; end;",
        ] {
            db.0.lock().unwrap().execute_batch(fault).unwrap();
            assert!(owner_job_transition(&db, 3, false, true, &json!({})).is_err());
            assert!(db.kg("kill:3").is_null());
            assert_eq!(db.jg(3).unwrap().st, "fix");
            db.0.lock()
                .unwrap()
                .execute_batch("drop trigger owner_fault")
                .unwrap();
        }
        owner_job_transition(&db, 1, true, false, &json!({"pt":"title"})).unwrap();
        assert_eq!(db.jg(1).unwrap().d["ap"], true);
        owner_job_transition(&db, 2, false, false, &json!({})).unwrap();
        assert_eq!(db.jg(2).unwrap().st, "drop");
        owner_job_transition(&db, 3, false, true, &json!({})).unwrap();
        assert_eq!(db.kg("kill:3"), true);
        owner_job_transition(&db, 3, false, true, &json!({})).unwrap();
        assert_eq!(db.kg("kill:3"), true);
    }

    #[tokio::test]
    async fn agent_hold_is_persisted_before_changing_live_state() {
        let db = crate::db::Db::mem();
        db.ks("hold", &json!({"hunter":true}));
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let request = |w: &str, on: bool| {
            api(
                &a,
                &Method::POST,
                "/api/act",
                "",
                json!({"a":"hold","w":w,"on":on}),
            )
        };
        assert_eq!(
            request("unknown", true).await.status(),
            StatusCode::BAD_REQUEST
        );
        a.db.0
            .lock()
            .unwrap()
            .execute(
                "update kv set v=' {\"hunter\":\"true\"}' where k='hold'",
                [],
            )
            .unwrap();
        assert_eq!(request("fixer", true).await.status(), StatusCode::CONFLICT);
        assert!(!a.lv.lock().unwrap().w["fixer"].hold);
        assert_eq!(a.db.try_kg("hold").unwrap(), Some(json!({"hunter":"true"})));
        a.db.try_ks("hold", &json!({"hunter":true})).unwrap();
        a.db.0.lock().unwrap().execute_batch(
            "create trigger fail_hold before update on kv when old.k='hold' begin select raise(abort,'injected'); end;",
        ).unwrap();
        assert_eq!(request("fixer", true).await.status(), StatusCode::CONFLICT);
        assert!(!a.lv.lock().unwrap().w["fixer"].hold);
        assert_eq!(a.db.kg("hold"), json!({"hunter":true}));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger fail_hold")
            .unwrap();
        a.db.0.lock().unwrap().execute_batch(
            "create trigger ignore_hold before update on kv when old.k='hold' begin select raise(ignore); end;",
        ).unwrap();
        assert_eq!(request("fixer", true).await.status(), StatusCode::CONFLICT);
        assert!(!a.lv.lock().unwrap().w["fixer"].hold);
        assert_eq!(a.db.kg("hold"), json!({"hunter":true}));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger ignore_hold")
            .unwrap();
        assert_eq!(request("fixer", true).await.status(), StatusCode::OK);
        assert!(a.lv.lock().unwrap().w["fixer"].hold);
        assert_eq!(a.db.kg("hold"), json!({"hunter":true,"fixer":true}));
        assert_eq!(request("fixer", false).await.status(), StatusCode::OK);
        assert!(!a.lv.lock().unwrap().w["fixer"].hold);
        assert_eq!(a.db.kg("hold"), json!({"hunter":true,"fixer":false}));

        let empty_db = crate::db::Db::mem();
        let empty_app = std::sync::Arc::new(crate::app::App::new(
            empty_db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let insert_request = || {
            api(
                &empty_app,
                &Method::POST,
                "/api/act",
                "",
                json!({"a":"hold","w":"vet","on":true}),
            )
        };
        empty_app.db.0.lock().unwrap().execute_batch(
            "create trigger ignore_hold_insert before insert on kv when new.k='hold' begin select raise(ignore); end;",
        ).unwrap();
        assert_eq!(insert_request().await.status(), StatusCode::CONFLICT);
        assert!(!empty_app.lv.lock().unwrap().w["vet"].hold);
        assert_eq!(empty_app.db.try_kg("hold").unwrap(), None);
        empty_app
            .db
            .0
            .lock()
            .unwrap()
            .execute_batch("drop trigger ignore_hold_insert")
            .unwrap();
        assert_eq!(insert_request().await.status(), StatusCode::OK);
        assert!(empty_app.lv.lock().unwrap().w["vet"].hold);
        assert_eq!(empty_app.db.kg("hold"), json!({"vet":true}));
    }

    #[tokio::test]
    async fn office_pause_changes_live_state_only_after_verified_persistence() {
        let db = crate::db::Db::mem();
        db.ks("man", &json!(false));
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let request = |on: Value| {
            api(
                &a,
                &Method::POST,
                "/api/act",
                "",
                json!({"a":"pause","on":on}),
            )
        };
        assert_eq!(
            request(json!("true")).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert!(!a.lv.lock().unwrap().o.man);
        assert_eq!(a.db.kg("man"), json!(false));

        a.db.0.lock().unwrap().execute_batch(
            "create trigger ignore_pause before update on kv when old.k='man' begin select raise(ignore); end;",
        ).unwrap();
        assert_eq!(request(json!(true)).await.status(), StatusCode::CONFLICT);
        assert!(!a.lv.lock().unwrap().o.man);
        assert_eq!(a.db.kg("man"), json!(false));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger ignore_pause")
            .unwrap();

        assert_eq!(request(json!(true)).await.status(), StatusCode::OK);
        assert!(a.lv.lock().unwrap().o.man);
        assert_eq!(a.db.kg("man"), json!(true));
    }

    #[tokio::test]
    async fn cfg_endpoint_returns_503_when_repository_metrics_read_fails() {
        let db = crate::db::Db::mem();
        db.0.lock()
            .unwrap()
            .execute("insert into rp(on_,full) values(1,'o/r')", [])
            .unwrap();
        db.0.lock()
            .unwrap()
            .execute_batch("drop table prs")
            .unwrap();
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            47308,
            "apollo-office".into(),
        ));

        assert_eq!(
            api(&a, &Method::GET, "/api/cfg", "", Value::Null)
                .await
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn cost_endpoint_returns_503_when_required_sqlite_read_fails() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47308,
            "apollo-office".into(),
        ));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop table fix_attempts")
            .unwrap();

        assert_eq!(
            api(&a, &Method::GET, "/api/cost", "", Value::Null)
                .await
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn cost_groups_weight_elapsed_samples_and_reject_ambiguous_receipts() {
        let db = crate::db::Db::mem();
        let at = now();
        for (i, elapsed) in [Some(10_i64), Some(20), None, Some(90)]
            .into_iter()
            .enumerate()
        {
            let job = db.jnew(
                "o/r",
                i as i64,
                "fix",
                "t",
                "",
                "done",
                "",
                json!({}),
                None,
                0.0,
            );
            let id = i as i64 + 1;
            db.0.lock().unwrap().execute(
                "insert into fix_attempts(id,job,attempt,model,started,finished,elapsed_ms,outcome)
                 values(?,?,1,'model',?,?,?,'accepted')",
                rusqlite::params![id,job,at-2,at-1,elapsed],
            ).unwrap();
            let receipt = if i == 3 {
                r#"{"included":true,"included":false}"#
            } else {
                r#"{"included":true}"#
            };
            db.run(
                "insert into kv(k,v) values(?,?)",
                pa![
                    format!("lesson_exposure:{id}:{job}:{}", at - 2),
                    receipt.to_owned()
                ],
            );
        }
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let report = try_costs(&a).unwrap();
        let first = &report["first_pass_by_repo"][0];
        assert_eq!(first["samples"], 4);
        assert_eq!(first["avg_ms"], 40.0);
        let exposures = &report["lesson_exposure_metrics"];
        assert_eq!(exposures[0]["samples"], 3);
        assert_eq!(exposures[1]["exposure"], "unknown");
        assert_eq!(exposures[1]["samples"], 1);
        assert_eq!(
            report["lesson_effect"]["comparisons"][0]["unknown_exposure"],
            4
        );
    }

    #[test]
    fn lesson_effect_compares_only_equivalent_sufficient_samples() {
        let db = crate::db::Db::mem();
        let at = now();
        let add = |db: &crate::db::Db,
                   model: &str,
                   outcome: &str,
                   gate: &str,
                   exposure: Option<Value>| {
            let job = db.jnew("o/r", 1, "fix", "f", "", "done", "", json!({}), None, 0.0);
            db.run("insert into fix_attempts(job,attempt,model,started,finished,outcome,gate) values(?,1,?,?,?,?,?)",
                pa![job, model.to_string(), at - 2000, at - 1000, outcome.to_string(), gate.to_string()]);
            let id = db.n("select max(id) from fix_attempts", pa![]);
            if let Some(e) = exposure {
                db.ks(&format!("lesson_exposure:{id}:{job}:{}", at - 2000), &e);
            }
        };
        let used = json!({"included":true,"available":2,"used":["lesson:a","lesson:b"],"staged":false,"phases":["fix"]});
        let none_available =
            json!({"included":false,"available":1,"used":[],"staged":false,"phases":["fix"]});
        for outcome in ["accepted", "accepted", "accepted", "accepted"] {
            add(&db, "codex:", outcome, "output", Some(used.clone()));
        }
        add(&db, "codex:", "failed", "verification", Some(used.clone()));
        for outcome in ["accepted", "accepted"] {
            add(
                &db,
                "codex:",
                outcome,
                "output",
                Some(none_available.clone()),
            );
        }
        add(
            &db,
            "codex:",
            "rejected",
            "review",
            Some(none_available.clone()),
        );
        add(
            &db,
            "codex:",
            "failed",
            "verification",
            Some(json!({"included":false,"available":0,"used":[],"staged":false,"phases":["fix"]})),
        );
        add(
            &db,
            "codex:",
            "rejected",
            "output",
            Some(json!({"included":false,"available":0,"used":[],"staged":false,"phases":["fix"]})),
        );
        // Legacy boolean receipts and missing receipts are unknown, not "without".
        add(
            &db,
            "codex:",
            "accepted",
            "output",
            Some(json!({"included":true})),
        );
        add(&db, "codex:", "accepted", "output", None);
        // A different model is never pooled with codex:, and is too small.
        add(&db, "cc:sonnet", "accepted", "output", Some(used.clone()));
        add(
            &db,
            "cc:sonnet",
            "rejected",
            "review",
            Some(none_available.clone()),
        );
        // Structurally invalid receipts are unknown exposure.
        for bad in [
            json!({"included":false,"available":1,"used":["lesson:a"],"staged":false,"phases":["fix"]}),
            json!({"included":true,"available":0,"used":["lesson:a"],"staged":false,"phases":["fix"]}),
            json!({"included":true,"available":2,"used":["lesson:a","lesson:a"],"staged":false,"phases":["fix"]}),
            json!({"included":true,"available":1,"used":[1],"staged":false,"phases":["fix"]}),
            json!({"included":true,"available":1,"used":["lesson:a"],"phases":["fix"]}),
            json!({"included":true,"available":1,"used":["lesson:a"],"staged":false,"phases":[]}),
        ] {
            add(&db, "codex:", "accepted", "output", Some(bad));
        }
        // Staged attempts form their own cohort, never pooled with non-staged.
        add(
            &db,
            "codex:",
            "accepted",
            "output",
            Some(
                json!({"included":true,"available":1,"used":["lesson:a"],"staged":true,"phases":["red","green"]}),
            ),
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let report = lesson_metrics(&a, at).unwrap();
        let v = report.effect;
        assert_eq!(v["interpretation"], "observed_association_not_causal");
        let cohort = |m: &str, p: &str| {
            v["comparisons"]
                .as_array()
                .unwrap()
                .iter()
                .find(|g| g["model"] == m && g["process"] == p)
                .unwrap()
                .clone()
        };
        let group = |m: &str| cohort(m, "non_staged");
        let codex = group("codex:");
        assert_eq!(cohort("codex:", "unknown")["unknown_exposure"], 8);
        assert_eq!(cohort("codex:", "staged")["with_lessons"]["samples"], 1);
        assert_eq!(cohort("codex:", "staged")["comparable"], false);
        assert_eq!(codex["with_lessons"]["samples"], 5);
        assert_eq!(codex["with_lessons"]["accepted"], 4);
        assert_eq!(codex["with_lessons"]["verification_failures"], 1);
        assert_eq!(codex["without_lessons"]["samples"], 5);
        assert_eq!(codex["without_lessons"]["review_rejections"], 1);
        assert_eq!(codex["without_lessons_but_available"], 3);
        assert_eq!(codex["unknown_exposure"], 0);
        assert_eq!(codex["comparable"], true);
        assert!((codex["acceptance_difference"].as_f64().unwrap() - 0.4).abs() < 1e-9);
        let sonnet = group("cc:sonnet");
        assert_eq!(sonnet["comparable"], false);
        assert!(sonnet["acceptance_difference"].is_null());
        let lesson = v["lessons"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["key"] == "lesson:a")
            .unwrap();
        assert_eq!(
            (lesson["samples"].clone(), lesson["accepted"].clone()),
            (json!(7), json!(6))
        );
        // Unreadable attempts are an error, not an empty comparison.
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table fix_attempts rename to unavailable_attempts")
            .unwrap();
        assert!(lesson_metrics(&a, at).is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn trust_change_and_admission_are_serialized_by_the_admission_mutex() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(on_,full) values(1,'o/r')", pa![]);
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        // Hold the admission mutex as `admit` does, then admit "inside" it.
        let guard = a.update_transition.lock().unwrap();
        let request = {
            let a = a.clone();
            tokio::spawn(async move {
                api(
                    &a,
                    &Method::POST,
                    "/api/repo",
                    "",
                    json!({"op":"set","full":"o/r","trust":"untrusted"}),
                )
                .await
                .status()
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !request.is_finished(),
            "the trust change waits for the admission mutex"
        );
        a.act.lock().unwrap().insert("o/r local".into());
        drop(guard);
        assert_eq!(
            request.await.unwrap(),
            StatusCode::CONFLICT,
            "a job admitted first blocks the move"
        );
        assert_eq!(crate::sh::repo_trust(&a, "o/r").unwrap(), "trusted");
    }

    #[test]
    fn import_restores_trust_tiers_exactly_and_rejects_invalid_ones() {
        let app = || {
            std::sync::Arc::new(crate::app::App::new(
                crate::db::Db::mem(),
                std::env::temp_dir(),
                1,
                "x".into(),
            ))
        };
        let backup = |repo_trust: Value, host_trust: Value| {
            json!({"apollo_office":"x","set":{},
            "repos":[{"full":"o/r","trust":repo_trust}],
            "hosts":[{"id":"h1","ssh":"h1","dk":1,"trust":host_trust}]})
        };
        let a = app();
        import(&a, &backup(json!("untrusted"), json!("untrusted"))).unwrap();
        assert_eq!(crate::sh::repo_trust(&a, "o/r").unwrap(), "untrusted");
        assert_eq!(
            a.db.one("select trust from hs where id='h1'", pa![])
                .unwrap()["trust"],
            "untrusted"
        );
        assert_eq!(
            a.db.n("pragma user_version", pa![]),
            crate::db::UNTRUSTED_SCHEMA_VERSION,
            "rollback guard follows the import"
        );
        // Pre-tier backups keep the previous behaviour.
        let a = app();
        import(&a, &backup(Value::Null, Value::Null)).unwrap();
        assert_eq!(crate::sh::repo_trust(&a, "o/r").unwrap(), "trusted");
        assert_eq!(
            a.db.one("select trust from hs where id='h1'", pa![])
                .unwrap()["trust"],
            "any"
        );
        // Invalid tiers abort the whole import; nothing is saved.
        for (r, h) in [
            (json!("bogus"), Value::Null),
            (json!(1), Value::Null),
            (Value::Null, json!("bogus")),
            (Value::Null, json!(true)),
        ] {
            let a = app();
            assert!(import(&a, &backup(r, h)).is_err());
            assert_eq!(a.db.n("select count(*) from rp", pa![]), 0);
            assert_eq!(a.db.n("select count(*) from hs", pa![]), 0);
        }
    }

    #[test]
    fn untrusted_repositories_lock_out_binaries_without_trust_tiers() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(on_,full) values(1,'o/r')", pa![]);
        assert_eq!(
            db.n("pragma user_version", pa![]),
            crate::db::SCHEMA_VERSION
        );
        save_repo_settings(&db, "o/r", &json!({"trust":"untrusted"}), None).unwrap();
        assert_eq!(
            db.n("pragma user_version", pa![]),
            crate::db::UNTRUSTED_SCHEMA_VERSION,
            "a binary that supports only schema 16 refuses this database"
        );
        save_repo_settings(&db, "o/r", &json!({"trust":"trusted"}), None).unwrap();
        assert_eq!(
            db.n("pragma user_version", pa![]),
            crate::db::SCHEMA_VERSION,
            "no untrusted repository, current single-tier schema restored"
        );
    }

    #[test]
    fn restricted_machines_lock_out_binaries_without_trust_tiers() {
        let db = crate::db::Db::mem();
        let mut host = HostRecord {
            id: "h1".into(),
            ssh: "".into(),
            dk: 1,
            ln: 1,
            ci: 1,
            gb: 50,
            raw: 0,
            on: 1,
            t0: 1,
            no: String::new(),
            cpu: 0,
            trust: "untrusted".into(),
        };
        save_host_config(&db, host.clone()).unwrap();
        assert_eq!(
            db.n("pragma user_version", pa![]),
            crate::db::UNTRUSTED_SCHEMA_VERSION,
            "an old binary would run trusted repositories on an untrusted-only machine"
        );
        host.trust = "trusted".into();
        save_host_config(&db, host.clone()).unwrap();
        assert_eq!(
            db.n("pragma user_version", pa![]),
            crate::db::UNTRUSTED_SCHEMA_VERSION,
            "an old binary would run untrusted repositories on a trusted-only machine"
        );
        host.trust = "any".into();
        save_host_config(&db, host).unwrap();
        assert_eq!(
            db.n("pragma user_version", pa![]),
            crate::db::SCHEMA_VERSION
        );
    }

    #[tokio::test]
    async fn repository_trust_is_validated_and_never_moved_under_a_running_job() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(on_,full) values(1,'o/r')", pa![]);
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let set = |trust: &str| {
            let a = a.clone();
            let trust = trust.to_string();
            async move {
                api(
                    &a,
                    &Method::POST,
                    "/api/repo",
                    "",
                    json!({"op":"set","full":"o/r","trust":trust}),
                )
                .await
                .status()
            }
        };
        assert_eq!(set("bogus").await, StatusCode::CONFLICT);
        assert_eq!(crate::sh::repo_trust(&a, "o/r").unwrap(), "trusted");
        a.act.lock().unwrap().insert("o/r local".into());
        assert_eq!(set("untrusted").await, StatusCode::CONFLICT);
        assert_eq!(
            set("trusted").await,
            StatusCode::OK,
            "saving the same tier is not a move"
        );
        a.act.lock().unwrap().clear();
        assert_eq!(set("untrusted").await, StatusCode::OK);
        assert_eq!(crate::sh::repo_trust(&a, "o/r").unwrap(), "untrusted");
    }

    #[tokio::test]
    async fn job_detail_http_matches_the_persisted_route_and_separates_absence_from_failure() {
        let db = crate::db::Db::mem();
        let decision = json!({"model":"codex:","preferred":"cc:sonnet","reason":"historical_first_pass",
            "samples":[{"model":"codex:","accepted":4,"attempts":5}],"excluded":[],
            "cost_policy":"explicit_subscription_routes_only","history_evaluated":true});
        let routed = db.jnew(
            "o/r",
            1,
            "fix",
            "routed",
            "",
            "ready",
            "",
            json!({"adaptive_route": decision.clone()}),
            None,
            0.0,
        );
        let plain = db.jnew(
            "o/r",
            2,
            "fix",
            "plain",
            "",
            "ready",
            "",
            json!({}),
            None,
            0.0,
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let get = |id: i64| {
            let a = a.clone();
            async move {
                let response = api(
                    &a,
                    &Method::GET,
                    "/api/job",
                    &format!("id={id}"),
                    Value::Null,
                )
                .await;
                let status = response.status();
                let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
                (
                    status,
                    serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
                )
            }
        };
        // 200 with the exact persisted decision.
        let (status, body) = get(routed).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["adaptive_route"], decision);
        assert_eq!(body["adaptive_route_status"], "recorded");
        let stored: Value = serde_json::from_str(
            &a.db
                .0
                .lock()
                .unwrap()
                .query_row(
                    "select json_extract(d,'$.adaptive_route') from jobs where id=?",
                    [routed],
                    |r| r.get::<_, String>(0),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["adaptive_route"], stored);
        // 200 without a decision is legitimate absence, not an error.
        let (status, body) = get(plain).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["adaptive_route"].is_null());
        assert_eq!(body["adaptive_route_status"], "none");
        // 404 only for a job that does not exist.
        assert_eq!(get(plain + 100).await.0, StatusCode::NOT_FOUND);
        // 503 for an unreadable decision record or job row.
        a.db.run(
            r#"update jobs set d='{"adaptive_route":"x"}' where id=?"#,
            pa![plain],
        );
        assert_eq!(get(plain).await.0, StatusCode::SERVICE_UNAVAILABLE);
        // Valid JSON that is not an object, or has duplicate keys, is not
        // "no decision": it is an unreadable job (strict `try_jg`).
        for corrupt in [
            "{",
            "[]",
            r#"{"adaptive_route":null,"adaptive_route":{"model":"x"}}"#,
        ] {
            a.db.run(
                "update jobs set d=? where id=?",
                pa![corrupt.to_string(), plain],
            );
            assert_eq!(
                get(plain).await.0,
                StatusCode::SERVICE_UNAVAILABLE,
                "{corrupt}"
            );
        }
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table jobs rename to unavailable_jobs")
            .unwrap();
        assert_eq!(get(routed).await.0, StatusCode::SERVICE_UNAVAILABLE);
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table unavailable_jobs rename to jobs")
            .unwrap();
        assert_eq!(get(routed).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn reset_hunt_reports_conflict_and_keeps_hold_when_delete_fails() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(on_,full) values(1,'o/r')", pa![]);
        db.ks("hunt-fail:o/r", &json!({"failures":1,"until":0}));
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let request = || {
            api(
                &a,
                &Method::POST,
                "/api/act",
                "",
                json!({"a":"reset-hunt","repo":"o/r"}),
            )
        };
        assert!(!crate::hunt_health::blocked(&a, "o/r"));
        a.db.0.lock().unwrap().execute_batch(
            "create trigger fail_reset_hunt before delete on kv when old.k='hunt-fail:o/r' begin select raise(abort,'injected'); end;",
        ).unwrap();
        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        assert!(crate::hunt_health::blocked(&a, "o/r"));
        assert_eq!(a.db.kg("hunt-fail:o/r")["failures"], 1);
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger fail_reset_hunt")
            .unwrap();
        assert!(crate::hunt_health::blocked(&a, "o/r"));
        assert_eq!(request().await.status(), StatusCode::OK);
        assert!(!crate::hunt_health::blocked(&a, "o/r"));
        assert_eq!(crate::hunt_health::status(&a, "o/r")["failures"], 0);
    }

    #[tokio::test]
    async fn settings_reset_preserves_pause_on_failure_and_during_drain() {
        let db = crate::db::Db::mem();
        db.ks("man", &json!(true));
        db.ks("hold", &json!({"fixer":true}));
        db.ks("set", &json!({"hunters":1}));
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let request = || api(&a, &Method::POST, "/api/danger", "", json!({"op":"reset"}));
        a.drain.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        a.drain.store(false, std::sync::atomic::Ordering::SeqCst);
        a.db.0.lock().unwrap().execute_batch(
            "create trigger fail_reset before delete on kv when old.k='hold' begin select raise(abort,'injected'); end;",
        ).unwrap();
        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        assert!(a.lv.lock().unwrap().o.man);
        assert_eq!(a.db.kg("man"), json!(true));
        assert_eq!(a.db.kg("hold"), json!({"fixer":true}));
        assert_eq!(a.db.kg("set"), json!({"hunters":1}));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger fail_reset")
            .unwrap();
        a.db.0.lock().unwrap().execute_batch(
            "create trigger ignore_reset before delete on kv when old.k='hold' begin select raise(ignore); end;",
        ).unwrap();
        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        assert!(a.lv.lock().unwrap().o.man);
        assert!(a.lv.lock().unwrap().w["fixer"].hold);
        assert_eq!(
            a.db.n(
                "select count(*) from kv where k in ('set','hold','man')",
                pa![]
            ),
            3
        );
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger ignore_reset")
            .unwrap();
        assert_eq!(request().await.status(), StatusCode::OK);
        assert!(!a.lv.lock().unwrap().o.man);
        assert!(!a.lv.lock().unwrap().w.values().any(|w| w.hold));
        assert_eq!(
            a.db.n(
                "select count(*) from kv where k in ('set','hold','man')",
                pa![]
            ),
            0
        );
    }

    #[tokio::test]
    async fn wipe_requires_pause_and_idle_workers() {
        let db = crate::db::Db::mem();
        db.ks("hold", &json!({"fixer":true}));
        db.run("insert into rp(on_,full) values(1,'o/r')", pa![]);
        db.run(
            "insert into hs(id,ssh,dk,ln,ci,gb,raw,on_,t0,no,cpu,trust)
             values('wipe-worker','',0,1,1,50,1,1,1,'',0,'any')",
            pa![],
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let wipe_host = "wipe-worker";
        a.lv.lock().unwrap().hst.insert(
            wipe_host.into(),
            json!({"t":now(),"cpu":8,"load":0,"mem":[16000,8000],"temp":60}),
        );
        a.lv.lock().unwrap().o.net.insert(wipe_host.into(), true);
        a.host_setup_uncertain
            .lock()
            .unwrap()
            .insert(wipe_host.into());
        let request = || {
            api(
                &a,
                &Method::POST,
                "/api/danger",
                "",
                json!({"op":"wipe","sure":"delete"}),
            )
        };
        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        assert!(a.lv.lock().unwrap().w["fixer"].hold);
        assert!(a.lv.lock().unwrap().hst.contains_key(wipe_host));
        let receipt = a
            .db
            .reserve_provider_usage(None, String::new(), "hunter".into(), "codex:".into(), true)
            .unwrap();
        let pause = api(
            &a,
            &Method::POST,
            "/api/act",
            "",
            json!({"a":"pause","on":true}),
        );
        assert_eq!(pause.await.status(), StatusCode::OK);
        a.act.lock().unwrap().insert("o/r local".into());
        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        assert_eq!(a.db.n("select count(*) from rp", pa![]), 1);
        a.act.lock().unwrap().clear();
        let before = a.db.try_all("select * from cost", pa![]).unwrap();
        assert_eq!(request().await.status(), StatusCode::CONFLICT);
        assert_eq!(a.db.try_all("select * from cost", pa![]).unwrap(), before);
        assert_eq!(a.db.n("select count(*) from rp", pa![]), 1);
        assert!(a.lv.lock().unwrap().hst.contains_key(wipe_host));
        assert!(a
            .db
            .reserve_provider_usage(None, String::new(), "guard".into(), "codex:".into(), true)
            .is_err());
        a.db.finish_provider_usage(&receipt, [0; 4], None, true)
            .unwrap();
        assert_eq!(request().await.status(), StatusCode::OK);
        assert_eq!(a.db.n("select count(*) from rp", pa![]), 0);
        assert_eq!(a.db.n("select count(*) from hs", pa![]), 0);
        assert_eq!(a.db.kg("man"), json!(true));
        assert!(!a.lv.lock().unwrap().hst.contains_key(wipe_host));
        assert!(!a.lv.lock().unwrap().o.net.contains_key(wipe_host));
        assert!(!a.host_setup_uncertain.lock().unwrap().contains(wipe_host));
        assert!(state(&a)["hst"][wipe_host].is_null());
        assert_eq!(a.db.try_kg("hold").unwrap(), None);
        assert!(a.lv.lock().unwrap().o.man);
        assert!(!a.lv.lock().unwrap().w.values().any(|worker| worker.hold));

        let resume = api(
            &a,
            &Method::POST,
            "/api/act",
            "",
            json!({"a":"pause","on":false}),
        );
        assert_eq!(resume.await.status(), StatusCode::OK);
        assert!(!a.lv.lock().unwrap().o.man);
        assert!(!a.hold("fixer"));
    }

    #[tokio::test]
    async fn wipe_preserves_uncertain_provider_usage_after_reopen() {
        let root =
            std::env::temp_dir().join(format!("apollo-wipe-uncertain-{}", rand::random::<u64>()));
        std::fs::create_dir(&root).unwrap();
        let cleanup = crate::test_support::TempDirGuard::new(root.clone());
        let database = root.join("office.db");
        let db = crate::db::Db::open(&database).unwrap();
        db.run("insert into rp(on_,full) values(1,'o/r')", pa![]);
        db.ks("set", &json!({"tokday":10,"budday":0}));
        let receipt = db
            .reserve_provider_usage(
                None,
                "o/r".into(),
                "guard".into(),
                "anthropic:fixture".into(),
                false,
            )
            .unwrap();
        db.finish_provider_usage(&receipt, [1, 0, 0, 0], None, false)
            .unwrap();
        let before = db.try_all("select * from cost", pa![]).unwrap();
        db.ks("man", &json!(true));
        drop(db);

        let reopened = crate::db::Db::open(&database).unwrap();
        let a = std::sync::Arc::new(crate::app::App::new(reopened, root.clone(), 1, "x".into()));
        assert!(crate::upd::idle(&a));
        assert_eq!(
            api(
                &a,
                &Method::POST,
                "/api/danger",
                "",
                json!({"op":"wipe","sure":"delete"}),
            )
            .await
            .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(a.db.try_all("select * from cost", pa![]).unwrap(), before);
        assert_eq!(a.db.n("select count(*) from rp", pa![]), 1);
        assert_eq!(a.db.kg("set"), json!({"tokday":10,"budday":0}));
        assert_eq!(a.db.kg("man"), json!(true));
        drop(a);
        cleanup.cleanup().unwrap();
    }

    #[test]
    fn wipe_rejects_malformed_receipts_across_connections() {
        let root =
            std::env::temp_dir().join(format!("apollo-wipe-integrity-{}", rand::random::<u64>()));
        std::fs::create_dir(&root).unwrap();
        let cleanup = crate::test_support::TempDirGuard::new(root.clone());
        let database = root.join("office.db");
        let writer = crate::db::Db::open(&database).unwrap();
        let reader = crate::db::Db::open(&database).unwrap();
        writer.run("insert into rp(on_,full) values(1,'o/r')", pa![]);
        writer.run(
            "insert into cost(state,usage_complete,tin) values('settled',0,1)",
            pa![],
        );
        let before = writer.try_all("select * from cost", pa![]).unwrap();
        assert_eq!(before.len(), 1);
        assert!(wipe_office_data(&reader).is_err());
        assert_eq!(reader.try_all("select * from cost", pa![]).unwrap(), before);
        assert_eq!(reader.n("select count(*) from rp", pa![]), 1);

        for value in ["-1", "null"] {
            writer.run(
                &format!("update cost set usage_complete=1,tin={value}"),
                pa![],
            );
            let before = writer.try_all("select * from cost", pa![]).unwrap();
            assert!(wipe_office_data(&reader).is_err());
            assert_eq!(reader.try_all("select * from cost", pa![]).unwrap(), before);
            assert_eq!(reader.n("select count(*) from rp", pa![]), 1);
        }

        // Synthetic fixture correction only; never settle real uncertain usage.
        writer.run("update cost set usage_complete=1,tin=1", pa![]);
        wipe_office_data(&reader).unwrap();
        assert_eq!(writer.n("select count(*) from cost", pa![]), 0);
        assert_eq!(writer.n("select count(*) from rp", pa![]), 0);
        assert_eq!(writer.kg("man"), json!(true));
        drop(reader);
        drop(writer);
        cleanup.cleanup().unwrap();
    }

    #[tokio::test]
    async fn provider_reconciliation_inventory_is_authenticated_bounded_and_read_only() {
        let db = crate::db::Db::mem();
        db.0.lock()
            .unwrap()
            .execute_batch(
                "insert into cost(id,state,usage_complete) values
                (-1,'settled',0),(0,'settled',1),(101,'uncertain',0);
             with recursive n(i) as (select 1 union all select i+1 from n where i<100)
             insert into cost(id,state,usage_complete) select i,'reserved',0 from n;
             update cost set repo=printf('%0600d',1) where id=-1;",
            )
            .unwrap();
        db.run(
            "insert into ses(id,exp) values('fixture',?)",
            pa![now() + 60_000],
        );
        let before = db.try_all("select * from cost order by id", pa![]).unwrap();
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let request = |path: &str, authenticated: bool| {
            let mut builder = Request::builder().uri(path).header("host", "localhost:1");
            if authenticated {
                builder = builder.header("cookie", "ao=fixture");
            }
            h(State(a.clone()), builder.body(Body::empty()).unwrap())
        };
        let path = "/api/provider-reconciliation";
        assert_eq!(
            request(path, false).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let response = request(path, true).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 262_144).await.unwrap();
        let page: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(page["read_only"], true);
        assert_eq!(page["scope"], "wipe_blocking_receipts");
        assert_eq!(page["rows"].as_array().unwrap().len(), 100);
        assert_eq!(page["rows"][0]["receipt_id"], "-1");
        assert_eq!(page["rows"][0]["reason"], "malformed");
        assert!(page["rows"][0]["repo"].is_null());
        assert_eq!(page["rows"][99]["receipt_id"], "99");
        assert_eq!(page["truncated"], true);
        assert_eq!(page["next_after"], "99");

        let response = request("/api/provider-reconciliation?after=99", true).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 262_144).await.unwrap();
        let page: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(page["rows"].as_array().unwrap().len(), 2);
        assert_eq!(page["rows"][0]["receipt_id"], "100");
        assert_eq!(page["rows"][0]["reason"], "reserved");
        assert_eq!(page["rows"][1]["receipt_id"], "101");
        assert_eq!(page["rows"][1]["reason"], "uncertain");
        assert_eq!(page["truncated"], false);
        assert!(page["next_after"].is_null());

        let response = request("/api/provider-reconciliation?after=101", true).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 262_144).await.unwrap();
        let page: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(page["rows"], json!([]));
        assert_eq!(
            request("/api/provider-reconciliation?after=invalid", true)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            a.db.try_all("select * from cost order by id", pa![])
                .unwrap(),
            before
        );
        a.db.run("alter table cost rename to unavailable_cost", pa![]);
        assert_eq!(
            request(path, true).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn wipe_retains_shared_ownership_and_unresolved_effects() {
        for fault in [
            "insert into private_installation(slot,instance) values(1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa')",
            "insert into watcher_outbox(id,repo,num,author,body,state,created,updated)
             values('reply','o/r',1,'owner','receipt','uncertain',1,1)",
            "insert into kv(k,v) values('steward:update:o/r#1','invalid')",
            "insert into kv(k,v) values('steward:update:o/r#1','{}')",
            "insert into kv(k,v) values('steward:merge_attempt:o/r#1','{}')",
            "insert into kv(k,v) values('submit_publication:1','{}')",
            "insert into actions_quota(slot,resume) values(1,9223372036854775807)",
        ] {
            let db = crate::db::Db::mem();
            db.0.lock().unwrap().execute_batch("insert into rp(on_,full) values(1,'o/r');").unwrap();
            db.0.lock().unwrap().execute_batch(fault).unwrap();
            assert!(wipe_office_data(&db).is_err(),"{fault}");
            assert_eq!(db.n("select count(*) from rp where full='o/r'",pa![]),1);
        }
        let db = crate::db::Db::mem();
        db.run("insert into actions_quota(slot,resume) values(1,1)", pa![]);
        wipe_office_data(&db).unwrap();
    }

    #[test]
    fn full_wipe_rolls_back_and_does_not_restore_old_coderabbit_history() {
        let db = crate::db::Db::mem();
        db.0.lock().unwrap().execute_batch(
            "insert into rp(on_,full) values(1,'o/r');
             insert into jobs(id,repo,kind,pr,d) values(7,'o/r','review',1,'{\"coderabbit_source\":\"coderabbit\"}');
             insert into jobs(id,repo,num,kind,title,url,st,why,d,prio,t0,t1)
               values(8,'o/r',1,'fix','Issue','url','vet','','{}',0,1,1);
             insert into vet_ready_intents(
               job,repo,kind,num,source_title,source_url,source_why,source_d,
               source_prio,source_t0,source_t1,title,why,data,prio,flow_target,message,created_at
             ) values(8,'o/r','fix',1,'Issue','url','','{}',0,1,1,'Issue','approved','{}',0,'o/r','approved',1);
             insert into vet_ready_intent_quarantine(job,reason,payload,record_key,quarantined_at)
               values(8,'fixture','{}','[]',1);
             insert into coderabbit_requests(repo,number,head,status,requested_at,activation) values('o/r',1,'old','sent',1,1);
             insert into coderabbit_findings(repo,number,comment_id,review_id,head,state,severity,body_hash,activation,job,created_at,updated_at) values('o/r',1,1,1,'old','queued','high','hash',1,7,1,1);
             insert into job_schedule(job) values(7);
             insert into watcher_outbox(id,repo,num,author,body,state,created,updated) values('old','o/r',1,'owner','old','pending',1,1);
             insert into kv(k,v) values('man','true'),('hold','{\"fixer\":true}'),('set','{}');
             create trigger fail_wipe before delete on coderabbit_requests begin select raise(abort,'injected'); end;",
        ).unwrap();
        assert!(wipe_office_data(&db).is_err());
        assert_eq!(db.n("select count(*) from jobs", pa![]), 2);
        assert_eq!(db.n("select count(*) from watcher_outbox", pa![]), 1);
        assert_eq!(db.n("select count(*) from coderabbit_cycles", pa![]), 1);
        assert_eq!(db.n("select count(*) from vet_ready_intents", pa![]), 1);
        assert_eq!(
            db.n("select count(*) from vet_ready_intent_quarantine", pa![]),
            1
        );
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger fail_wipe")
            .unwrap();
        db.0.lock().unwrap().execute_batch(
            "create trigger ignore_wipe before delete on coderabbit_requests begin select raise(ignore); end;",
        ).unwrap();
        assert!(wipe_office_data(&db).is_err());
        assert_eq!(db.n("select count(*) from jobs", pa![]), 2);
        assert_eq!(db.n("select count(*) from coderabbit_requests", pa![]), 1);
        assert_eq!(db.kg("hold"), json!({"fixer":true}));
        assert_eq!(db.kg("man"), json!(true));
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger ignore_wipe")
            .unwrap();
        wipe_office_data(&db).unwrap();
        db.run("insert into rp(on_,full) values(1,'o/r')", pa![]);
        for table in [
            "jobs",
            "vet_ready_intents",
            "vet_ready_intent_quarantine",
            "job_schedule",
            "watcher_outbox",
            "coderabbit_requests",
            "coderabbit_findings",
            "coderabbit_cycles",
        ] {
            assert_eq!(db.n(&format!("select count(*) from {table}"), pa![]), 0);
        }
        assert_eq!(db.kg("man"), json!(true));
        assert_eq!(db.n("select count(*) from kv", pa![]), 1);
    }

    #[test]
    fn removed_coderabbit_settings_cannot_be_enabled() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(on_,full) values(1,'o/r')", pa![]);
        let changes = json!({"coderabbit_free_confirmed":true,"coderabbit_review":true,"coderabbit_repair":true,"lang":"pt-PT"});
        save_repo_settings(&db, "o/r", &changes, None).unwrap();
        let state = db.one("select * from rp where full='o/r'", pa![]).unwrap();
        assert_eq!(state["lang"], "pt-PT");
        assert_eq!(state["coderabbit_free_confirmed"], 0);
        assert_eq!(state["coderabbit_review"], 0);
        assert_eq!(state["coderabbit_repair"], 0);
    }
    #[test]
    fn repository_language_and_steward_close_are_saved() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(on_,full) values(1,'o/r')", pa![]);
        save_repo_settings(
            &db,
            "o/r",
            &json!({"lang":"pt-PT","steward_close":true}),
            None,
        )
        .unwrap();
        let state = db.one("select * from rp where full='o/r'", pa![]).unwrap();
        assert_eq!(state["lang"], "pt-PT");
        assert_eq!(state["steward_close"], 1);
        save_repo_settings(
            &db,
            "o/r",
            &json!({"lang":"invalid","steward_close":false}),
            None,
        )
        .unwrap();
        let state = db.one("select * from rp where full='o/r'", pa![]).unwrap();
        assert_eq!(state["lang"], "en");
        assert_eq!(state["steward_close"], 0);
    }

    #[test]
    fn repository_auto_merge_setting_is_configurable_and_exported() {
        let db = crate::db::Db::mem();
        db.run(
            "insert into rp(on_,full) values(1,?)",
            pa!["owner/repo".to_string()],
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db.clone(),
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        assert_eq!(try_cfg(&a).unwrap()["repos"][0]["merge"], 1);
        assert_eq!(export(&a)["repos"][0]["merge"], 1);
        db.run(
            "update rp set merge=0 where full=?",
            pa!["owner/repo".to_string()],
        );
        assert_eq!(try_cfg(&a).unwrap()["repos"][0]["merge"], 0);
        assert_eq!(export(&a)["repos"][0]["merge"], 0);
    }

    #[test]
    fn report_token_summary_does_not_expose_private_patch_or_review() {
        let db = crate::db::Db::mem();
        let id=db.jnew("o/private",0,"fix","bug","","approve","",json!({"api":1,"df":"PRIVATE_PATCH","proof":{"secret":"PRIVATE_PROOF"},"acceptance_proof":{"ok":true},"last_review":{"verdict":{"ok":true}}}),None,0.0);
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let public = repst(&a, id).unwrap();
        assert_eq!(public["st"], "approve");
        assert!(!public.to_string().contains("PRIVATE_"));
        for field in [
            "diff",
            "proof",
            "result",
            "review",
            "lessons",
            "routing",
            "evidence_summary",
        ] {
            assert!(public.get(field).is_none());
        }
        assert_eq!(repdetail(&a, id).unwrap()["diff"], "PRIVATE_PATCH");
    }

    #[test]
    fn public_queue_labels_bug_optimization_and_feature_origins_without_job_data() {
        let db = crate::db::Db::mem();
        let cases = [
            ("fix", 1, json!({}), "issue_bug"),
            ("fix", 0, json!({}), "discovered_bug"),
            ("fix", 2, json!({"opt":true}), "optimization"),
            ("fix", 3, json!({"feat":true}), "feature"),
            (
                "fix",
                0,
                json!({
                    "title":"reported bug",
                    "body":"reproducible",
                    "ext":{"src":"error-tracker"}
                }),
                "reported_bug",
            ),
            ("hunt", 0, json!({}), "discovered_bug"),
            ("mergecheck", 2, json!({}), "pr_recheck"),
        ];
        let mut ids = Vec::new();
        for (kind, number, details, expected) in cases {
            let id = db.jnew(
                "owner/repo",
                number,
                kind,
                "example work",
                "",
                "ready",
                "",
                details,
                None,
                0.0,
            );
            ids.push((id, expected));
        }
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let public = state(&a);
        for (id, expected) in ids {
            let job = public["q"]
                .as_array()
                .unwrap()
                .iter()
                .find(|job| job["id"] == id)
                .unwrap();
            assert_eq!(job["work_class"], expected);
            assert!(job.get("d").is_none());
            assert!(job.get("ext").is_none());
        }
    }

    #[test]
    fn steward_report_exposes_head_base_and_recheck_diagnostics() {
        let db = crate::db::Db::mem();
        let repo = "owner/repo";
        db.jnew(
            repo,
            7,
            "mergecheck",
            "Revalidar PR",
            "",
            "ready",
            "aguarda worker",
            json!({
                "expected_head":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "expected_base":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            }),
            Some(42),
            -5.0,
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        a.db.ks(
            &format!("steward:{repo}"),
            &json!({"prs":[{
                "number":42,
                "head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "base_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            }]}),
        );
        a.db.ks(
            &format!("steward:update:{repo}#42"),
            &json!({"status":"updated","head":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","base":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","at":now()}),
        );
        let finished_at = now() - 30_000;
        let done_id = a.db.jnew(
            repo,
            2,
            "mergecheck",
            "Completed recheck",
            "",
            "done",
            "",
            json!({"expected_head":"cccccccccccccccccccccccccccccccccccccccc","expected_base":"dddddddddddddddddddddddddddddddddddddddd"}),
            Some(43),
            -5.0,
        );
        a.db.run(
            "update jobs set t0=?,t1=? where id=?",
            pa![finished_at - 25_000, finished_at, done_id],
        );
        let drop_id = a.db.jnew(
            repo,
            3,
            "mergecheck",
            "Dropped recheck",
            "",
            "drop",
            "",
            json!({"expected_head":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee","expected_base":"ffffffffffffffffffffffffffffffffffffffff"}),
            Some(44),
            -5.0,
        );
        a.db.run(
            "update jobs set t0=?,t1=? where id=?",
            pa![finished_at - 40_000, finished_at, drop_id],
        );
        a.db.ks(
            &format!("steward:{repo}"),
            &json!({"prs":[
                {"number":42,"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","base_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},
                {"number":43,"head_sha":"cccccccccccccccccccccccccccccccccccccccc","base_sha":"dddddddddddddddddddddddddddddddddddddddd"},
                {"number":44,"head_sha":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee","base_sha":"ffffffffffffffffffffffffffffffffffffffff"}
            ]}),
        );
        let report = steward_report(&a, repo);
        assert_eq!(report["queue"]["pending_rechecks"], 1);
        assert_eq!(report["prs"][0]["recheck"]["state"], "ready");
        assert_eq!(report["prs"][0]["recheck"]["matches_head"], true);
        assert_eq!(report["prs"][0]["recheck"]["matches_base"], true);
        assert_eq!(report["prs"][0]["branch_update"]["status"], "updated");
        assert_eq!(report["prs"][1]["recheck"]["age_ms"], 25_000);
        assert_eq!(report["prs"][2]["recheck"]["age_ms"], 40_000);

        let key = format!("steward:update:{repo}#42");
        let blocked_key = format!("steward:update_blocked:{repo}#42");
        let head = "a".repeat(40);
        let base = "b".repeat(40);
        let old = "c".repeat(40);
        let blocked = json!({"status":"blocked","head":head,"base":base,"at":now()});
        for status in ["attempted", "accepted", "uncertain", "error", "blocked"] {
            a.db.ks(
                &key,
                &json!({"status":status,"head":old,"base":base,"at":now()}),
            );
            assert!(steward_report(&a, repo)["prs"][0]["branch_update"].is_null());
        }
        a.db.ks(&blocked_key, &blocked);
        assert_eq!(steward_report(&a, repo)["prs"][0]["branch_update"], blocked);
        let observed =
            json!({"status":"observed","head":old,"base":base,"observed_head":head,"at":now()});
        a.db.ks(&key, &observed);
        assert_eq!(
            steward_report(&a, repo)["prs"][0]["branch_update"],
            observed
        );
        a.db.ks(
            &key,
            &json!({"status":"observed","head":old,"base":base,"observed_head":old}),
        );
        a.db.ks(
            &blocked_key,
            &json!({"status":"blocked","head":old,"base":base}),
        );
        assert!(steward_report(&a, repo)["prs"][0]["branch_update"].is_null());
        assert!(!branch_update_matches_pr(
            &json!({"status":"updated"}),
            &Value::Null,
            &Value::Null
        ));
    }

    #[test]
    fn stale_branch_update_errors_do_not_follow_a_new_pr_head() {
        let head = json!("new-head");
        let base = json!("same-base");
        let error = json!({"status":"error","head":"old-head","base":"same-base"});
        let blocked = json!({"status":"blocked","head":"old-head","base":"same-base"});
        let updated = json!({"status":"updated","head":"old-head","base":"same-base"});
        assert!(!branch_update_matches_pr(&error, &head, &base));
        assert!(!branch_update_matches_pr(&blocked, &head, &base));
        assert!(branch_update_matches_pr(&updated, &head, &base));
    }

    #[test]
    fn trackers() {
        let s = json!({"action": "triggered", "data": {"event": {"title": "TypeError: x is undefined", "culprit": "app/main.js in run", "issue_id": "42", "release": "1.2.0", "exception": {"values": [{"type": "TypeError", "value": "x is undefined", "stacktrace": {"frames": [{"function": "lib", "filename": "node_modules/a.js", "lineno": 1, "in_app": false}, {"function": "run", "filename": "app/main.js", "lineno": 7, "in_app": true}]}}]}, "web_url": "https://sentry.io/i/42"}}});
        let r = trk(&s).unwrap();
        assert_eq!(r["fp"], "sentry:42");
        assert_eq!(r["where"], "app/main.js in run");
        assert!(r["logs"]
            .as_str()
            .unwrap()
            .contains("at run (app/main.js:7)"));
        assert!(!r["logs"].as_str().unwrap().contains("node_modules"));
        assert!(r["body"].as_str().unwrap().contains("Release: 1.2.0"));
        let i = json!({"action": "created", "data": {"issue": {"id": "9", "title": "ZeroDivisionError", "culprit": "calc.py", "permalink": "https://x/9", "metadata": {"type": "ZeroDivisionError", "value": "division by zero", "function": "div", "filename": "calc.py"}}}});
        let r = trk(&i).unwrap();
        assert_eq!(r["fp"], "sentry:9");
        assert!(r["logs"].as_str().unwrap().contains("division by zero"));
        let g = json!({"text": "GlitchTip Alert", "attachments": [{"title": "KeyError: 'id'", "title_link": "https://gt/issues/5", "text": "views.get", "fields": [{"title": "Project", "value": "web"}]}]});
        let r = trk(&g).unwrap();
        assert_eq!(r["src"], "GlitchTip");
        assert_eq!(r["fp"], "gt:https://gt/issues/5");
        assert!(trk(&json!({"data": {}})).is_none());
    }

    #[test]
    fn hints_only_compare_models_within_a_repository_and_role() {
        let row = |repo: &str, role: &str, model: &str, usd: i64| json!({"repo":repo,"w":role,"md":model,"jobs":10,"mg":5,"usd":usd});
        let rows = [
            row("a", "fixer", "high", 40),
            row("b", "fixer", "low", 1),
            row("a", "review", "low", 1),
            row("a", "fixer", "low", 10),
        ];
        assert!(hints(&rows[..3]).is_empty());
        assert_eq!(hints(&rows).len(), 1);
    }

    #[test]
    fn hint() {
        let r = |md: &str, jobs: i64, mg: i64, usd: f64| json!({"repo": "o/r", "w": "fixer", "md": md, "jobs": jobs, "mg": mg, "usd": usd});
        let h = hints(&[
            r("anthropic:claude-opus-5-5", 6, 3, 6.0),
            r("anthropic:claude-sonnet-5-5", 6, 3, 1.5),
        ]);
        assert_eq!(h.len(), 1);
        assert!(
            h[0].contains("Claude Sonnet 5.5") && h[0].contains("4×"),
            "{}",
            h[0]
        );
        assert!(hints(&[
            r("anthropic:claude-opus-5-5", 6, 5, 6.0),
            r("anthropic:claude-sonnet-5-5", 6, 2, 1.5)
        ])
        .is_empty());
        assert!(hints(&[
            r("anthropic:claude-opus-5-5", 6, 3, 6.0),
            r("anthropic:claude-sonnet-5-5", 4, 3, 1.0)
        ])
        .is_empty());
    }

    fn report_proof(db: &crate::db::Db) -> access::Proof {
        let token = "fixture_report_admission";
        db.try_ks("api", &json!({"h":th(token),"t0":1})).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        access::api(db, &headers).unwrap()
    }

    #[test]
    fn report_admission_rolls_back_silent_writes_and_enforces_cap() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(full,on_) values('o/r',1)", pa![]);
        let proof = report_proof(&db);
        let data = json!({"api":1,"ext":{"fp":"event"}});
        for trigger in [
            "create trigger fault before insert on jobs begin select raise(ignore); end",
            "create trigger fault after insert on jobs begin update jobs set d='{}' where id=new.id; end",
            "create trigger fault after insert on jobs begin update rp set on_=0 where full='o/r'; end",
        ] {
            db.0.lock().unwrap().execute_batch(trigger).unwrap();
            assert!(admit_report(&db, &proof,"o/r",0,"t","reported",&data).is_err());
            assert_eq!(db.n("select count(*) from jobs",pa![]),0);
            assert_eq!(db.n("select on_ from rp where full='o/r'",pa![]),1);
            db.run("drop trigger fault",pa![]);
        }
        let (id, new) = admit_report(&db, &proof, "o/r", 0, "t", "reported", &data).unwrap();
        assert!(new);
        db.0.lock().unwrap().execute_batch(
            "create trigger fault after update on jobs begin update jobs set d=old.d where id=new.id; end"
        ).unwrap();
        assert!(admit_report(&db, &proof, "o/r", 0, "t", "reported", &data).is_err());
        assert_eq!(db.jg(id).unwrap().d, data);
        db.run("drop trigger fault", pa![]);
        for issue in 1..20 {
            assert!(
                admit_report(
                    &db,
                    &proof,
                    "o/r",
                    issue,
                    "t",
                    "reported",
                    &json!({"api":1})
                )
                .unwrap()
                .1
            );
        }
        assert_eq!(
            admit_report(&db, &proof, "o/r", 20, "t", "reported", &json!({"api":1}))
                .unwrap_err()
                .0,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            admit_report(&db, &proof, "o/r", 0, "t", "reported", &data).unwrap(),
            (id, false)
        );
        assert_eq!(db.jg(id).unwrap().d["ext"]["n"], 2);
        assert_eq!(db.n("select count(*) from jobs", pa![]), 20);
    }

    #[test]
    fn report_dedup_rejects_mutated_identity_and_invalid_counters() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(full,on_) values('o/r',1)", pa![]);
        let proof = report_proof(&db);
        let data = json!({"api":1,"ext":{"fp":"event"}});
        let (id, _) = admit_report(&db, &proof, "o/r", 0, "t", "reported", &data).unwrap();
        for trigger in [
            "create trigger fault after update on jobs begin update jobs set st='review' where id=new.id; end",
            "create trigger fault after update on jobs begin update jobs set t1=-1 where id=new.id; end",
            "create trigger fault after update on jobs begin update jobs set num=7 where id=new.id; end",
            "create trigger fault after update on jobs begin update jobs set kind='review' where id=new.id; end",
            "create trigger fault after update on jobs begin update jobs set t0=-1 where id=new.id; end",
            "create trigger fault after update on jobs begin update jobs set pr=7 where id=new.id; end",
        ] {
            db.0.lock().unwrap().execute_batch(trigger).unwrap();
            let before = db.one("select * from jobs where id=?", pa![id]).unwrap();
            assert_eq!(
                admit_report(&db, &proof, "o/r", 0, "t", "reported", &data).unwrap_err().0,
                StatusCode::CONFLICT
            );
            assert_eq!(db.one("select * from jobs where id=?", pa![id]).unwrap(), before);
            db.run("drop trigger fault", pa![]);
        }
        for counter in [
            json!(0),
            json!(-1),
            json!("2"),
            Value::Null,
            json!(i64::MAX),
        ] {
            let malformed = json!({"api":1,"ext":{"fp":"event","n":counter}});
            db.run(
                "update jobs set d=? where id=?",
                pa![malformed.to_string(), id],
            );
            assert_eq!(
                admit_report(&db, &proof, "o/r", 0, "t", "reported", &data)
                    .unwrap_err()
                    .0,
                StatusCode::CONFLICT
            );
            assert_eq!(db.jg(id).unwrap().d, malformed);
        }
        db.run("update jobs set d=? where id=?", pa![data.to_string(), id]);
        assert_eq!(
            admit_report(&db, &proof, "o/r", 0, "t", "reported", &data).unwrap(),
            (id, false)
        );
        assert_eq!(db.jg(id).unwrap().d["ext"]["n"], 2);
    }

    #[test]
    fn report_admission_serializes_independent_connections() {
        let path =
            std::env::temp_dir().join(format!("apollo-report-race-{}", rand::random::<u64>()));
        std::fs::create_dir(&path).unwrap();
        let file = path.join("state.db");
        let db = crate::db::Db::open(&file).unwrap();
        db.run("insert into rp(full,on_) values('o/r',1)", pa![]);
        let proof = report_proof(&db);
        let data = json!({"api":1});
        for issue in 1..20 {
            admit_report(&db, &proof, "o/r", issue, "t", "reported", &data).unwrap();
        }
        let left = crate::db::Db::open(&file).unwrap();
        let right = crate::db::Db::open(&file).unwrap();
        right
            .0
            .lock()
            .unwrap()
            .busy_timeout(std::time::Duration::ZERO)
            .unwrap();
        {
            let mut connection = left.0.lock().unwrap();
            let tx = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            assert_eq!(
                admit_report(&right, &proof, "o/r", 20, "t", "reported", &data)
                    .unwrap_err()
                    .0,
                StatusCode::SERVICE_UNAVAILABLE
            );
            tx.rollback().unwrap();
        }
        assert_eq!(db.n("select count(*) from jobs", pa![]), 19);
        right
            .0
            .lock()
            .unwrap()
            .busy_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let barrier = std::sync::Barrier::new(2);
        let (a, b) = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                barrier.wait();
                admit_report(&left, &proof, "o/r", 20, "t", "reported", &data)
            });
            let second = scope.spawn(|| {
                barrier.wait();
                admit_report(&right, &proof, "o/r", 21, "t", "reported", &data)
            });
            (first.join().unwrap(), second.join().unwrap())
        });
        let rejected = match (a, b) {
            (Ok((_, true)), Err(error)) | (Err(error), Ok((_, true))) => error,
            other => panic!("expected exactly one new report and one rejection: {other:?}"),
        };
        assert_eq!(rejected.0, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(db.n("select count(*) from jobs", pa![]), 20);
        std::mem::drop(left);
        std::mem::drop(right);
        std::mem::drop(db);
        let reopened = crate::db::Db::open(&file).unwrap();
        assert_eq!(reopened.n("select count(*) from jobs", pa![]), 20);
        std::mem::drop(reopened);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn dedup() {
        let db = crate::db::Db::mem();
        db.run("insert into rp(full,on_) values('o/r',1)", pa![]);
        let proof = report_proof(&db);
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        let b = json!({"repo": "o/r", "title": "t", "body": "b", "fp": "sentry:1"});
        let x = rep(&a, &proof, &b).unwrap();
        let y = rep(&a, &proof, &b).unwrap();
        assert_eq!(x["id"], y["id"]);
        assert_eq!(y["new"], false);
        assert_eq!(a.db.jg(x["id"].as_i64().unwrap()).unwrap().d["ext"]["n"], 2);
        let z = rep(
            &a,
            &proof,
            &json!({"repo": "o/r", "title": "t", "body": "b", "fp": "sentry:2"}),
        )
        .unwrap();
        assert_ne!(x["id"], z["id"]);
    }

    fn fixture_activation(
        db: &crate::db::Db,
        repo: &str,
        owner_id: i64,
        repository_id: i64,
    ) -> crate::repository::Activation {
        crate::repository::Activation {
            observed: crate::repository::observe(&db.0.lock().unwrap(), repo).unwrap(),
            remote: crate::gh::OwnedRepository {
                full: repo.into(),
                owner_id,
                repository_id,
                default_branch: "main".into(),
            },
        }
    }

    #[test]
    fn repository_grants_survive_reopen_but_cannot_be_replayed_or_transferred() {
        use crate::repository::{secure_start, Grant};
        let dir = std::env::temp_dir().join(format!("apollo-grant-{}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("office.db");
        let db = crate::db::Db::open(&path).unwrap();
        db.0.lock()
            .unwrap()
            .execute_batch(
                "insert into rp(full) values('o/r');
            insert into jobs(id,repo,kind,st) values(1,'o/r','fix','ready');",
            )
            .unwrap();
        assert_eq!(db.n("select on_ from rp", pa![]), 0);
        secure_start(&db).unwrap();
        let activate = json!({"on_":true});
        assert!(save_repo_settings(&db, "o/r", &activate, None).is_err());
        let first = fixture_activation(&db, "o/r", 11, 22);
        save_repo_settings(&db, "o/r", &activate, Some(&first)).unwrap();
        assert!(Grant::read(&db, "o/r", Some(1)).is_err());
        db.0.lock()
            .unwrap()
            .execute(
                "insert into jobs(id,repo,kind,st) values(2,'o/r','fix','ready')",
                [],
            )
            .unwrap();
        let ticket = Grant::read(&db, "o/r", Some(2)).unwrap();
        assert!(ticket.matches(&first.remote));
        assert!(ticket.issue(&json!({"author":{"login":"o","id":11},"number":3,"url":"https://github.com/o/r/issues/3"})));
        assert!(!ticket.issue(&json!({"author":{"login":"o","id":12},"number":3,"url":"https://github.com/o/r/issues/3"})));
        assert!(!ticket.issue(&json!({"author":{"login":"o","id":11},"number":3,"url":"https://github.com/o/else/issues/3"})));
        drop(db);
        let db = crate::db::Db::open(&path).unwrap();
        secure_start(&db).unwrap();
        assert!(ticket.current(&db, Some(2)));
        let pending = fixture_activation(&db, "o/r", 11, 22);
        save_repo_settings(&db, "o/r", &json!({"on_":false}), None).unwrap();
        assert!(!ticket.current(&db, Some(2)));
        for invalid in [
            pending,
            fixture_activation(&db, "o/r", 12, 22),
            fixture_activation(&db, "o/r", 11, 23),
        ] {
            assert!(save_repo_settings(&db, "o/r", &activate, Some(&invalid)).is_err());
            assert_eq!(db.n("select on_ from rp", pa![]), 0);
        }
        let second = fixture_activation(&db, "o/r", 11, 22);
        save_repo_settings(&db, "o/r", &activate, Some(&second)).unwrap();
        assert!(!ticket.current(&db, Some(2)));
        assert!(Grant::read(&db, "o/r", Some(2)).is_ok());
        assert_eq!(db.n("select count(*) from jobs where st='ready'", pa![]), 2);
        remove_repository(&db, "o/r").unwrap();
        add_inactive_repo(&db, "o/r", "true", "", None).unwrap();
        let substitute = fixture_activation(&db, "o/r", 11, 33);
        assert!(save_repo_settings(&db, "o/r", &activate, Some(&substitute)).is_err());
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repository_grant_and_revocation_require_atomic_readback() {
        let db = crate::db::Db::mem();
        crate::repository::secure_start(&db).unwrap();
        add_inactive_repo(&db, "o/r", "true", "", None).unwrap();
        let proof = fixture_activation(&db, "o/r", 11, 22);
        let settings = json!({"on_":1,"ci":"changed"});
        for trigger in [
            "create trigger corrupt before insert on repository_bindings begin select raise(ignore); end",
            "create trigger corrupt after insert on repository_bindings begin update repository_bindings set repository_id=23; end",
            "create trigger corrupt after update of ci on rp begin update repository_bindings set owner_id=12; end",
        ] {
            db.0.lock().unwrap().execute_batch(trigger).unwrap();
            assert!(save_repo_settings(&db,"o/r",&settings,Some(&proof)).is_err());
            assert_eq!(db.n("select count(*) from rp where on_=0 and ci='true'",pa![]),1);
            assert_eq!(db.n("select count(*) from repository_bindings",pa![]),0);
            db.0.lock().unwrap().execute_batch("drop trigger corrupt").unwrap();
        }
        save_repo_settings(&db, "o/r", &settings, Some(&proof)).unwrap();
        db.0.lock().unwrap().execute_batch("create trigger corrupt before update on repository_bindings begin select raise(ignore); end").unwrap();
        assert!(save_repo_settings(&db, "o/r", &json!({"on_":false}), None).is_err());
        assert!(crate::repository::Grant::read(&db, "o/r", None).is_ok());
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger corrupt")
            .unwrap();
        save_repo_settings(&db, "o/r", &json!({"on_":false}), None).unwrap();
        assert!(crate::repository::Grant::read(&db, "o/r", None).is_err());
    }

    #[test]
    fn repository_settings_reject_silent_activation_changes() {
        let db = crate::db::Db::mem();
        add_inactive_repo(&db, "o/r", "true", "", None).unwrap();
        db.0.lock().unwrap().execute_batch("create trigger activate after update of ci on rp begin update rp set on_=1 where full=new.full; end;").unwrap();
        assert!(save_repo_settings(&db, "o/r", &json!({"ci":"false"}), None).is_err());
        assert_eq!(
            db.n("select count(*) from rp where on_=0 and ci='true'", pa![]),
            1
        );
        let approval = fixture_activation(&db, "o/r", 1, 2);
        save_repo_settings(&db, "o/r", &json!({"on_":true}), Some(&approval)).unwrap();
        assert!(save_repo_settings(&db, "o/r", &json!({"on_":false,"ci":"false"}), None).is_err());
        assert_eq!(
            db.n("select count(*) from rp where on_=1 and ci='true'", pa![]),
            1
        );
    }

    #[test]
    fn repository_addition_requires_inactive_readback() {
        let db = crate::db::Db::mem();
        add_inactive_repo(&db, "owner/one", "true", "", None).unwrap();
        assert!(add_inactive_repo(&db, "Owner/One", "false", "", None).is_err());
        db.0.lock().unwrap().execute_batch("create trigger activate after insert on rp begin update rp set on_=1 where full=new.full; end;").unwrap();
        assert!(add_inactive_repo(&db, "owner/two", "true", "", None).is_err());
        assert_eq!(db.n("select count(*) from rp", pa![]), 1);
        assert_eq!(
            db.n("select count(*) from rp where on_=0 and ci='true'", pa![]),
            1
        );
    }

    #[test]
    fn configuration_import_rolls_back_settings_repositories_and_hosts() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47302,
            "apollo-office".into(),
        ));
        a.db.ks("set", &json!({"hunters":1}));
        a.db.0.lock().unwrap().execute_batch(
            "create trigger fail_import before insert on hs begin select raise(abort,'injected'); end;",
        ).unwrap();
        let backup = json!({
            "apollo_office": "0.10.0",
            "set": {"hunters":4,"wh":{"on":true,"from":"08:00","to":"18:00"}},
            "repos": [{"full":"owner/repo","on_":1,"coderabbit_review":1,"coderabbit_free_confirmed":1},
                      {"full":"croquete1/ApolloOffice-coordination","on_":1}],
            "hosts": [{"id":"worker1"}]
        });
        assert!(import(&a, &backup).is_err());
        assert_eq!(a.db.kg("set"), json!({"hunters":1}));
        assert_eq!(a.db.n("select count(*) from rp", pa![]), 0);
        assert_eq!(a.db.n("select count(*) from hs", pa![]), 0);
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger fail_import")
            .unwrap();
        import(&a, &backup).unwrap();
        assert_eq!(a.db.kg("set")["hunters"], 4);
        assert_eq!(a.db.kg("set")["wh"]["from"], "08:00");
        assert_eq!(a.db.n("select count(*) from rp", pa![]), 1);
        assert_eq!(
            a.db.n(
                "select count(*) from rp where full='owner/repo' and on_=0",
                pa![]
            ),
            1
        );
        assert_eq!(a.db.n("select count(*) from hs where on_=0", pa![]), 1);
        assert_eq!(
            a.db.n(
                "select coderabbit_review + coderabbit_free_confirmed from rp",
                pa![]
            ),
            0
        );
    }

    #[test]
    fn import_skips_non_string_pull_request_language() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47302,
            "apollo-office".into(),
        ));
        import(
            &a,
            &json!({
                "apollo_office": "0.10.0",
                "set": {},
                "repos": [{"full": "owner/repo", "lang": 1}],
                "hosts": []
            }),
        )
        .unwrap();
        let row =
            a.db.one(
                "select lang from rp where full=?",
                pa!["owner/repo".to_string()],
            )
            .unwrap();
        assert_eq!(row["lang"], "en");
    }

    #[test]
    fn pull_request_language_has_a_strict_fallback() {
        assert_eq!(pr_lang("pt-PT"), "pt-PT");
        for invalid in ["", "pt", "pt-BR", "en-US", "../pt-PT"] {
            assert_eq!(pr_lang(invalid), "en");
        }
    }

    #[test]
    fn lesson_metrics_distinguish_missing_exposure_and_completed_first_attempts() {
        let db = crate::db::Db::mem();
        let at = now() - 1000;
        for (id, outcome, gate) in [
            (1, "accepted", ""),
            (2, "rejected", "review"),
            (3, "failed", "verification"),
            (4, "accepted", ""),
        ] {
            let job = db.jnew(
                "o/r",
                id,
                "fix",
                "test",
                "",
                "done",
                "",
                json!({}),
                None,
                0.0,
            );
            db.run(
                "insert into fix_attempts(id,job,attempt,model,started,finished,outcome,gate) values(?,?,?,?,?,?,?,?)",
                pa![id,job,if id==4 {2} else {1}, "cc:sonnet".to_string(),at,at+1,outcome.to_string(),gate.to_string()],
            );
            if id != 3 {
                db.ks(
                    &format!("lesson_exposure:{id}:{job}:{at}"),
                    &json!({"included":id==1}),
                );
            }
        }
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            47304,
            "apollo-office".into(),
        ));
        for (id, started, finished) in [(5, at, at - 1), (6, at, at + 86_400_000), (7, at, at + 1)]
        {
            let job = a.db.jnew(
                "o/r",
                id,
                "fix",
                "invalid sample",
                "",
                "done",
                "",
                json!({}),
                None,
                0.0,
            );
            a.db.run(
                "insert into fix_attempts(id,job,attempt,model,started,finished,outcome) values(?,?,1,'cc:sonnet',?,?,'accepted')",
                pa![id,job,started,finished],
            );
            if id == 7 {
                a.db.run(
                    "insert into fix_attempts(job,attempt,model,started,finished,outcome) values(?,1,'cc:sonnet',?,?,'rejected')",
                    pa![job,started,finished],
                );
            }
        }
        let report = try_costs(&a).unwrap();
        let first = report["first_pass_by_repo"].as_array().unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["samples"], 3);
        assert_eq!(first[0]["accepted"], 1);
        assert!(first[0]["avg_ms"].is_null());
        let rows = report["lesson_exposure_metrics"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["exposure"], "included");
        assert_eq!(rows[0]["accepted"], 1);
        assert_eq!(rows[1]["exposure"], "not_included");
        assert_eq!(rows[1]["review_rejections"], 1);
        assert_eq!(rows[2]["exposure"], "unknown");
        assert_eq!(rows[2]["verification_failures"], 1);
        assert!(rows.iter().all(|r| r["samples"] == 1));
    }

    #[test]
    fn only_prs_merged_into_the_default_branch_count_as_integrated_fixes() {
        let db = crate::db::Db::mem();
        let make_fix = |num| {
            db.jnew(
                "o/r",
                num,
                "fix",
                "correction",
                "",
                "done",
                "",
                json!({}),
                None,
                0.0,
            )
        };
        let open = make_fix(42);
        let release_branch = make_fix(43);
        let main = make_fix(44);
        db.jset(open, &[("pr", json!(200))]);
        db.jset(release_branch, &[("pr", json!(201))]);
        db.jset(main, &[("pr", json!(202))]);
        db.run(
            "insert into prs(repo,num,st,title,t0,d) values('o/r',200,'open','Open PR',1,'{\"base\":\"main\",\"default_branch\":\"main\"}'),('o/r',201,'merged','Release PR',1,'{\"base\":\"release/1.0\",\"default_branch\":\"main\"}'),('o/r',202,'merged','Main PR',1,'{\"base\":\"main\",\"default_branch\":\"main\"}')",
            pa![],
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            47303,
            "apollo-office".into(),
        ));
        let observed = state(&a);
        assert_eq!(observed["delivery"]["published_fixes"], 3);
        assert_eq!(observed["delivery"]["open_fixes"], 1);
        assert_eq!(observed["delivery"]["merged_fixes"], 1);
        // Several completed jobs can refer to the same PR.
        a.db.run(
            "insert into jobs(repo,num,kind,st,pr) values('o/r',45,'fix','done',202),('o/r',46,'fix','ready',200),('o/r',47,'hunt','done',201)",
            pa![],
        );
        assert_eq!(delivery_counts(&a.db), observed["delivery"]);
        // Invalid metadata on an open PR is not used to evaluate a merge.
        a.db.run(
            "update prs set d='not-json' where repo='o/r' and num=200",
            pa![],
        );
        assert_eq!(delivery_counts(&a.db), observed["delivery"]);
        // An invalid target must not erase a separate confirmed merge or
        // inflate it through SQLite's permissive JSON extraction.
        for metadata in [
            "not-json",
            r#"{"base":1,"default_branch":1}"#,
            r#"{"base":"main","base":"release","default_branch":"main"}"#,
            r#"{"base":"main","default_branch":"main","default_branch":"release"}"#,
            r#"{"base":" ","default_branch":" "}"#,
        ] {
            a.db.run(
                "update prs set d=? where repo='o/r' and num=201",
                pa![metadata],
            );
            assert_eq!(delivery_counts(&a.db), observed["delivery"]);
        }
        a.db.run(
            "update prs set d=? where repo='o/r' and num=201",
            pa![r#"{"base":"main","default_branch":"main"}"#],
        );
        assert_eq!(
            delivery_counts(&a.db),
            json!({"published_fixes":3,"open_fixes":1,"merged_fixes":2})
        );
        // PR numbers are unique per repository, not across repositories.
        a.db.run(
            "insert into jobs(repo,num,kind,st,pr) values('o/other',45,'fix','done',202)",
            pa![],
        );
        a.db.run(
            "insert into prs(repo,num,st,d) values('o/other',202,'merged',?)",
            pa![r#"{"base":"main","default_branch":"main"}"#],
        );
        assert_eq!(
            delivery_counts(&a.db),
            json!({"published_fixes":4,"open_fixes":1,"merged_fixes":3})
        );
        a.db.run("delete from jobs", pa![]);
        assert_eq!(
            delivery_counts(&a.db),
            json!({"published_fixes":0,"open_fixes":0,"merged_fixes":0})
        );
    }

    fn reports_enabled() -> Ax {
        let mut a = crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47302,
            "test".into(),
        );
        a.inbound_reports = true;
        a.db.run("insert into rp(full,on_) values('o/r',1)", pa![]);
        std::sync::Arc::new(a)
    }

    #[tokio::test]
    async fn report_token_management_requires_exact_storage() {
        let a = reports_enabled();
        for (route, key) in [("/api/apitok", "api"), ("/api/hooktok", "hook")] {
            let change = |op: &str| api(&a, &Method::POST, route, "", json!({"op":op}));
            let seed = json!({"h":th("old_fixture_only_for_test"),"t0":1});
            for (fault, op, existing) in [
                (
                    "before insert on kv begin select raise(ignore); end",
                    "new",
                    false,
                ),
                (
                    "before update on kv begin select raise(ignore); end",
                    "new",
                    true,
                ),
                (
                    "after update on kv begin update kv set v=old.v where k=old.k; end",
                    "new",
                    true,
                ),
                (
                    "before delete on kv begin select raise(ignore); end",
                    "off",
                    true,
                ),
                (
                    "after delete on kv begin insert into kv(k,v) values(old.k,old.v); end",
                    "off",
                    true,
                ),
            ] {
                if existing {
                    a.db.try_ks(key, &seed).unwrap();
                }
                a.db.0
                    .lock()
                    .unwrap()
                    .execute_batch(&format!("create trigger fault {fault}"))
                    .unwrap();
                let result = change(op).await;
                assert_eq!(result.status(), StatusCode::CONFLICT, "{route} {fault}");
                assert!(!String::from_utf8_lossy(
                    &to_bytes(result.into_body(), 1024).await.unwrap()
                )
                .contains("\"tok\""));
                assert_eq!(
                    a.db.try_kg_strict(key).unwrap(),
                    existing.then(|| seed.clone())
                );
                a.db.0
                    .lock()
                    .unwrap()
                    .execute_batch("drop trigger fault")
                    .unwrap();
            }
            let response = change("new").await;
            assert_eq!(response.status(), StatusCode::OK);
            let payload: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap())
                    .unwrap();
            assert_eq!(a.db.kg(key)["h"], th(payload["tok"].as_str().unwrap()));
            assert_eq!(change("off").await.status(), StatusCode::OK);
            assert!(a.db.try_kg_strict(key).unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn report_token_revoked_while_reading_body_prevents_admission() {
        for (route, key, query, body) in [
            ("/v1/report", "api", "", r#"{"repo":"o/r","issue":41}"#),
            (
                "/v1/hook",
                "hook",
                "repo=o%2Fr",
                r#"{"data":{"event":{"title":"oops"}}}"#,
            ),
        ] {
            let a = reports_enabled();
            let token = "test_fixture_inflight_report";
            let seed = json!({"h":th(token),"t0":1});
            let mut headers = HeaderMap::new();
            headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
            for rotate in [false, true] {
                a.db.try_ks(key, &seed).unwrap();
                let app = a.clone();
                let pending = Body::from_stream(futures::stream::once(async move {
                    if rotate {
                        app.db.try_ks(key, &json!({"h":th(token),"t0":2})).unwrap();
                    } else {
                        app.db.try_kd(key).unwrap();
                    }
                    Ok::<_, std::convert::Infallible>(body)
                }));
                assert_eq!(
                    v1(&a, &Method::POST, route, query, &headers, pending)
                        .await
                        .status(),
                    StatusCode::UNAUTHORIZED
                );
                assert_eq!(
                    a.db.kg(key)["t0"],
                    if rotate { json!(2) } else { Value::Null }
                );
                assert_eq!(a.db.n("select count(*) from jobs", pa![]), 0);
            }
            a.db.try_ks(key, &seed).unwrap();
            a.db.0.lock().unwrap().execute_batch("create trigger revoke after insert on jobs begin delete from kv where k in ('api','hook'); end").unwrap();
            assert_eq!(
                v1(&a, &Method::POST, route, query, &headers, Body::from(body))
                    .await
                    .status(),
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(a.db.n("select count(*) from jobs", pa![]), 0);
            assert_eq!(a.db.kg(key)["t0"], 1);
            a.db.0
                .lock()
                .unwrap()
                .execute_batch("drop trigger revoke")
                .unwrap();
            assert_eq!(
                v1(&a, &Method::POST, route, query, &headers, Body::from(body))
                    .await
                    .status(),
                StatusCode::OK
            );
            assert_eq!(a.db.n("select count(*) from jobs", pa![]), 1);
        }
    }

    #[tokio::test]
    async fn report_token_rejects_ambiguous_receipts_and_inputs() {
        let a = reports_enabled();
        let token = "test_fixture_only_ambiguous";
        let hash = th(token);
        let seed = json!({"h":hash,"t0":1});
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        for malformed in [
            format!(r#"{{"h":"{hash}","t0":2,"t0":1}}"#),
            json!({"h":hash}).to_string(),
            json!({"h":hash,"t0":true}).to_string(),
            json!({"h":hash,"t0":now()+3600000}).to_string(),
            json!({"h":hash,"t0":1,"last":null}).to_string(),
            json!({"h":hash,"t0":1,"other":"x"}).to_string(),
        ] {
            a.db.run(
                "insert or replace into kv(k,v) values('api',?)",
                pa![malformed.clone()],
            );
            assert_eq!(
                v1(&a, &Method::GET, "/v1/repos", "", &headers, Body::empty())
                    .await
                    .status(),
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                a.db.one("select v from kv where k='api'", pa![]).unwrap()["v"],
                malformed
            );
        }
        a.db.try_ks("api", &seed).unwrap();
        a.db.try_ks("hook", &seed).unwrap();
        a.db.0.lock().unwrap().execute_batch("create trigger replace_last after update on kv when old.k='api' begin update kv set v=old.v where k='api'; end").unwrap();
        assert_eq!(
            v1(&a, &Method::GET, "/v1/repos", "", &headers, Body::empty())
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(a.db.kg("api"), seed);
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger replace_last")
            .unwrap();
        let mut duplicate = headers.clone();
        duplicate.append("authorization", "Bearer another".parse().unwrap());
        let mut mixed = headers.clone();
        mixed.insert("x-hook-key", token.parse().unwrap());
        assert!(access::api(&a.db, &mixed).is_none());
        assert!(access::hook(&a.db, &mixed, "repo=o/r").is_none());
        assert_eq!(
            v1(&a, &Method::GET, "/v1/repos", "", &duplicate, Body::empty())
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(a.db.kg("api"), seed);
        let body = r#"{"data":{"event":{"title":"fault"}}}"#;
        for (query, hd) in [
            (
                format!("repo=o/r&key={token}&key={token}"),
                HeaderMap::new(),
            ),
            (format!("repo=o/r&key={token}"), headers.clone()),
            ("repo=o/r".to_owned(), duplicate),
        ] {
            assert_eq!(
                v1(&a, &Method::POST, "/v1/hook", &query, &hd, Body::from(body))
                    .await
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            v1(
                &a,
                &Method::POST,
                "/v1/hook",
                "repo=o/r&repo=x/y",
                &headers,
                Body::from(body)
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
        for route in ["/v1/report", "/v1/hook"] {
            for raw in [r#"{"repo":"a/b","repo":"o/r","issue":2}"#, "[]"] {
                assert_eq!(
                    v1(
                        &a,
                        &Method::POST,
                        route,
                        "repo=o/r",
                        &headers,
                        Body::from(raw)
                    )
                    .await
                    .status(),
                    StatusCode::BAD_REQUEST
                );
            }
        }
        assert_eq!(a.db.n("select count(*) from jobs", pa![]), 0);
        let mut hook = HeaderMap::new();
        hook.insert("x-hook-key", token.parse().unwrap());
        assert_eq!(
            v1(
                &a,
                &Method::POST,
                "/v1/hook",
                "repo=o/r",
                &hook,
                Body::from(body)
            )
            .await
            .status(),
            StatusCode::OK
        );
        assert_eq!(
            v1(
                &a,
                &Method::POST,
                "/v1/hook",
                &format!("repo=o/r&key={token}"),
                &HeaderMap::new(),
                Body::from(body)
            )
            .await
            .status(),
            StatusCode::OK
        );
        assert_eq!(a.db.n("select count(*) from jobs", pa![]), 1);
        assert_eq!(
            v1(&a, &Method::GET, "/v1/repos", "", &headers, Body::empty())
                .await
                .status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn token_rotation_and_revocation_fail_closed() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47302,
            "apollo-office".into(),
        ));
        let old = "ao_old_fixture_token_for_regression";
        let new = "ao_new_fixture_token_for_regression";
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {old}").parse().unwrap());
        a.db.ks("api", &json!({"h":th(old),"t0":1}));
        assert!(access::api(&a.db, &headers).is_some());
        assert!(a.db.kg("api")["last"].is_i64());
        a.db.ks("api", &json!({"h":th(new),"t0":2}));
        assert!(access::api(&a.db, &headers).is_none());
        assert_eq!(a.db.kg("api")["h"], th(new));
        headers.insert("authorization", format!("Bearer {new}").parse().unwrap());
        a.db.0.lock().unwrap().execute_batch(
            "create trigger fail_token_update before update on kv when old.k='api' begin select raise(abort,'injected'); end;
             create trigger fail_token_delete before delete on kv when old.k='api' begin select raise(abort,'injected'); end;",
        ).unwrap();
        assert!(access::api(&a.db, &headers).is_none());
        assert_eq!(
            api(&a, &Method::POST, "/api/apitok", "", json!({"op":"new"}))
                .await
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            api(&a, &Method::POST, "/api/apitok", "", json!({"op":"off"}))
                .await
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(a.db.kg("api")["h"], th(new));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger fail_token_update; drop trigger fail_token_delete;")
            .unwrap();
        assert!(access::api(&a.db, &headers).is_some());
        assert_eq!(
            api(&a, &Method::POST, "/api/apitok", "", json!({"op":"off"}))
                .await
                .status(),
            StatusCode::OK
        );
        assert!(access::api(&a.db, &headers).is_none());
        assert!(a.db.kg("api").is_null());
    }

    #[test]
    fn login_link_redemption_is_atomic_and_single_use() {
        let db = crate::db::Db::mem();
        let code = link_new(&db).unwrap();
        db.0.lock().unwrap().execute_batch(
            "create trigger fail_session before insert on ses begin select raise(abort,'injected'); end;",
        ).unwrap();
        assert!(redeem_login_link(&db, &code).is_err());
        assert_eq!(db.n("select count(*) from lnk", pa![]), 1);
        assert_eq!(db.n("select count(*) from ses", pa![]), 0);
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger fail_session")
            .unwrap();
        let session = redeem_login_link(&db, &code).unwrap().unwrap();
        assert_eq!(session.len(), 64);
        assert!(redeem_login_link(&db, &code).unwrap().is_none());
        assert_eq!(db.n("select count(*) from ses", pa![]), 1);
        let expired = link_new(&db).unwrap();
        db.run("update lnk set exp=0", pa![]);
        assert!(redeem_login_link(&db, &expired).unwrap().is_none());
        db.0.lock().unwrap().execute_batch(
            "create trigger fail_link before insert on lnk begin select raise(abort,'injected'); end;",
        ).unwrap();
        assert!(link_new(&db).is_err());
        assert_eq!(db.n("select count(*) from lnk", pa![]), 1);
    }

    #[test]
    fn google_callback_decodes_encoded_authorization_code() {
        assert_eq!(query_value("code=a%2Fb%2Bc%3D&state=123", "code"), "a/b+c=");
        assert_eq!(query_value("code=a+b&state=x%252Fy", "code"), "a b");
        assert_eq!(query_value("code=a&code=b&state=x", "code"), "a");
        assert_eq!(query_value("error=access_denied", "code"), "");
        assert_eq!(
            query_value("other_code=malicious&code=safe", "code"),
            "safe"
        );
        assert_eq!(query_value("state=s%2Bt%3D", "state"), "s+t=");
    }
    #[test]
    fn pr_steward_state_propagates_sqlite_read_failures() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47308,
            "apollo-office".into(),
        ));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop table rp")
            .unwrap();

        assert!(try_pr_steward_state(&a).is_err());
    }

    #[tokio::test]
    async fn state_endpoint_returns_503_when_watcher_counts_are_unavailable() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47308,
            "apollo-office".into(),
        ));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop table watcher_outbox")
            .unwrap();

        assert_eq!(
            api(&a, &Method::GET, "/api/state", "", Value::Null)
                .await
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn state_endpoint_returns_503_when_a_required_sqlite_read_fails() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47308,
            "apollo-office".into(),
        ));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop table tok")
            .unwrap();
        assert_eq!(
            api(&a, &Method::GET, "/api/state", "", Value::Null)
                .await
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}

#[cfg(test)]
mod private_transport_tests {
    use super::*;
    use std::{sync::Arc, time::Duration};
    use tokio::io::AsyncReadExt;

    fn owner(port: u16) -> Ax {
        let a = Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            port,
            std::env::temp_dir(),
        ));
        a.db.run(
            "insert into ses(id,exp) values('owner-test',?)",
            pa![now() + 60_000],
        );
        a
    }

    #[tokio::test]
    async fn malformed_browser_requests_fail_before_session_revocation() {
        let a = owner(8181);
        for (i, (origin, cookie, x, body)) in [
            (
                "http://localhost:8181",
                "ao=owner-test",
                "1",
                r#"{"op":"logout"}"#,
            ),
            (
                "http://127.0.0.1:8181",
                "ao=owner-test; ao=other",
                "1",
                r#"{"op":"logout"}"#,
            ),
            (
                "http://127.0.0.1:8181",
                "ao=owner-test",
                "0",
                r#"{"op":"logout"}"#,
            ),
            (
                "http://127.0.0.1:8181",
                "ao=owner-test",
                "1",
                r#"{"op":"reset","op":"logout"}"#,
            ),
            (
                "http://127.0.0.1:8181",
                "ao=owner-test",
                "1",
                r#"{"op":"logout""#,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let req = Request::post("/api/danger")
                .header("host", "127.0.0.1:8181")
                .header("origin", origin)
                .header("cookie", cookie)
                .header("x-ao", x)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap();
            let result = h(State(a.clone()), req).await;
            assert!(result.status().is_client_error(), "malformed request {i}");
            assert_eq!(a.db.n("select count(*) from ses", pa![]), 1);
        }
    }

    #[tokio::test]
    async fn logout_rejects_partial_revocation_and_can_be_retried() {
        let a = owner(8181);
        let code = Audience::Local.issue_code(&a.db).unwrap();
        let logout = || {
            Request::post("/api/danger")
                .header("host", "127.0.0.1:8181")
                .header("origin", "http://127.0.0.1:8181")
                .header("cookie", "ao=owner-test")
                .header("x-ao", "1")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"op":"logout"}"#))
                .unwrap()
        };
        a.db.0
            .lock()
            .unwrap()
            .execute_batch(
                "create trigger keep_session before delete on ses begin select raise(ignore); end;",
            )
            .unwrap();
        assert_eq!(
            h(State(a.clone()), logout()).await.status(),
            StatusCode::CONFLICT
        );
        assert!(Audience::Local.authenticate(&a.db, "owner-test").is_some());
        assert_eq!(a.db.n("select count(*) from lnk", pa![]), 1);
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger keep_session")
            .unwrap();
        assert!(h(State(a.clone()), logout()).await.status().is_success());
        assert_eq!(
            h(State(a.clone()), logout()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(Audience::Local.redeem(&a.db, &code).unwrap().is_none());
    }

    #[tokio::test]
    async fn local_link_accepts_only_one_canonical_code() {
        let a = owner(8181);
        let code = Audience::Local.issue_code(&a.db).unwrap();
        for (i, q) in [
            format!("c={code}&c={code}"),
            format!("x=1&c={code}"),
            format!("c={code}"),
        ]
        .into_iter()
        .enumerate()
        {
            let req = Request::post(format!("/auth/link?{q}"))
                .header("host", "127.0.0.1:8181")
                .header("origin", "http://127.0.0.1:8181")
                .body(Body::empty())
                .unwrap();
            let res = h(State(a.clone()), req).await;
            assert_eq!(res.headers().contains_key("set-cookie"), i == 2);
            assert_eq!(a.db.n("select count(*) from lnk", pa![]), i64::from(i != 2));
        }
    }

    #[tokio::test]
    async fn revoked_or_expired_websocket_does_not_send_new_dashboard_state() {
        for expire in [false, true] {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            let a = owner(port);
            let app = axum::Router::new().fallback(h).with_state(a.clone());
            let server = tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
            let (status, mut socket) =
                super::t::dashboard_socket(port, "owner-test", &format!("http://127.0.0.1:{port}"))
                    .await;
            assert!(status.starts_with("HTTP/1.1 101 "));
            let length = begin_frame(&mut socket).await.unwrap();
            let mut raw = vec![0; length];
            socket.read_exact(&mut raw).await.unwrap();
            assert!(serde_json::from_slice::<Value>(&raw).unwrap()["t"].is_number());
            let sql = if expire {
                "update ses set exp=0"
            } else {
                "delete from ses"
            };
            assert_eq!(a.db.run(sql, pa![]), 1);
            a.db.ks("name", &json!("after-revocation"));
            tokio::time::timeout(Duration::from_secs(5), async {
                // Older frames may already be buffered before revocation.
                while let Some(len) = begin_frame(&mut socket).await {
                    let mut raw = vec![0; len];
                    socket.read_exact(&mut raw).await.unwrap();
                    assert_ne!(
                        serde_json::from_slice::<Value>(&raw).unwrap()["me"],
                        "after-revocation"
                    );
                }
            })
            .await
            .expect("WebSocket stayed open after revocation");
            server.abort();
        }
    }

    async fn begin_frame(s: &mut (impl tokio::io::AsyncRead + Unpin)) -> Option<usize> {
        let kind = s.read_u8().await.ok()?;
        if kind == 0x88 {
            return None;
        }
        assert_eq!(kind, 0x81);
        let len = match s.read_u8().await.unwrap() {
            126 => u64::from(s.read_u16().await.unwrap()),
            127 => s.read_u64().await.unwrap(),
            x => u64::from(x),
        };
        assert!(len <= 8 * 1024 * 1024);
        Some(len as usize)
    }
}
