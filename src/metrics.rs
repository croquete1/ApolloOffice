//! F16.1 operational metrics: productivity per repository and model, first
//! pass, time per phase, merge rate and cost per validated fix, for a baseline
//! window and the current one. Counts and samples are always reported apart
//! from rates; unknown values (open phases, incomplete costs, jobs without a
//! timeline) are counted separately and never read as zero.

use rusqlite::params;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const DAY: i64 = 86_400_000;
// UTC milliseconds through the end of year 9999, as in the offline observer.
const MAX_PHASE_TIMESTAMP: i64 = 253_402_300_799_999;
/// Current window: the last 30 days. Baseline: from 90 to 30 days ago.
pub const CURRENT_DAYS: i64 = 30;
pub const BASELINE_DAYS: i64 = 60;
/// A rate is compared between windows only with this many samples in each.
pub const MIN_SAMPLES: i64 = 5;

#[derive(Default, Clone)]
struct Group {
    jobs: i64,
    first_samples: i64,
    first_accepted: i64,
    prs: i64,
    merged: i64,
    merged_default: i64,
    merged_other: i64,
    merged_target_unknown: i64,
    closed: i64,
    open: i64,
    pr_unknown: i64,
    cost_known: i64,
    cost_unknown: i64,
    paid: f64,
    sub: f64,
}

fn ratio(n: i64, d: i64) -> Value {
    if d > 0 {
        json!(n as f64 / d as f64)
    } else {
        Value::Null
    }
}

impl Group {
    fn json(&self, days: i64) -> Value {
        json!({
            "jobs": self.jobs,
            "first_pass": {"samples": self.first_samples, "accepted": self.first_accepted,
                           "rate": ratio(self.first_accepted, self.first_samples)},
            "prs": {"opened": self.prs, "merged": self.merged, "closed": self.closed, "open": self.open,
                    "unknown_state": self.pr_unknown,
                    "merged_default": self.merged_default, "merged_other": self.merged_other,
                    "merged_target_unknown": self.merged_target_unknown,
                    "decided": self.merged + self.closed,
                    "merge_rate": ratio(self.merged, self.merged + self.closed)},
            "validated_fixes": self.merged_default,
            "validated_per_30d": json!(self.merged_default as f64 * 30.0 / days as f64),
            "cost": {"validated_with_complete_cost": self.cost_known,
                     "validated_with_unknown_cost": self.cost_unknown,
                     "paid_usd_per_validated_fix":
                         if self.cost_known > 0 { json!(self.paid / self.cost_known as f64) } else { Value::Null },
                     "subscription_value_usd_per_validated_fix":
                         if self.cost_known > 0 { json!(self.sub / self.cost_known as f64) } else { Value::Null }},
        })
    }
}

fn median(v: &mut [i64]) -> Option<i64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    let m = v.len() / 2;
    Some(if v.len() % 2 == 1 {
        v[m]
    } else {
        ((i128::from(v[m - 1]) + i128::from(v[m])) / 2) as i64
    })
}

fn phase_duration(start: i64, end: i64) -> Option<i64> {
    if start <= 0 || end < start || end > MAX_PHASE_TIMESTAMP {
        return None;
    }
    end.checked_sub(start)
}

fn average(values: &[i64]) -> Option<i64> {
    if values.is_empty() {
        return None;
    }
    let sum: i128 = values.iter().map(|&value| i128::from(value)).sum();
    Some((sum / values.len() as i128) as i64)
}

