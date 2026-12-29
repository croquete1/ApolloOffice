//! Read-only job and reporting views. No partial result is sent on a failed read.
use super::{access, er, js, Ax, Body, Response, StatusCode};
use crate::db::{Db, Job};
use crate::pa;
use rusqlite::{Connection, Error, Result};
use serde_json::{json, Value};

fn unavailable() -> Response<Body> {
    er(
        StatusCode::SERVICE_UNAVAILABLE,
        "data is temporarily unavailable",
    )
}

pub(super) fn response(result: Result<Value>) -> Response<Body> {
    match result {
        Ok(value) => js(value),
        Err(_) => unavailable(),
    }
}

pub(super) fn detail(
    query: &str,
    missing: &str,
    read: impl FnOnce(i64) -> Result<Option<Value>>,
) -> Response<Body> {
    let Ok(value) = access::parameter(query, "id") else {
        return er(StatusCode::BAD_REQUEST, "ambiguous identifier");
    };
    let Some(id) = value
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|id| *id > 0)
    else {
        return er(StatusCode::NOT_FOUND, missing);
    };
    match read(id) {
        Ok(None) => er(StatusCode::NOT_FOUND, missing),
        Ok(Some(value)) => js(value),
        Err(_) => unavailable(),
    }
}

pub(super) struct JobView {
    pub job: Job,
    pub schedule: Option<Value>,
    pub dependencies: Vec<Value>,
    pub cost: Value,
    pub events: Vec<Value>,
}

pub(super) fn job_view(db: &Db, id: i64) -> Result<Option<JobView>> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction()?;
    let Some(job) = Db::try_jg_on(&tx, id)? else {
        return Ok(None);
    };
    let mut schedules = Db::strict_rows(
        &tx,
        "select manual_priority,retry_after,retry_reason from job_schedule where job=?",
        pa![id],
    )?;
    if schedules.len() > 1 {
        return Err(Error::InvalidQuery);
    }
    let dependencies = Db::strict_rows(
        &tx,
        "select d.prerequisite,j.st,p.st pr_state from job_dependencies d
         left join jobs j on j.id=d.prerequisite
         left join prs p on p.repo=j.repo and p.num=j.pr
         where d.job=? order by d.prerequisite",
        pa![id],
    )?;
    let cost = Db::strict_rows(
        &tx,
        "select sum(case when sub=0 then usd end) usd, sum(case when sub=1 then usd end) val,
         sum(tin+tcw+tcr) ti, sum(tout) tou, count(*) n from cost where job=?",
        pa![id],
    )?
    .pop()
    .ok_or(Error::QueryReturnedNoRows)?;
    let events = Db::strict_rows(
        &tx,
        "select t,w,m from ev where j=? order by id desc limit 80",
        pa![id],
    )?;
    tx.commit()?;
    Ok(Some(JobView {
        job,
        schedule: schedules.pop(),
        dependencies,
        cost,
        events,
    }))
}

pub(super) fn repositories(a: &Ax) -> Result<Vec<String>> {
    let c = a.db.0.lock().unwrap();
    let mut stmt = c.prepare_cached("select full from rp where on_=1 order by full")?;
    let names = stmt.query_map([], |row| {
        let name: String = row.get(0)?;
        if name.is_empty() {
            return Err(Error::InvalidQuery);
        }
        Ok(name)
    })?;
    names.collect()
}

pub(super) fn steward_error(error: Value) -> Result<Value> {
    match error {
        Value::Null | Value::Object(_) | Value::String(_) => Ok(error),
        _ => Err(Error::InvalidQuery),
    }
}

pub(super) fn validate_steward(repo: &str, report: &Value) -> Result<()> {
    if !report.is_object() || report.get("repo").is_some_and(|name| name != repo) {
        return Err(Error::InvalidQuery);
    }
    let rows = match report.get("prs") {
        None => 0,
        Some(Value::Array(rows)) if rows.iter().all(Value::is_object) => rows.len() as i64,
        _ => return Err(Error::InvalidQuery),
    };
    // Historical records may omit counters or carry only a partial PR preview.
    let Some(summary) = report.get("summary") else {
        return Ok(());
    };
    if !summary.is_object() {
        return Err(Error::InvalidQuery);
    }
    let total = match summary.get("total") {
        Some(n) => n
            .as_i64()
            .filter(|n| *n >= rows)
            .ok_or(Error::InvalidQuery)?,
        None => rows,
    };
    let valid = |count: &Value| count.as_i64().is_some_and(|n| (0..=total).contains(&n));
    for key in [
        "blocked",
        "draft",
        "overlap",
        "ci_failed",
        "review_requested",
    ] {
        if summary.get(key).is_some_and(|n| !valid(n)) {
            return Err(Error::InvalidQuery);
        }
    }
    if summary.get("states").is_some_and(|s| {
        !s.as_object()
            .is_some_and(|states| states.values().all(valid))
    }) {
        return Err(Error::InvalidQuery);
    }
    Ok(())
}

pub(super) fn metadata(raw: &str) -> Result<Value> {
    crate::codex_usage::unique_json(raw)
        .ok()
        .filter(Value::is_object)
        .ok_or(Error::InvalidQuery)
}

fn evidence(c: &Connection, prefix: &str, id: i64) -> Result<Vec<Value>> {
    let mut stmt = c.prepare_cached("select v from kv where k like ?")?;
    let rows = stmt.query_map([format!("{prefix}:{id}:%")], |row| {
        metadata(&row.get::<_, String>(0)?)
    })?;
    rows.collect()
}

