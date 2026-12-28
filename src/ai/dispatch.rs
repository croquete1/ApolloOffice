//! Bind both network checks and the cost transaction to one job observation.
use super::{owner_admission, Ask, Ax, R, X};
use crate::coordination::{self, Effect};
use crate::db::{Db, RetryObservation};
use rusqlite::{Connection, Error, Result};

pub(super) struct Authorization<'a> {
    app: &'a Ax,
    request: &'a Ask,
    observed: Option<Box<RetryObservation>>,
}

fn unavailable() -> X {
    X::Defer("Provider authorization or job changed".into())
}

impl<'a> Authorization<'a> {
    pub(super) fn observe(app: &'a Ax, request: &'a Ask) -> R<Self> {
        let observed = match (&request.grant, request.job) {
            (Some(_), Some(id)) => Some(Box::new(
                app.db.observe_retry(id).map_err(|_| unavailable())?,
            )),
            _ => None,
        };
        Ok(Self {
            app,
            request,
            observed,
        })
    }

    pub(super) fn task(&self, grant: &crate::repository::Grant) -> R<coordination::Task> {
        match &self.observed {
            Some(expected) => coordination::Task::job(grant, &expected.job)
                .map_err(|_| X::Defer("Unknown provider job origin".into())),
            None if self.request.job.is_none() => Ok(coordination::Task::new(
                grant,
                self.request.w,
                &self.request.p,
            )),
            None => Err(unavailable()),
        }
    }

    fn check_source(&self, c: &Connection) -> Result<()> {
        let Some(grant) = &self.request.grant else {
            return if self.app.coordinator.is_none() {
                Ok(())
            } else {
                Err(Error::InvalidQuery)
            };
        };
        if grant.private() != self.app.coordinator.is_some()
            || self
                .request
                .repo
                .as_ref()
                .is_some_and(|name| name != &grant.full)
        {
            return Err(Error::InvalidQuery);
        }
        let Some(expected) = &self.observed else {
            return (self.request.job.is_none() && grant.current_in(c, None)?)
                .then_some(())
                .ok_or(Error::InvalidQuery);
        };
        let job = &expected.job;
        if self.request.job != Some(job.id)
            || Db::observe_retry_on(c, job.id)? != **expected
            || crate::pipe::cancellation_requested_on(c, job.id)?
        {
            return Err(Error::InvalidQuery);
        }
        if grant.private() {
            if crate::codex_usage::unique_json(expected.version().0)
                .ok()
                .as_ref()
                != Some(&job.d)
                || (job.d.get("private_worker").is_some()
                    && !crate::sh::private::checkpoint(self.app, c, job, &job.d)?)
            {
                return Err(Error::InvalidQuery);
            }
            grant.check_source_in(c, job)?;
        } else if job.repo != grant.full || !grant.current_in(c, Some(job.id))? {
            return Err(Error::InvalidQuery);
        }
        Ok(())
    }

    pub(super) async fn verify(&self) -> R<()> {
        let Some(grant) = &self.request.grant else {
            return if self.app.coordinator.is_none() {
                Ok(())
            } else {
                Err(unavailable())
            };
        };
        let a = self.app;
        self.check_source(&a.db.0.lock().unwrap())
            .map_err(|_| unavailable())?;
        if let Some(expected) = &self.observed {
            crate::sh::private::verify_job(a, &expected.job).map_err(X::Defer)?;
            grant
                .verify_job(&a.db, &expected.job)
                .await
                .map_err(X::Defer)?;
        } else {
            grant.verify(&a.db, None).await.map_err(X::Defer)?;
        }
        self.check_source(&a.db.0.lock().unwrap())
            .map_err(|_| unavailable())?;
        owner_admission(a, self.request.job, self.request.repo.as_deref())
    }

    pub(super) fn check_in(&self, c: &Connection, effect: Option<&Effect>) -> Result<()> {
        if self.app.coordinator.is_some() != effect.is_some()
            || !coordination::dispatch_current_in(c, effect)
            || (effect.is_some() && self.app.drain.load(std::sync::atomic::Ordering::SeqCst))
        {
            return Err(Error::InvalidQuery);
        }
        self.check_source(c)
    }
}