/// Metrics of fix jobs created in `[from, to)`.
fn window(c: &rusqlite::Connection, from: i64, to: i64) -> rusqlite::Result<Value> {
    let days = (to - from) / DAY;
    let mut groups: BTreeMap<(String, String), Group> = BTreeMap::new();
    let mut st = c.prepare(
        "select j.id, coalesce(j.repo,''),
           (select f.model from fix_attempts f where f.job=j.id
              order by (f.outcome='accepted') desc, f.id desc limit 1),
           first.model, first.outcome, j.t0
         from jobs j left join fix_attempts first on first.id=(
           select f.id from fix_attempts f where f.job=j.id and f.attempt=1
             and f.finished is not null and f.outcome in ('accepted','rejected','failed')
             order by f.id limit 1)
         where j.kind='fix' and j.t0>=? and j.t0<?",
    )?;
    let mut ids = vec![];
    let rows = st.query_map(params![from, to], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, i64>(5)?,
        ))
    })?;
    for row in rows {
        let (id, repo, model, first_model, first, _) = row?;
        ids.push((id, repo.clone()));
        // First pass belongs to the model of the first attempt: if model A
        // fails and B fixes it, A's failure is never charged to B.
        if let (Some(fm), Some(o)) = (first_model, first) {
            let g = groups.entry((repo.clone(), fm)).or_default();
            g.first_samples += 1;
            g.first_accepted += i64::from(o == "accepted");
        }
        // Job attribution is separate from unique PRs and actual consumption.
        let g = groups
            .entry((repo, model.unwrap_or_else(|| "unknown".into())))
            .or_default();
        g.jobs += 1;
    }
    // Assign each PR to the cohort of its earliest retained fix job, even if
    // subsequent jobs are in another window. Distinct models are not credited
    // to an arbitrary winner; the PR is attributed to the mixed bucket.
    // Enumerate only in-window PRs and exclude those with an older retained
    // fix. This is equivalent to MIN(t0) in the window, including null t0
    // and null repository keys. For eligible PRs keep every linked fix,
    // even outside this window; aggregate receipts per job before grouping.
    let mut pr_query = c.prepare(
        "with cohort as materialized (
           select j.repo,j.pr from jobs j where j.kind='fix' and j.pr>0
           and j.t0>=?1 and j.t0<?2 group by j.repo,j.pr
           having not exists (select 1 from jobs earlier
             where earlier.kind='fix' and earlier.pr>0 and earlier.repo is j.repo
             and earlier.pr=j.pr and earlier.t0<?1)
         ), linked as (
           select j.id, j.repo, j.pr,
             coalesce((select f.model from fix_attempts f where f.job=j.id
               order by (f.outcome='accepted') desc, f.id desc limit 1),'unknown') model,
             count(x.id) cost_rows,
             sum(case when x.id is not null and not coalesce(
               typeof(x.usd) in ('integer','real') and x.usd>=0 and x.usd<1e308
               and x.state='settled' and x.usage_complete=1 and x.sub in (0,1),0)
               then 1 else 0 end) cost_bad,
             coalesce(sum(case when x.sub=0 then x.usd end),0) paid,
             coalesce(sum(case when x.sub=1 then x.usd end),0) sub
           from cohort q cross join jobs j on j.repo is q.repo and j.pr=q.pr
           left join cost x on x.job=j.id
           where j.kind='fix' and j.pr>0 group by j.id
         )
         select coalesce(l.repo,''), case when min(l.model)=max(l.model)
             then min(l.model) else 'mixed' end,
           p.st, case when p.st='merged' and typeof(p.d)='text' and json_valid(p.d) then case
             when json_type(p.d)='object' and json_type(p.d,'$.base')='text' and json_type(p.d,'$.default_branch')='text'
             and trim(json_extract(p.d,'$.base'))<>'' and trim(json_extract(p.d,'$.default_branch'))<>''
             and (select count(*) from json_each(p.d) where key='base')=1
             and (select count(*) from json_each(p.d) where key='default_branch')=1
             then case when json_extract(p.d,'$.base')=json_extract(p.d,'$.default_branch') then 1 else 2 end
             else 0 end else 0 end target,
           sum(case when l.cost_rows=0 or l.cost_bad<>0 then 1 else 0 end),
           sum(l.paid), sum(l.sub)
         from linked l left join prs p on p.repo=l.repo and p.num=l.pr
         group by l.repo,l.pr,p.st",
    )?;
    let prs = pr_query.query_map(params![from, to], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, f64>(5)?,
            r.get::<_, f64>(6)?,
        ))
    })?;
    for row in prs {
        let (repo, model, pr_st, target, incomplete_jobs, paid, sub) = row?;
        let g = groups.entry((repo, model)).or_default();
        g.prs += 1;
        match pr_st.as_deref() {
            Some("merged") => {
                g.merged += 1;
                // Merge rate covers every merged PR, but only confirmed
                // default-branch integration validates a correction.
                match target {
                    1 => g.merged_default += 1,
                    2 => {
                        g.merged_other += 1;
                        continue;
                    }
                    _ => {
                        g.merged_target_unknown += 1;
                        continue;
                    }
                }
                // Every associated job must have complete observed costs.
                if incomplete_jobs == 0 && paid.is_finite() && sub.is_finite() {
                    g.cost_known += 1;
                    g.paid += paid;
                    g.sub += sub;
                } else {
                    g.cost_unknown += 1;
                }
            }
            Some("closed") => g.closed += 1,
            Some("open") => g.open += 1,
            // Not tracked or an unexpected state: unknown, not open.
            _ => g.pr_unknown += 1,
        }
    }
    // Actual consumption by the model on the receipt, never by the winning
    // candidate. Known subtotals are partial when unknown_receipts is nonzero.
    let mut consumption_query = c.prepare(
        "with receipts as (
           select coalesce(j.repo,'') repo, coalesce(nullif(x.md,''),'unknown') model,
             x.sub, x.usd, coalesce(typeof(x.usd) in ('integer','real')
               and x.usd>=0 and x.usd<1e308 and x.state='settled'
               and x.usage_complete=1 and x.sub in (0,1),0) known
           from cost x join jobs j on j.id=x.job
           where j.kind='fix' and j.t0>=? and j.t0<?
         )
         select repo,model,count(*),sum(1-known),
           sum(case when known and sub=0 then usd end),
           sum(case when known and sub=1 then usd end)
         from receipts group by repo,model order by repo,model",
    )?;
    let consumption = consumption_query
        .query_map(params![from, to], |r| {
            Ok(json!({
                "repo":r.get::<_, String>(0)?,
                "model":r.get::<_, String>(1)?,
                "receipts":r.get::<_, i64>(2)?,
                "unknown_receipts":r.get::<_, i64>(3)?,
                "known_paid_usd":r.get::<_, Option<f64>>(4)?,
                "known_subscription_value_usd":r.get::<_, Option<f64>>(5)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // Time per phase: duration of each logged state until the next one.
    let mut phases: BTreeMap<(String, String), Vec<i64>> = BTreeMap::new();
    let mut open: BTreeMap<String, i64> = BTreeMap::new();
    let mut history: BTreeMap<String, Value> = BTreeMap::new();
    let mut invalid_intervals: BTreeMap<String, u64> = BTreeMap::new();
    // Read a bounded number of job histories per statement. The existing
    // (job,id) index supplies the same per-job ordering, including equal or
    // invalid timestamps. Keep only the current job's history in memory.
    const PHASE_BATCH: usize = 128;
    ids.sort_unstable_by_key(|(id, _)| *id);
    for chunk in ids.chunks(PHASE_BATCH) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let mut log = c.prepare_cached(&format!(
            "select job, st, t, origin from job_phase_log
             where job in ({placeholders}) order by job,id"
        ))?;
        let mut rows = log
            .query_map(
                rusqlite::params_from_iter(chunk.iter().map(|(id, _)| id)),
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )?
            .peekable();
        for (id, repo) in chunk {
            let mut entries = Vec::new();
            while let Some(next) = rows.peek() {
                if matches!(next, Ok((job, _, _, _)) if job != id) {
                    break;
                }
                let (_, st, t, origin) = rows.next().expect("peeked phase row")?;
                entries.push((st, t, origin));
            }
            // Complete: starts at creation. Partial: the job predates the log, so
            // its first phase has no known start. None: no entry at all.
            let kind = match entries.first() {
                None => "none",
                Some(e) if e.2 == "insert" => "complete",
                Some(_) => "partial",
            };
            let h = history
                .entry(repo.clone())
                .or_insert_with(|| json!({"complete": 0, "partial": 0, "none": 0}));
            h[kind] = json!(h[kind].as_i64().unwrap_or(0) + 1);
            if entries.is_empty() {
                continue;
            }
            for w in entries.windows(2) {
                let phase = w[0].0.clone().unwrap_or_default();
                if let Some(duration) = phase_duration(w[0].1, w[1].1) {
                    phases
                        .entry((repo.clone(), phase))
                        .or_default()
                        .push(duration);
                } else {
                    *invalid_intervals.entry(repo.clone()).or_default() += 1;
                }
            }
            let last = entries.last().and_then(|e| e.0.clone()).unwrap_or_default();
            if !matches!(last.as_str(), "done" | "drop" | "x") {
                *open.entry(repo.clone()).or_default() += 1;
            }
        }
        // Every returned row must belong to a requested job. Do not silently
        // discard unexpected rows or a late SQLite error.
        if rows.next().is_some() {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    let by_model: Vec<Value> = groups
        .iter()
        .map(|((repo, model), g)| {
            let mut v = g.json(days);
            v["repo"] = json!(repo);
            v["model"] = json!(model);
            v
        })
        .collect();
    let mut total = Group::default();
    for g in groups.values() {
        total.jobs += g.jobs;
        total.first_samples += g.first_samples;
        total.first_accepted += g.first_accepted;
        total.prs += g.prs;
        total.merged += g.merged;
        total.merged_default += g.merged_default;
        total.merged_other += g.merged_other;
        total.merged_target_unknown += g.merged_target_unknown;
        total.closed += g.closed;
        total.open += g.open;
        total.pr_unknown += g.pr_unknown;
        total.cost_known += g.cost_known;
        total.cost_unknown += g.cost_unknown;
        total.paid += g.paid;
        total.sub += g.sub;
    }
    let phase_rows: Vec<Value> = phases
        .into_iter()
        .map(|((repo, phase), mut d)| {
            let n = d.len() as i64;
            let avg = average(&d);
            json!({"repo": repo, "phase": phase, "samples": n,
                   "median_ms": median(&mut d), "avg_ms": avg})
        })
        .collect();
    Ok(json!({
        "from": from, "to": to, "days": days,
        "total": total.json(days),
        "by_repo_model": by_model,
        "pr_cohort": "earliest_retained_fix_job",
        "cost_basis": "whole_pr_attributed_to_candidate_model_or_mixed",
        "consumption_by_repo_model": consumption,
        "phases": phase_rows,
        "jobs_in_open_phase": open,
        "phase_history": history,
        "invalid_phase_intervals": invalid_intervals,
    }))
}

/// Delta of a rate between windows, only when both have enough samples.
fn delta(base: &Value, cur: &Value, rate: &str, samples: &str) -> Value {
    let (bn, cn) = (
        base[samples].as_i64().unwrap_or(0),
        cur[samples].as_i64().unwrap_or(0),
    );
    match (base[rate].as_f64(), cur[rate].as_f64()) {
        (Some(b), Some(c)) if bn >= MIN_SAMPLES && cn >= MIN_SAMPLES => json!(c - b),
        _ => Value::Null,
    }
}

pub fn ops_metrics(c: &rusqlite::Connection, at: i64) -> rusqlite::Result<Value> {
    let split = at - CURRENT_DAYS * DAY;
    let base = window(c, split - BASELINE_DAYS * DAY, split)?;
    let cur = window(c, split, at + 1)?;
    let comparison = json!({
        "min_samples": MIN_SAMPLES,
        "first_pass_rate": delta(&base["total"]["first_pass"], &cur["total"]["first_pass"], "rate", "samples"),
        "merge_rate": delta(&base["total"]["prs"], &cur["total"]["prs"], "merge_rate", "decided"),
    });
    Ok(json!({"generated_at": at, "baseline": base, "current": cur, "comparison": comparison}))
}

#[cfg(test)]
mod t {
    use super::*;
    use crate::db::Db;
    use rusqlite::params;

    fn job(c: &rusqlite::Connection, repo: &str, t0: i64, pr: i64) -> i64 {
        c.execute(
            "insert into jobs(repo,num,kind,st,pr,t0) values(?,1,'fix','vet',?,?)",
            params![repo, if pr > 0 { Some(pr) } else { None }, t0],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn attempt(c: &rusqlite::Connection, job: i64, n: i64, model: &str, outcome: &str) {
        c.execute(
            "insert into fix_attempts(job,attempt,model,started,finished,elapsed_ms,outcome)
             values(?,?,?,1,2,1,?)",
            params![job, n, model, outcome],
        )
        .unwrap();
    }

    fn pr(c: &rusqlite::Connection, repo: &str, num: i64, st: &str) {
        c.execute(
            "insert into prs(repo,num,st,d) values(?,?,?,?)",
            params![repo, num, st, r#"{"base":"main","default_branch":"main"}"#],
        )
        .unwrap();
    }

    fn cost(c: &rusqlite::Connection, job: i64, usd: Option<f64>, sub: i64, state: &str) {
        c.execute(
            "insert into cost(t,day,job,repo,w,md,sub,usd,state) values(1,'d',?,'o/r','fix','m',?,?,?)",
            params![job, sub, usd, state],
        )
        .unwrap();
    }

    #[test]
    fn unique_pr_cohort_and_receipt_model_consumption_are_independent() {
        let db = Db::mem();
        let at = 100 * DAY;
        let c = db.0.lock().unwrap();
        let a = job(&c, "o/r", at - 40 * DAY, 1);
        let b = job(&c, "o/r", at - DAY, 1);
        attempt(&c, a, 1, "mA", "accepted");
        attempt(&c, b, 1, "mB", "accepted");
        pr(&c, "o/r", 1, "merged");
        cost(&c, a, Some(0.8), 0, "settled");
        cost(&c, b, Some(0.2), 0, "settled");
        c.execute("update cost set md='mA' where job=?", [a])
            .unwrap();
        c.execute("update cost set md='mB' where job=?", [b])
            .unwrap();
        let result = ops_metrics(&c, at).unwrap();
        assert_eq!(result["baseline"]["total"]["validated_fixes"], 1);
        assert_eq!(result["current"]["total"]["validated_fixes"], 0);
        let mixed = result["baseline"]["by_repo_model"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["model"] == "mixed")
            .unwrap();
        assert_eq!(mixed["cost"]["paid_usd_per_validated_fix"], 1.0);
        assert_eq!(
            result["current"]["consumption_by_repo_model"][0]["model"],
            "mB"
        );
        assert_eq!(
            result["current"]["consumption_by_repo_model"][0]["known_paid_usd"],
            0.2
        );
        c.execute("delete from cost where job=?", [b]).unwrap();
        let result = ops_metrics(&c, at).unwrap();
        assert_eq!(
            result["baseline"]["total"]["cost"]["validated_with_unknown_cost"],
            1
        );
        assert!(result["baseline"]["total"]["cost"]["paid_usd_per_validated_fix"].is_null());
    }

    #[test]
    fn pr_cohort_prefilter_preserves_cross_window_jobs_and_null_keys() {
        let db = Db::mem();
        let at = 100 * DAY;
        let c = db.0.lock().unwrap();
        let current = job(&c, "o/r", at - DAY, 1);
        let future = job(&c, "o/r", at + DAY, 1);
        let no_time = job(&c, "o/r", at - DAY, 1);
        c.execute("update jobs set t0=null where id=?", [no_time])
            .unwrap();
        for (id, model, usd) in [
            (current, "m1", 1.0),
            (future, "m2", 2.0),
            (no_time, "m1", 4.0),
        ] {
            attempt(&c, id, 1, model, "accepted");
            cost(&c, id, Some(usd), 0, "settled");
        }
        pr(&c, "o/r", 1, "merged");

        // A PR whose earliest job predates both windows stays excluded,
        // even if a later job would otherwise belong to the current window.
        job(&c, "o/r", at - 95 * DAY, 2);
        job(&c, "o/r", at - DAY, 2);
        pr(&c, "o/r", 2, "merged");

        // The same PR number in another repository is a different cohort.
        job(&c, "other/r", at - 40 * DAY, 1);
        pr(&c, "other/r", 1, "open");

        // Legacy null repo keys group together but cannot match a tracked PR.
        let null_repo = job(&c, "o/r", at - DAY, 3);
        c.execute("update jobs set repo=null where id=?", [null_repo])
            .unwrap();
        let empty_repo = job(&c, "", at - DAY, 3);
        assert_ne!(null_repo, empty_repo);

        let result = ops_metrics(&c, at).unwrap();
        let cur = &result["current"];
        assert_eq!(cur["total"]["prs"]["opened"], 3);
        assert_eq!(cur["total"]["prs"]["unknown_state"], 2);
        assert_eq!(cur["total"]["validated_fixes"], 1);
        assert_eq!(cur["total"]["cost"]["paid_usd_per_validated_fix"], 7.0);
        let mixed = cur["by_repo_model"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["model"] == "mixed")
            .unwrap();
        assert_eq!(mixed["validated_fixes"], 1);
        assert_eq!(result["baseline"]["total"]["prs"]["opened"], 1);
        assert_eq!(result["baseline"]["total"]["prs"]["open"], 1);
    }

    #[test]
    fn indexed_cohorts_preserve_boundaries_ties_and_nonfix_history() {
        let db = Db::mem();
        let at = 100 * DAY;
        let split = at - CURRENT_DAYS * DAY;
        let start = split - BASELINE_DAYS * DAY;
        let c = db.0.lock().unwrap();
        // An older review is not an earlier fix. Both linked fixes at the
        // split belong to one current PR, not two baseline/current PRs.
        let prior_review = job(&c, "o/r", start - 1, 1);
        c.execute("update jobs set kind='review' where id=?", [prior_review])
            .unwrap();
        for t in [split, split, at + 1] {
            let id = job(&c, "o/r", t, 1);
            attempt(&c, id, 1, "m", "accepted");
            cost(&c, id, Some(1.0), 0, "settled");
        }
        pr(&c, "o/r", 1, "merged");
        // Inclusive lower bound, exclusive upper bound, and an earlier
        // retained job outside both windows.
        job(&c, "o/r", start, 2);
        job(&c, "o/r", split, 2);
        pr(&c, "o/r", 2, "open");
        job(&c, "o/r", start - 1, 3);
        job(&c, "o/r", split, 3);
        pr(&c, "o/r", 3, "merged");
        job(&c, "o/r", at + 1, 4);
        pr(&c, "o/r", 4, "open");
        job(&c, "o/r", at, 5);
        pr(&c, "o/r", 5, "closed");
        let result = ops_metrics(&c, at).unwrap();
        assert_eq!(result["baseline"]["total"]["prs"]["opened"], 1);
        assert_eq!(result["baseline"]["total"]["prs"]["open"], 1);
        assert_eq!(result["current"]["total"]["prs"]["opened"], 2);
        assert_eq!(result["current"]["total"]["prs"]["closed"], 1);
        assert_eq!(result["current"]["total"]["validated_fixes"], 1);
        assert_eq!(
            result["current"]["total"]["cost"]["paid_usd_per_validated_fix"],
            3.0
        );
        // Compare the entire public result without the additive indexes.
        c.execute_batch("drop index jobs_fix_time; drop index jobs_fix_pr_time;")
            .unwrap();
        assert_eq!(ops_metrics(&c, at).unwrap(), result);
    }

    #[test]
    fn pr_cost_aggregation_preserves_missing_and_invalid_receipts() {
        let db = Db::mem();
        let at = 100 * DAY;
        let c = db.0.lock().unwrap();
        for number in 1..=5 {
            let id = job(&c, "o/r", at - DAY, number);
            attempt(&c, id, 1, "m", "accepted");
            pr(&c, "o/r", number, "merged");
            match number {
                1 => {
                    cost(&c, id, Some(0.0), 0, "settled");
                    cost(&c, id, Some(2.0), 0, "settled");
                    cost(&c, id, Some(3.0), 1, "settled");
                }
                2 => {
                    cost(&c, id, Some(10.0), 0, "settled");
                    cost(&c, id, None, 1, "settled");
                }
                3 => {
                    cost(&c, id, Some(10.0), 0, "settled");
                    cost(&c, id, Some(0.0), 1, "uncertain");
                }
                4 => {
                    cost(&c, id, Some(0.0), 0, "settled");
                    c.execute("update cost set usage_complete=0 where job=?", [id])
                        .unwrap();
                }
                _ => {} // No receipt: unknown, not zero.
            }
        }
        let m = ops_metrics(&c, at).unwrap();
        let total = &m["current"]["total"];
        assert_eq!(total["validated_fixes"], 5);
        assert_eq!(total["cost"]["validated_with_complete_cost"], 1);
        assert_eq!(total["cost"]["validated_with_unknown_cost"], 4);
        assert_eq!(total["cost"]["paid_usd_per_validated_fix"], 2.0);
        assert_eq!(
            total["cost"]["subscription_value_usd_per_validated_fix"],
            3.0
        );
        c.execute_batch("drop index cost_job_metrics;").unwrap();
        assert_eq!(ops_metrics(&c, at).unwrap(), m);
    }

    #[test]
    fn first_pass_uses_earliest_completed_valid_attempt_without_duplicate_jobs() {
        let db = Db::mem();
        let at = 100 * DAY;
        let c = db.0.lock().unwrap();
        let a = job(&c, "o/r", at - DAY, 0);
        let b = job(&c, "o/r", at - DAY, 0);
        let empty = job(&c, "o/r", at - DAY, 0);
        c.execute(
            "insert into fix_attempts(job,attempt,model,started) values(?,1,'unfinished',1)",
            [a],
        )
        .unwrap();
        attempt(&c, a, 1, "invalid", "unknown");
        attempt(&c, a, 1, "first", "rejected");
        attempt(&c, a, 1, "duplicate", "accepted");
        attempt(&c, a, 2, "later", "accepted");
        attempt(&c, b, 2, "later", "accepted");
        assert_ne!(a, empty);
        let m = ops_metrics(&c, at).unwrap();
        let cur = &m["current"];
        assert_eq!(cur["total"]["jobs"], 3);
        assert_eq!(cur["total"]["first_pass"]["samples"], 1);
        assert_eq!(cur["total"]["first_pass"]["accepted"], 0);
        let rows = cur["by_repo_model"].as_array().unwrap();
        let first = rows.iter().find(|row| row["model"] == "first").unwrap();
        assert_eq!(first["first_pass"]["samples"], 1);
        assert_eq!(first["jobs"], 0);
        let later = rows.iter().find(|row| row["model"] == "later").unwrap();
        assert_eq!(later["jobs"], 2);
        assert_eq!(later["first_pass"]["samples"], 0);
    }

    #[test]
    fn phase_duration_rejects_invalid_timestamps_and_preserves_zero() {
        assert_eq!(phase_duration(i64::MIN, i64::MAX), None);
        assert_eq!(phase_duration(0, 100), None);
        assert_eq!(phase_duration(100, 99), None);
        assert_eq!(phase_duration(1, MAX_PHASE_TIMESTAMP + 1), None);
        assert_eq!(phase_duration(100, 100), Some(0));
        assert_eq!(
            phase_duration(1, MAX_PHASE_TIMESTAMP),
            Some(MAX_PHASE_TIMESTAMP - 1)
        );
    }

    #[test]
    fn phase_aggregates_do_not_overflow() {
        let mut values = [i64::MAX - 2, i64::MAX];
        assert_eq!(median(&mut values), Some(i64::MAX - 1));
        assert_eq!(average(&values), Some(i64::MAX - 1));
        assert_eq!(average(&[]), None);
        assert_eq!(median(&mut []), None);
    }

    #[test]
    fn malformed_phase_intervals_do_not_hide_valid_history() {
        let db = Db::mem();
        let at = 100 * DAY;
        let c = db.0.lock().unwrap();
        let bad = job(&c, "o/r", at - DAY, 0);
        let good = job(&c, "o/r", at - DAY, 0);
        for id in [bad, good] {
            c.execute("delete from job_phase_log where job=?", [id])
                .unwrap();
        }
        for (id, phase, t, origin) in [
            (bad, "vet", i64::MIN, "insert"),
            (bad, "ci", i64::MAX, "update"),
            (bad, "review", 100, "update"),
            (good, "vet", 100, "insert"),
            (good, "ci", 100, "update"),
            (good, "done", 150, "update"),
        ] {
            c.execute(
                "insert into job_phase_log(job,st,t,origin) values(?,?,?,?)",
                params![id, phase, t, origin],
            )
            .unwrap();
        }
        let m = ops_metrics(&c, at).unwrap();
        let cur = &m["current"];
        assert_eq!(cur["invalid_phase_intervals"]["o/r"], 2);
        let phases = cur["phases"].as_array().unwrap();
        assert_eq!(phases.len(), 2);
        let vet = phases.iter().find(|row| row["phase"] == "vet").unwrap();
        let ci = phases.iter().find(|row| row["phase"] == "ci").unwrap();
        assert_eq!(vet["samples"], 1);
        assert_eq!(vet["median_ms"], 0);
        assert_eq!(vet["avg_ms"], 0);
        assert_eq!(ci["samples"], 1);
        assert_eq!(ci["median_ms"], 50);
        assert_eq!(ci["avg_ms"], 50);
    }

    #[test]
    fn batched_phase_history_preserves_missing_partial_and_invalid_rows() {
        let db = Db::mem();
        let at = 100 * DAY;
        let c = db.0.lock().unwrap();
        let mut invalid_job = 0;
        for n in 1..=260 {
            let repo = if n % 2 == 0 { "o/a" } else { "o/b" };
            let id = job(&c, repo, at - DAY, 0);
            c.execute("delete from job_phase_log where job=?", [id])
                .unwrap();
            let entries = match n % 4 {
                0 => vec![],
                1 => vec![(None, 100, "update")],
                2 => vec![(Some("vet"), 100, "insert"), (Some("done"), 150, "update")],
                _ => {
                    invalid_job = id;
                    vec![(Some("vet"), 100, "insert"), (Some("fix"), 99, "update")]
                }
            };
            for (st, t, origin) in entries {
                c.execute(
                    "insert into job_phase_log(job,st,t,origin) values(?,?,?,?)",
                    params![id, st, t, origin],
                )
                .unwrap();
            }
        }
        let m = ops_metrics(&c, at).unwrap();
        let current = &m["current"];
        assert_eq!(
            current["phase_history"],
            json!({"o/a":{"complete":65,"partial":0,"none":65},
                   "o/b":{"complete":65,"partial":65,"none":0}})
        );
        assert_eq!(current["jobs_in_open_phase"], json!({"o/b":130}));
        assert_eq!(current["invalid_phase_intervals"], json!({"o/b":65}));
        assert_eq!(
            current["phases"],
            json!([{"repo":"o/a","phase":"vet","samples":65,
                    "median_ms":50,"avg_ms":50}])
        );
        assert_eq!(m["baseline"]["phases"], json!([]));
        c.execute(
            "update job_phase_log set t='invalid' where job=?",
            [invalid_job],
        )
        .unwrap();
        assert!(ops_metrics(&c, at).is_err());
    }

    #[test]
    fn metrics_separate_counts_rates_unknown_costs_and_phases() {
        let db = Db::mem();
        let at = 100 * DAY;
        let now = at - DAY; // inside the current window
        let c = db.0.lock().unwrap();
        // m1: first pass accepted, merged, complete cost (paid 2 + subscription 1).
        let a = job(&c, "o/r", now, 1);
        attempt(&c, a, 1, "m1", "accepted");
        pr(&c, "o/r", 1, "merged");
        cost(&c, a, Some(2.0), 0, "settled");
        cost(&c, a, Some(1.0), 1, "settled");
        // mA fails first, m1 fixes it: the failure is mA's first pass, the
        // merged fix (uncertain cost) is m1's.
        let b = job(&c, "o/r", now, 2);
        attempt(&c, b, 1, "mA", "rejected");
        attempt(&c, b, 2, "m1", "accepted");
        pr(&c, "o/r", 2, "merged");
        cost(&c, b, Some(5.0), 0, "uncertain");
        // m1: merged without any cost row (unknown, not free).
        let e = job(&c, "o/r", now, 4);
        attempt(&c, e, 1, "m1", "accepted");
        pr(&c, "o/r", 4, "merged");
        // m1: PR closed without merge.
        let d = job(&c, "o/r", now, 3);
        attempt(&c, d, 1, "m1", "failed");
        pr(&c, "o/r", 3, "closed");
        // No attempt yet: model unknown; its PR has no known state.
        let u = job(&c, "o/r", now, 9);
        // A running first attempt is not a sample.
        let r = job(&c, "o/r", now, 0);
        c.execute(
            "insert into fix_attempts(job,attempt,model,started) values(?,1,'m2',1)",
            [r],
        )
        .unwrap();
        // Baseline window job; and one older than both windows.
        job(&c, "o/r", at - 40 * DAY, 0);
        job(&c, "o/r", at - 200 * DAY, 0);
        // Phase timeline of `a`: vet 1 s, ci 3 s, then done.
        c.execute("update jobs set st='ci' where id=?", [a])
            .unwrap();
        c.execute("update jobs set st='ci' where id=?", [a])
            .unwrap(); // unchanged: no entry
        c.execute("update jobs set st='done' where id=?", [a])
            .unwrap();
        let ids: Vec<i64> = c
            .prepare("select id from job_phase_log where job=? order by id")
            .unwrap()
            .query_map([a], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(ids.len(), 3, "creation and two real transitions");
        for (id, t) in ids.iter().zip([10_000, 11_000, 14_000]) {
            c.execute("update job_phase_log set t=? where id=?", params![t, id])
                .unwrap();
        }
        // `d` has no timeline: created before the log existed.
        c.execute("delete from job_phase_log where job=?", [d])
            .unwrap();
        // `u` predates the log but changed state since: partial timeline.
        c.execute("delete from job_phase_log where job=?", [u])
            .unwrap();
        c.execute("update jobs set st='ci' where id=?", [u])
            .unwrap();

        let m = ops_metrics(&c, at).unwrap();
        let cur = &m["current"];
        let row = |model: &str| {
            cur["by_repo_model"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["model"] == model)
                .unwrap()
                .clone()
        };
        let m1 = row("m1");
        assert_eq!(m1["jobs"], 4);
        assert_eq!(m1["first_pass"]["samples"], 3, "b's first attempt is mA's");
        assert_eq!(m1["first_pass"]["accepted"], 2);
        assert_eq!(m1["prs"]["merged"], 3);
        assert_eq!(m1["prs"]["closed"], 1);
        assert_eq!(m1["prs"]["merge_rate"], 0.75);
        assert_eq!(m1["validated_fixes"], 3);
        assert_eq!(m1["cost"]["validated_with_complete_cost"], 1);
        assert_eq!(m1["cost"]["validated_with_unknown_cost"], 2);
        assert_eq!(m1["cost"]["paid_usd_per_validated_fix"], 2.0);
        assert_eq!(m1["cost"]["subscription_value_usd_per_validated_fix"], 1.0);
        let ma = row("mA");
        assert_eq!(ma["first_pass"]["samples"], 1);
        assert_eq!(
            ma["first_pass"]["accepted"], 0,
            "mA's failure is not charged to m1"
        );
        assert_eq!(ma["jobs"], 0, "the merged fix is m1's");
        let unknown = row("unknown");
        assert_eq!(unknown["jobs"], 1);
        assert!(
            unknown["first_pass"]["rate"].is_null(),
            "no samples is not 0%"
        );
        assert!(unknown["prs"]["merge_rate"].is_null());
        assert_eq!(
            unknown["prs"]["unknown_state"], 1,
            "an untracked PR is unknown"
        );
        assert_eq!(unknown["prs"]["open"], 0, "not open");
        assert!(unknown["cost"]["paid_usd_per_validated_fix"].is_null());
        assert_eq!(
            row("m2")["first_pass"]["samples"],
            0,
            "running attempt excluded"
        );
        assert_eq!(cur["total"]["jobs"], 6);
        assert_eq!(
            m["baseline"]["total"]["jobs"], 1,
            "older jobs are outside both windows"
        );
        let phase = |p: &str| {
            cur["phases"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["phase"] == p)
                .unwrap()
                .clone()
        };
        assert_eq!(phase("vet")["samples"], 1);
        assert_eq!(phase("vet")["median_ms"], 1000);
        assert_eq!(phase("ci")["median_ms"], 3000);
        assert!(cur["phases"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["phase"] != "done"));
        assert_eq!(
            cur["phase_history"]["o/r"],
            json!({"complete": 4, "partial": 1, "none": 1})
        );
        assert_eq!(
            cur["jobs_in_open_phase"]["o/r"], 4,
            "every job except `a` and `d`"
        );
        // Below the minimum samples, windows are shown but not compared.
        assert!(m["comparison"]["first_pass_rate"].is_null());
        assert!(m["comparison"]["merge_rate"].is_null());
    }

    #[test]
    fn merged_target_requires_unambiguous_default_branch_evidence() {
        let db = Db::mem();
        let at = 100 * DAY;
        let c = db.0.lock().unwrap();
        let fixtures = [
            ("merged", r#"{"base":"main","default_branch":"main"}"#),
            ("merged", r#"{"base":"release/1","default_branch":"main"}"#),
            ("merged", "{}"),
            ("merged", "not-json"),
            ("merged", r#"{"base":1,"default_branch":1}"#),
            (
                "merged",
                r#"{"base":"main","base":"release","default_branch":"main"}"#,
            ),
            ("open", "not-json"),
            ("closed", "{}"),
            ("merged", r#"{"base":"","default_branch":""}"#),
            ("merged", r#"{"base":"main","default_branch":"main"}"#),
        ];
        for (i, (st, metadata)) in fixtures.into_iter().enumerate() {
            let number = i as i64 + 1;
            let id = job(&c, "o/r", at - DAY, number);
            attempt(&c, id, 1, "m", "accepted");
            pr(&c, "o/r", number, st);
            c.execute(
                "update prs set d=? where repo='o/r' and num=?",
                params![metadata, number],
            )
            .unwrap();
            cost(&c, id, Some(number as f64), 0, "settled");
        }
        let duplicate = job(&c, "o/r", at - DAY, 1);
        attempt(&c, duplicate, 1, "m", "accepted");
        cost(&c, duplicate, Some(1.0), 0, "settled");
        job(&c, "o/r", at - DAY, 99);
        let m = ops_metrics(&c, at).unwrap();
        let total = &m["current"]["total"];
        assert_eq!(total["prs"]["merged"], 8);
        assert_eq!(total["prs"]["merged_default"], 2);
        assert_eq!(total["prs"]["merged_other"], 1);
        assert_eq!(total["prs"]["merged_target_unknown"], 5);
        assert_eq!(total["prs"]["decided"], 9);
        assert_eq!(total["prs"]["merge_rate"], json!(8.0 / 9.0));
        assert_eq!(total["prs"]["unknown_state"], 1);
        assert_eq!(total["prs"]["open"], 1);
        assert_eq!(total["validated_fixes"], 2);
        assert_eq!(total["validated_per_30d"], 2.0);
        assert_eq!(total["cost"]["validated_with_complete_cost"], 2);
        assert_eq!(total["cost"]["validated_with_unknown_cost"], 0);
        assert_eq!(total["cost"]["paid_usd_per_validated_fix"], 6.0);
    }

    #[test]
    fn windows_are_compared_only_with_enough_samples() {
        let db = Db::mem();
        let at = 100 * DAY;
        let c = db.0.lock().unwrap();
        for (i, (t0, ok)) in (0..MIN_SAMPLES)
            .map(|_| (at - 40 * DAY, false))
            .chain((0..MIN_SAMPLES).map(|_| (at - DAY, true)))
            .enumerate()
        {
            let n = i as i64 + 1;
            let j = job(&c, "o/r", t0, n);
            attempt(&c, j, 1, "m", if ok { "accepted" } else { "rejected" });
            pr(&c, "o/r", n, if ok { "merged" } else { "closed" });
        }
        let m = ops_metrics(&c, at).unwrap();
        assert_eq!(m["comparison"]["first_pass_rate"], 1.0);
        assert_eq!(m["comparison"]["merge_rate"], 1.0);
        assert_eq!(m["baseline"]["total"]["first_pass"]["samples"], MIN_SAMPLES);
        assert_eq!(m["current"]["total"]["validated_fixes"], MIN_SAMPLES);
        // One sample fewer in the baseline: no comparison.
        c.execute(
            "delete from jobs where t0=? and id=(select min(id) from jobs)",
            [at - 40 * DAY],
        )
        .unwrap();
        let m = ops_metrics(&c, at).unwrap();
        assert!(m["comparison"]["first_pass_rate"].is_null());
        assert_eq!(
            c.query_row("select count(*) from job_phase_log where job=1", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
            0,
            "a deleted job leaves no timeline"
        );
    }
}
