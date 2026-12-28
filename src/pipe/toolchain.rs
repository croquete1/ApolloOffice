use super::{has_staged_checkpoint, host_retry_delay, prepare_host_retry, Ax, Job, Out, R, X};
use crate::{
    db::{now, Db, RetryObservation},
    sh::private,
};
use rusqlite::{Connection, OptionalExtension};

#[cfg(test)]
mod tests;

fn timeout(out: &Out) -> Option<&str> {
    if out.c != 75 || !out.o.is_empty() {
        return None;
    }
    let stage = out.e.strip_prefix("Private worker requires compatible Node and pnpm versions and verified project metadata (")?
        .strip_suffix(" timed out)\n")?;
    matches!(stage, "node" | "npm" | "pnpm" | "yarn").then_some(stage)
}

pub(super) fn matches_host(data: &serde_json::Value, host: &str) -> bool {
    data.get("private_worker").is_none() || (!host.is_empty() && data["h"] == host)
}

fn fresh(job: &Job) -> bool {
    job.st == "ready"
        && !job.h().is_empty()
        && job.d["private_worker"].is_string()
        && ["rs", "rp"]
            .iter()
            .all(|key| job.d.get(*key).is_none_or(|value| value == false))
        && !has_staged_checkpoint(job)
        && [
            "private_source",
            "private_grant",
            "base",
            "br",
            "proof",
            "pr_ci_checkpoint",
            "fix_push_intent",
            "fork_intent",
            "local_rewrite_intent",
            "hunter_result",
        ]
        .iter()
        .all(|key| job.d.get(*key).is_none())
}

pub(super) struct Admission {
    observed: RetryObservation,
    admitted_at: i64,
    priority: Option<i64>,
    attempt: i64,
}

impl Admission {
    pub(super) fn observe(a: &Ax, job: &Job) -> R<Option<Self>> {
        if a.coordinator.is_none() || !fresh(job) {
            return Ok(None);
        }
        let Some(attempt) = super::next_host_attempt(job) else {
            return Ok(None);
        };
        let unavailable = || X::Defer("Private worker admission changed before preflight".into());
        let c = a.db.0.lock().unwrap();
        let observed = Db::observe_retry_on(&c, job.id).map_err(|_| unavailable())?;
        if observed.job != *job {
            return Err(unavailable());
        }
        let slot = c
            .query_row(
                "select admitted_at,manual_priority from job_schedule
            where job=?1 and admitted_at>0 and retry_after=0 and retry_reason=''",
                [job.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| unavailable())?;
        Ok(slot.map(|(admitted_at, priority)| Self {
            observed,
            admitted_at,
            priority,
            attempt,
        }))
    }

    fn current(&self, a: &Ax, c: &Connection, scheduled: bool) -> rusqlite::Result<bool> {
        let job = &self.observed.job;
        if !private::checkpoint(a, c, job, &job.d)? {
            return Ok(false);
        }
        c.query_row(
            "select exists(select 1 from job_schedule where job=?1 and admitted_at=?2
            and manual_priority is ?3 and (?4 or (retry_after=0 and retry_reason='')))",
            rusqlite::params![job.id, self.admitted_at, self.priority, scheduled],
            |r| r.get(0),
        )
    }

    fn defer(&self, a: &Ax, deadline: i64, reason: &str) -> rusqlite::Result<()> {
        let mut next = self.observed.job.clone();
        prepare_host_retry(&mut next, self.attempt, false, false, false);
        a.db.defer_host_retry_if(&self.observed, &next, deadline, reason, |c, scheduled| {
            let expected = if scheduled { &next } else { &self.observed.job };
            Ok(
                self.current(a, c, scheduled)?
                    && Db::observe_retry_on(c, next.id)?.job == *expected,
            )
        })
    }

    // Only the image supervisor can request another admission, never an exit
    // code from a package manager, a setup script, or a stale checkout.
    pub(super) fn interrupted(&self, a: &Ax, out: &Out) -> Option<X> {
        let stage = timeout(out)?;
        let reason = format!("Private preflight timed out checking {stage}");
        let delay = host_retry_delay(self.attempt);
        let id = self.observed.job.id;
        let message = match self.defer(a, now().saturating_add(delay), &reason) {
            Ok(()) => format!("{reason}. Job {id} deferred for {} s", delay / 1000),
            Err(_) => {
                // A failed schedule leaves a fresh job immediately eligible.
                // Stop only this exact admission, preserving newer reservations.
                let why = format!("{reason}. Retry could not be recorded");
                if super::persist_worker_outcome_if(
                    a,
                    &self.observed,
                    &self.observed.job,
                    "drop",
                    &why,
                    |c| self.current(a, c, false),
                )
                .is_ok()
                {
                    format!("{why}. Job {id} stopped")
                } else {
                    format!("{reason}. Job {id} transition unconfirmed, preserving current state")
                }
            }
        };
        a.say("ci", &message, Some(id));
        // No second transition or cleanup from the outer dispatcher. A failed
        // CAS may be a cancellation, a changed admission or a different job.
        Some(X::Back(String::new()))
    }
}