fn public_models(c: &Connection, id: i64) -> Result<Vec<String>> {
    let mut stmt = c.prepare_cached("select v from kv where k like ?")?;
    let mut rows = stmt.query([format!("routing:{id}:%")])?;
    let mut models: Vec<String> = Vec::new();
    while let Some(row) = rows.next()? {
        let entry = metadata(&row.get::<_, String>(0)?)?;
        let model = entry["model"].as_str().ok_or(Error::InvalidQuery)?;
        if !models.iter().any(|seen| seen == model) {
            models.push(model.to_owned());
            if models.len() == 32 {
                break;
            }
        }
    }
    Ok(models)
}

struct Report {
    id: i64,
    summary: Value,
    data: Value,
}

fn report_row(row: &rusqlite::Row<'_>) -> Result<Option<Report>> {
    let data = metadata(&row.get::<_, String>(8)?)?;
    match data.get("api") {
        None | Some(Value::Bool(false)) => return Ok(None),
        Some(Value::Bool(true)) => (),
        Some(n) if n.as_i64() == Some(0) => return Ok(None),
        Some(n) if n.as_i64() == Some(1) => (),
        Some(_) => return Err(Error::InvalidQuery),
    }
    let id = row.get::<_, i64>(0)?;
    let summary = json!({
        "id":id, "repo":row.get::<_,String>(1)?,
        "num":row.get::<_,i64>(2)?, "st":row.get::<_,String>(3)?,
        "why":row.get::<_,Option<String>>(4)?, "pr":row.get::<_,Option<i64>>(5)?,
        "t0":row.get::<_,i64>(6)?, "t1":row.get::<_,Option<i64>>(7)?,
    });
    Ok(Some(Report { id, summary, data }))
}

fn find_report(c: &Connection, id: i64) -> Result<Option<Report>> {
    use rusqlite::OptionalExtension;
    let report = c
        .query_row(
            "select id,repo,num,st,why,pr,t0,t1,d from jobs where id=?",
            [id],
            report_row,
        )
        .optional()?;
    Ok(report.flatten())
}

// Token-authenticated summaries never return the source, review or detailed evidence.
fn summary(c: &Connection, report: Report) -> Result<Value> {
    let Report {
        id,
        mut summary,
        data,
    } = report;
    let ok = &data["acceptance_proof"]["ok"];
    summary["acceptance_ok"] = match ok {
        Value::Null => Value::Null,
        Value::Bool(value) => json!(i64::from(*value)),
        value if value == 0 || value == 1 => value.clone(),
        _ => return Err(Error::InvalidQuery),
    };
    summary["routing_models"] = json!(public_models(c, id)?);
    Ok(summary)
}

pub(super) fn public_report(a: &Ax, id: i64) -> Result<Option<Value>> {
    let mut c = a.db.0.lock().unwrap();
    let tx = c.transaction()?;
    let result = find_report(&tx, id)?
        .map(|record| summary(&tx, record))
        .transpose()?;
    tx.commit()?;
    Ok(result)
}

pub(super) fn public_reports(a: &Ax) -> Result<Value> {
    const LIMIT: usize = 50;
    let mut c = a.db.0.lock().unwrap();
    let tx = c.transaction()?;
    let mut reports = Vec::new();
    {
        // Check the whole marker before filtering. The first of two duplicate
        // keys could otherwise hide a report from this list but not its detail.
        let mut stmt = tx.prepare(
            "select id,repo,num,st,why,pr,t0,t1,d from jobs
             where json_type(d,'$.api') is not null order by id desc",
        )?;
        for row in stmt.query_map([], report_row)? {
            if let Some(record) = row? {
                reports.push(summary(&tx, record)?);
                if reports.len() == LIMIT {
                    break;
                }
            }
        }
    }
    tx.commit()?;
    Ok(Value::Array(reports))
}

pub(super) fn private_report(a: &Ax, id: i64) -> Result<Option<Value>> {
    let (j, detail, lessons, routing) = {
        let mut c = a.db.0.lock().unwrap();
        let tx = c.transaction()?;
        let Some(Report { summary, data, .. }) = find_report(&tx, id)? else {
            return Ok(None);
        };
        let lessons = evidence(&tx, "lesson", id)?;
        let routing = evidence(&tx, "routing", id)?;
        tx.commit()?;
        (summary, data, lessons, routing)
    };
    let repo = j["repo"].as_str().ok_or(Error::InvalidQuery)?;
    let status = j["st"].as_str().ok_or(Error::InvalidQuery)?;
    let pu = j["pr"]
        .as_i64()
        .map(|n| format!("https://github.com/{repo}/pull/{n}"));
    let evidence = crate::routing::evidence_summary(&routing, &detail, status);
    Ok(Some(json!({
        "evidence_summary":evidence,
        "requirements":{
            "base":detail["preflight"]["base"], "tools":detail["preflight"]["tools"],
            "min_sdk":detail["preflight"]["min_sdk"],
            "unresolved_dependencies":detail["preflight"]["unresolved_dependencies"]
        },
        "acceptance":detail["acceptance_proof"], "diff":detail["df"], "proof":detail["proof"],
        "result":detail["f"], "review":detail["last_review"], "lessons":lessons, "routing":routing,
        "id":j["id"], "repo":repo, "issue":j["num"].as_i64().filter(|n|*n>0),
        "st":status, "why":j["why"], "pr":pu,"t0":j["t0"], "t1":j["t1"]
    })))
}
