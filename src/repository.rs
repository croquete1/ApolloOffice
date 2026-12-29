//! Bind local approvals to GitHub numeric identities. A matching name alone
//! cannot authorize an old checkout, pending job or remote side effect.
use crate::db::{Db, Job};
use crate::gh::{self, OwnedRepository};
use rusqlite::{
    params, Connection, Error, OptionalExtension, Result, Transaction, TransactionBehavior,
};
use serde_json::{json, Value};

pub(crate) mod detection;
pub(crate) mod registration;

pub(crate) fn valid_name(full: &str) -> bool {
    full.split_once('/').is_some_and(|(owner, name)| {
        (1..=39).contains(&owner.len())
            && (1..=100).contains(&name.len())
            && !matches!(name, "." | "..")
            && owner
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
    })
}

pub(crate) fn migrate(tx: &Transaction<'_>, version: i64) -> Result<()> {
    tx.execute_batch(
        "create table if not exists repository_bindings(
            full text primary key collate nocase,
            owner_id integer not null check(owner_id>0),
            repository_id integer not null unique check(repository_id>0),
            approved integer not null check(approved in (0,1))
         ) strict;
         create table if not exists repository_jobs(
            job integer primary key,
            owner_id integer not null check(owner_id>0),
            repository_id integer not null check(repository_id>0)
         ) strict;
         create table if not exists repository_replies(
            reply text primary key,
            full text not null,
            number integer not null check(number>0),
            author text not null,
            created integer not null,
            owner_id integer not null check(owner_id>0),
            repository_id integer not null check(repository_id>0)
         ) strict;
         create trigger if not exists reply_origin_recorded after insert on watcher_outbox begin
            insert into repository_replies(reply,full,number,author,created,owner_id,repository_id)
              select new.id,new.repo,new.num,new.author,new.created,b.owner_id,b.repository_id
              from repository_bindings b join rp r on r.full=b.full
              where r.full=new.repo and r.on_=1 and b.approved=1;
            select case when exists(
              select 1 from repository_bindings b join rp r on r.full=b.full
              where r.full=new.repo and r.on_=1 and b.approved=1
                and not exists(select 1 from repository_replies q where q.reply=new.id
                  and q.full=new.repo and q.number=new.num and q.author=new.author
                  and q.created=new.created and q.owner_id=b.owner_id and q.repository_id=b.repository_id))
              then raise(abort,'reply origin missing') end;
         end;
         create trigger if not exists reply_origin_removed after delete on watcher_outbox begin
            delete from repository_replies where reply=old.id;
            select case when exists(select 1 from repository_replies where reply=old.id)
              then raise(abort,'reply origin retained') end;
         end;
         create trigger if not exists repository_job_created after insert on jobs begin
            insert into repository_jobs(job,owner_id,repository_id)
              select new.id,b.owner_id,b.repository_id from repository_bindings b
              join rp r on r.full=b.full where r.full=new.repo and r.on_=1 and b.approved=1;
            select case when exists(
              select 1 from repository_bindings b join rp r on r.full=b.full
              where r.full=new.repo and r.on_=1 and b.approved=1
                and not exists(select 1 from repository_jobs a where a.job=new.id
                  and a.owner_id=b.owner_id and a.repository_id=b.repository_id))
              then raise(abort,'job approval receipt missing') end;
         end;
         create trigger if not exists repository_job_removed after delete on jobs begin
            delete from repository_jobs where job=old.id;
         end;
         create trigger if not exists repository_binding_revoked after update of full,on_ on rp
         when new.on_ is not 1 or old.full is not new.full begin
            update repository_bindings set approved=0 where full=old.full;
            select case when exists(select 1 from repository_bindings where full=old.full and approved<>0)
              then raise(abort,'repository revocation failed') end;
         end;
         create trigger if not exists repository_binding_removed after delete on rp begin
            update repository_bindings set approved=0 where full=old.full;
            select case when exists(select 1 from repository_bindings where full=old.full and approved<>0)
              then raise(abort,'repository revocation failed') end;
         end;"
    )?;
    // A reply created by an old binary has no immutable origin. Never
    // adopt it on reactivation or retry an uncertain delivery.
    if version < 20 {
        tx.execute_batch(
            "delete from repository_replies;
            update watcher_outbox set state='cancelled' where state='pending'",
        )?;
        if tx.query_row(
            "select exists(select 1 from repository_replies)
            or exists(select 1 from watcher_outbox where state='pending')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Error::InvalidQuery);
        }
    }
    const FIRST_BINDING_VERSION: i64 = 18;
    if version < FIRST_BINDING_VERSION {
        // Never reconstruct consent from a legacy on_ bit, config or job.
        tx.execute_batch(
            "delete from repository_jobs; delete from repository_bindings;
                          update rp set on_=0 where on_ is not 0;",
        )?;
        if tx.query_row(
            "select exists(select 1 from rp where on_ is not 0)
                    or exists(select 1 from repository_jobs)
                    or exists(select 1 from repository_bindings)",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Error::InvalidQuery);
        }
    }
    Ok(())
}

// The daemon runs this before recovering jobs or accepting requests. A
// database restored without its approvals remains usable for inspection.
pub(crate) fn secure_start(db: &Db) -> Result<()> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let names = {
        let mut s = tx.prepare("select full from rp where on_ is not 0")?;
        let rows = s.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>>>()?
    };
    for name in names {
        if snapshot(&tx, &name, None)?.is_some() {
            continue;
        }
        if tx.execute("update rp set on_=0 where full=?", [&name])? != 1
            || tx.query_row("select on_ from rp where full=?", [&name], |r| {
                r.get::<_, i64>(0)
            })? != 0
        {
            return Err(Error::InvalidQuery);
        }
    }
    // Older rp tables can still have DEFAULT 1. Only a separate, verified
    // activation may change the state of an existing row.
    tx.execute_batch("create temp trigger require_inactive_repository before insert on main.rp
        when new.on_ is not 0 begin select raise(abort,'repository must start paused'); end;
        create temp trigger require_repository_approval before update of on_ on main.rp
        when new.on_=1 and not exists(select 1 from repository_bindings where full=new.full and approved=1)
        begin select raise(abort,'repository approval required'); end;")?;
    tx.commit()
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Profile {
    Standard,
    Private(String),
    Observation,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Grant {
    pub full: String,
    pub owner_id: i64,
    pub repository_id: i64,
    generation: String,
    profile: Profile,
}

pub(crate) fn snapshot(c: &Connection, repo: &str, job: Option<i64>) -> Result<Option<Grant>> {
    if !valid_name(repo) || gh::reserved_repository(repo) {
        return Ok(None);
    }
    c.query_row("select r.full,b.owner_id,b.repository_id,r.merge_activation,
            (select instance from private_installation where slot=1)
        from rp r join repository_bindings b on b.full=r.full
        where r.full=?1 and r.on_=1 and b.approved=1 and b.owner_id>0
          and b.repository_id>0 and b.repository_id<>?2
          and ((b.owner_id=?4 and exists(select 1 from private_installation where slot=1))
            or (not exists(select 1 from private_installation)
              and not exists(select 1 from coordination_state)
              and not exists(select 1 from coordination_completed)))
          and length(r.merge_activation)=32 and r.merge_activation not glob '*[^0-9a-f]*'
          and (select count(*) from rp where full=?1 collate nocase)=1
          and not exists(select 1 from repository_bindings where owner_id<>b.owner_id)
          and (?3 is null or exists(select 1 from repository_jobs a join jobs j on j.id=a.job
              where a.job=?3 and j.repo=r.full and a.owner_id=b.owner_id and a.repository_id=b.repository_id))",
        params![repo,gh::COORDINATION_REPOSITORY_ID,job,crate::coordination::OWNER], |r|{
            let profile = match r.get::<_,Option<String>>(4)? {
                None => Profile::Standard,
                Some(id) if registration::allowed_name(repo) && crate::coordination::identifier(&id,32) => Profile::Private(id),
                Some(_) => return Err(Error::InvalidQuery),
            };
            Ok(Grant{
                full:r.get(0)?,owner_id:r.get(1)?,repository_id:r.get(2)?,generation:r.get(3)?,profile,
            })
        }).optional()
}

/// Read-only queue diagnostics. The scheduler must still obtain its own live
/// grant before admission. Never reuse a receipt for another job in the repo.
pub(crate) fn queue_approvals(db: &Db, jobs: &[(i64, &str)]) -> Result<Vec<bool>> {
    use std::collections::{btree_map::Entry, BTreeMap};

    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    let ids = json!(jobs.iter().map(|&(id, _)| id).collect::<Vec<_>>()).to_string();
    let mut approvals = Vec::with_capacity(jobs.len());
    let mut connection = db.0.lock().unwrap();
    let tx = connection.transaction()?;
    {
        // Read grants and receipts in the same SQLite snapshot, including
        // pinned submissions and rows beyond the visible page.
        let mut grants = BTreeMap::new();
        let mut statement = tx.prepare_cached(
            "select j.id,j.repo,a.owner_id,a.repository_id from json_each(?1) ids
             join jobs j on j.id=ids.value left join repository_jobs a on a.job=j.id
             order by ids.key",
        )?;
        let mut rows = statement.query([ids])?;
        for &(id, repo) in jobs {
            let row = rows.next()?.ok_or(Error::InvalidQuery)?;
            if row.get::<_, i64>(0)? != id || row.get::<_, String>(1)? != repo {
                return Err(Error::InvalidQuery);
            }
            let grant = match grants.entry(repo) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(snapshot(&tx, repo, None)?),
            };
            let owner = row.get::<_, Option<i64>>(2)?;
            let repository = row.get::<_, Option<i64>>(3)?;
            approvals.push(grant.as_ref().is_some_and(|g| {
                g.full == repo && owner == Some(g.owner_id) && repository == Some(g.repository_id)
            }));
        }
        if rows.next()?.is_some() {
            return Err(Error::InvalidQuery);
        }
    }
    tx.commit()?;
    Ok(approvals)
}

pub(crate) struct Activation {
    pub observed: String,
    pub remote: OwnedRepository,
}

pub(crate) fn observe(c: &Connection, repo: &str) -> Result<String> {
    c.query_row(
        "select merge_activation from rp where full=? and length(merge_activation)=32
        and merge_activation not glob '*[^0-9a-f]*'",
        [repo],
        |r| r.get(0),
    )
}

pub(crate) async fn activation(db: &Db, repo: &str) -> std::result::Result<Activation, String> {
    let observed = observe(&db.0.lock().unwrap(), repo).map_err(|_| "Repository unavailable")?;
    let remote = gh::verify_owned_repository(repo).await?;
    Ok(Activation { observed, remote })
}

impl Activation {
    pub(crate) fn save(&self, tx: &Transaction<'_>, repo: &str) -> Result<()> {
        let id = &self.remote;
        if !repo.eq_ignore_ascii_case(&id.full)
            || !valid_name(repo)
            || gh::reserved_repository(repo)
            || id.repository_id == gh::COORDINATION_REPOSITORY_ID
            || observe(tx, repo)? != self.observed
        {
            return Err(Error::InvalidQuery);
        }
        // Keep the original identity even across deletion and re-add. Never
        // move historical jobs or effects to a new repository of the same name.
        if tx.execute(
            "insert into repository_bindings(full,owner_id,repository_id,approved)
            values(?1,?2,?3,1) on conflict(full) do update set approved=1
            where owner_id=?2 and repository_id=?3",
            params![repo, id.owner_id, id.repository_id],
        )? != 1
        {
            return Err(Error::InvalidQuery);
        }
        Ok(())
    }

    pub(crate) fn confirm(&self, tx: &Transaction<'_>, repo: &str) -> Result<()> {
        if !snapshot(tx, repo, None)?.is_some_and(|g| g.matches(&self.remote)) {
            return Err(Error::InvalidQuery);
        }
        Ok(())
    }
}

struct Source<'a> {
    full: &'a str,
    owner_id: i64,
    repository_id: i64,
}

impl Source<'_> {
    fn repository(&self, repo: &Value) -> bool {
        repo["id"] == self.repository_id
            && self.owner(&repo["owner"])
            && repo["full_name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(self.full))
    }

    fn pull_request(&self, row: &Value, number: i64) -> bool {
        number > 0
            && row["number"] == number
            && self.owner(&row["user"])
            && ["head", "base"]
                .iter()
                .all(|side| self.repository(&row[*side]["repo"]))
    }

    fn owner(&self, actor: &serde_json::Value) -> bool {
        actor["id"].as_i64() == Some(self.owner_id)
            && self.full.split_once('/').is_some_and(|(login, _)| {
                actor["login"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(login))
            })
    }
}

// Reconciliation only. A retired repository can still provide positive proof
// of an earlier operation, but this predicate cannot grant new authority.
pub(crate) fn recorded_pull(
    db: &Db,
    repo: &str,
    n: i64,
    row: &Value,
) -> std::result::Result<(), String> {
    if !valid_name(repo) || gh::reserved_repository(repo) {
        return Err("Invalid reconciliation target".into());
    }
    let accepted =
        db.0.lock()
            .unwrap()
            .query_row(
                "select owner_id,repository_id from repository_bindings where full=?
        and owner_id>0 and repository_id>0 and repository_id<>?",
                params![repo, gh::COORDINATION_REPOSITORY_ID],
                |r| {
                    Ok(Source {
                        full: repo,
                        owner_id: r.get(0)?,
                        repository_id: r.get(1)?,
                    }
                    .pull_request(row, n))
                },
            )
            .optional()
            .map_err(|_| "Reconciliation binding unavailable")?;
    if accepted == Some(true) {
        Ok(())
    } else {
        Err("Unconfirmed PR identity for reconciliation".into())
    }
}

impl Grant {
    // Supplied only to reconciliation of an already recorded shared intent.
    // The empty generation can never match an active grant.
    pub(crate) fn for_receipt(db: &Db, full: &str) -> Result<Self> {
        Self::for_receipt_in(&db.0.lock().unwrap(), full)
    }

    fn for_receipt_in(c: &Connection, full: &str) -> Result<Self> {
        if !registration::allowed_name(full) {
            return Err(Error::InvalidQuery);
        }
        c.query_row(
            "select owner_id,repository_id from repository_bindings where full=?
            and owner_id=? and repository_id>0 and repository_id<>?",
            params![
                full,
                crate::coordination::OWNER,
                gh::COORDINATION_REPOSITORY_ID
            ],
            |r| {
                Ok(Self {
                    full: full.into(),
                    owner_id: r.get(0)?,
                    repository_id: r.get(1)?,
                    generation: String::new(),
                    profile: Profile::Observation,
                })
            },
        )
    }

    pub(crate) fn receipt_bound(&self, c: &Connection, instance: &str) -> bool {
        let local = match &self.profile {
            Profile::Private(id) => id == instance,
            Profile::Observation => true,
            Profile::Standard => false,
        };
        local
            && Self::for_receipt_in(c, &self.full).is_ok_and(|observed| {
                self.owner_id == observed.owner_id && self.repository_id == observed.repository_id
            })
    }

    pub(crate) fn private(&self) -> bool {
        self.profile != Profile::Standard
    }

    pub(crate) fn generation(&self) -> &str {
        &self.generation
    }

    pub(crate) fn evidence(&self) -> Value {
        json!({"owner":self.owner_id,"repository":self.repository_id,"activation":self.generation})
    }

    pub(crate) fn private_checkpoint(c: &Connection, job: &Job, next: &Value) -> Result<bool> {
        let Some(grant) = snapshot(c, &job.repo, Some(job.id))? else {
            return Ok(false);
        };
        Ok(grant.private()
            && next["private_grant"] == grant.evidence()
            && serde_json::from_value::<crate::origin::Snapshot>(next["private_source"].clone())
                .is_ok())
    }

    pub(crate) async fn for_job(db: &Db, job: &Job) -> std::result::Result<Self, String> {
        let grant = Self::read(db, &job.repo, Some(job.id))?;
        grant.verify_job(db, job).await?;
        Ok(grant)
    }

    // A rerun or a new default-branch tip may supersede an Actions failure
    // after dispatch. Only reconcile its recorded effect. Every new send,
    // including the creation of a PR after a push, still needs for_job.
    pub(crate) async fn for_recovery(db: &Db, job: &Job) -> std::result::Result<Self, String> {
        let grant = Self::read(db, &job.repo, Some(job.id))?;
        grant.verify_origin(db, job, true).await?;
        Ok(grant)
    }

    pub(crate) fn remote_issue(&self, row: &Value, number: i64) -> bool {
        number > 0
            && row["number"] == number
            && row.get("pull_request").is_none()
            && self.owner(&row["user"])
            && row["repository_url"].as_str().is_some_and(|url| {
                url.eq_ignore_ascii_case(&format!("https://api.github.com/repos/{}", self.full))
            })
            && row["html_url"].as_str().is_some_and(|url| {
                url.eq_ignore_ascii_case(&format!(
                    "https://github.com/{}/issues/{number}",
                    self.full
                ))
            })
    }

    pub(crate) fn issue_inventory(
        &self,
        rows: Vec<Value>,
        incremental: bool,
    ) -> std::result::Result<Vec<Value>, String> {
        let mut numbers = std::collections::BTreeSet::new();
        let mut allowed = Vec::new();
        for row in rows {
            let n = row["number"]
                .as_i64()
                .filter(|n| *n > 0)
                .ok_or("Invalid issue number")?;
            if !numbers.insert(n) {
                return Err("Duplicate issue number in GitHub inventory".into());
            }
            if let Some(marker) = row.get("pull_request") {
                if !marker.is_object() {
                    return Err("Invalid issue inventory PR marker".into());
                }
                continue;
            }
            if self.remote_issue(&row, n) {
                allowed.push(row);
            } else if incremental || self.owner(&row["user"]) {
                // A delta could have invalidated a previously indexed issue.
                // Require a fresh full inventory instead of moving the cursor.
                return Err("Issue origin requires full reconciliation".into());
            }
        }
        Ok(allowed)
    }

    fn identity(&self) -> Source<'_> {
        Source {
            full: &self.full,
            owner_id: self.owner_id,
            repository_id: self.repository_id,
        }
    }

    pub(crate) fn pull_request(&self, row: &Value, number: i64) -> bool {
        self.identity().pull_request(row, number)
    }

    pub(crate) fn owner(&self, actor: &Value) -> bool {
        self.identity().owner(actor)
    }

    pub(crate) fn repository(&self, repo: &Value) -> bool {
        self.identity().repository(repo)
    }

    // Inventories used for duplicate detection cannot silently drop a row.
    // Validate the entire page set before inspecting titles, bodies or files.
    pub(crate) fn pull_inventory(
        &self,
        rows: Vec<Value>,
    ) -> std::result::Result<Vec<Value>, String> {
        if rows.iter().all(|row| {
            row["number"]
                .as_i64()
                .is_some_and(|n| self.pull_request(row, n))
        }) {
            Ok(rows)
        } else {
            Err("PR inventory contains an unapproved author or origin".into())
        }
    }

    pub(crate) async fn analysis_inventory(
        &self,
        db: &Db,
        rows: Vec<Value>,
    ) -> std::result::Result<Vec<Value>, String> {
        let rows = self.pull_inventory(rows)?;
        if self.private() {
            let mut numbers = std::collections::BTreeSet::new();
            for row in &rows {
                let n = row["number"].as_i64().ok_or("Missing PR number")?;
                if !numbers.insert(n)
                    || row["state"] != "open"
                    || !crate::origin::same_target(row, &self.check_pr(db, n).await?)
                {
                    return Err("Private PR changed or unverified during inventory".into());
                }
            }
        }
        if !self.current(db, None) {
            return Err("Approval revoked during inventory".into());
        }
        Ok(rows)
    }

    pub(crate) fn timeline(&self, rows: Vec<Value>) -> std::result::Result<Vec<Value>, String> {
        for event in &rows {
            if event["event"] == "cross-referenced" {
                let issue = &event["source"]["issue"];
                if issue.get("pull_request").is_some()
                    && (!self.repository(&issue["repository"]) || !self.owner(&issue["user"]))
                {
                    return Err("PR reference has an unapproved origin".into());
                }
            }
        }
        Ok(rows)
    }

    pub(crate) async fn check_pr(
        &self,
        db: &Db,
        number: i64,
    ) -> std::result::Result<Value, String> {
        if self.private() {
            return crate::origin::verified(db, self, None, Some(number))
                .await?
                .pull
                .ok_or_else(|| "Missing verified PR".into());
        }
        self.observe_pr(number).await
    }

    // Only the recorded remote receipt can be reconciled after a head or
    // grant changes. An observation alone never authorizes fresh work.
    pub(crate) async fn observe_pr(&self, number: i64) -> std::result::Result<Value, String> {
        if number <= 0 {
            return Err("Invalid PR number".into());
        }
        let row =
            crate::sh::ghj(&["api", &format!("repos/{}/pulls/{number}", self.full)], 60).await?;
        if !self.pull_request(&row, number) {
            return Err("PR author or source is not the approved repository owner".into());
        }
        Ok(row)
    }

    pub(crate) async fn tracked_pr(
        db: &Db,
        repo: &str,
        number: i64,
    ) -> std::result::Result<(Self, Value), String> {
        let grant = Self::read(db, repo, None)?;
        let row = grant.verify_tracked_pr(db, number).await?;
        Ok((grant, row))
    }

    pub(crate) async fn verify_tracked_pr(
        &self,
        db: &Db,
        number: i64,
    ) -> std::result::Result<Value, String> {
        self.verify(db, None).await?;
        let row = self.check_pr(db, number).await?;
        if !self.current(db, None) {
            return Err("Repository approval changed during PR validation".into());
        }
        Ok(row)
    }

    pub(crate) fn same_pr(&self, rest: &Value, view: &Value) -> bool {
        let Some(number) = view["number"].as_i64() else {
            return false;
        };
        self.pull_request(rest, number)
            && [("head", "headRefOid"), ("base", "baseRefOid")]
                .iter()
                .all(|(side, key)| {
                    view.get(*key).is_none_or(|value| {
                        value.as_str().is_some_and(crate::db::valid_git_sha)
                            && rest[*side]["sha"] == *value
                    })
                })
            && view.get("headRepositoryOwner").is_none_or(|owner| {
                let Some(login) = owner["login"].as_str() else {
                    return false;
                };
                let Some(name) = view["headRepository"]["name"].as_str() else {
                    return false;
                };
                self.full.eq_ignore_ascii_case(&format!("{login}/{name}"))
            })
    }

    pub(crate) fn comment(
        &self,
        row: &Value,
        number: i64,
        issue: bool,
    ) -> std::result::Result<bool, String> {
        if !self.owner(&row["user"]) {
            return Ok(false);
        }
        let (key, kind) = if issue {
            ("issue_url", "issues")
        } else {
            ("pull_request_url", "pulls")
        };
        if number <= 0
            || !row[key].as_str().is_some_and(|url| {
                url.eq_ignore_ascii_case(&format!(
                    "https://api.github.com/repos/{}/{kind}/{number}",
                    self.full
                ))
            })
            || !row["id"].as_i64().is_some_and(|id| id > 0)
        {
            return Err("Invalid GitHub comment identity".into());
        }
        // The authorized user and the publisher are the same account. Do
        // not feed the Watcher's own generated response back into review.
        match row["body"].as_str() {
            Some(body) => Ok(!body.contains("<!-- apollo-office-reply:")),
            None if !issue && row["body"].is_null() && row["state"].is_string() => Ok(true),
            None => Err("Invalid GitHub comment body".into()),
        }
    }

    async fn check_issue(&self, db: &Db, job: &Job) -> std::result::Result<Value, String> {
        let number = job.num;
        if self.private() {
            return crate::origin::issue(db, self, job.id, number).await;
        }
        let row = crate::sh::ghj(
            &["api", &format!("repos/{}/issues/{number}", self.full)],
            60,
        )
        .await?;
        if !self.remote_issue(&row, number) {
            return Err("Issue origin not authorized".into());
        }
        Ok(row)
    }

    pub(crate) async fn verify_job(&self, db: &Db, job: &Job) -> std::result::Result<(), String> {
        self.source(db, job).await.map(|_| ())
    }

    pub(crate) async fn source(
        &self,
        db: &Db,
        job: &Job,
    ) -> std::result::Result<Option<crate::origin::Snapshot>, String> {
        self.verify_origin(db, job, false).await
    }

    async fn verify_origin(
        &self,
        db: &Db,
        job: &Job,
        recovery: bool,
    ) -> std::result::Result<Option<crate::origin::Snapshot>, String> {
        if self.full != job.repo
            || job.id <= 0
            || job.num < 0
            || (matches!(job.kind.as_str(), "review" | "rebase" | "mergecheck")
                && job.d.get("head").is_some()
                && !job.d["head"]
                    .as_str()
                    .is_some_and(|head| head.eq_ignore_ascii_case(&self.full)))
        {
            return Err("Invalid job origin".into());
        }
        if !self.current(db, Some(job.id)) || (!recovery && !self.source_current(job)) {
            return Err("Missing or stale job approval".into());
        }
        if !recovery {
            crate::db::followup::check(db, self, job)
                .map_err(|_| "Private follow-up evidence unavailable or changed".to_owned())?;
        }
        let number = job.pr.or_else(|| job.d["after"].as_i64());
        let issue = job.kind == "fix" && job.num > 0;
        // Every private source, issue and recovery PR read starts with the
        // same two identity calls on its own credential. Standalone recovery
        // of a recorded report has no such read.
        if !self.private() || (recovery && number.is_none() && !issue) {
            self.verify(db, Some(job.id)).await?;
        }
        if recovery {
            crate::actions::recorded_job(db, self, job)?;
        } else {
            crate::pipe::findings::verify(db, self, job)?;
            crate::actions::verify_job(db, self, job).await?;
        }
        let source = if self.private() && !recovery {
            let verified = crate::origin::verified(db, self, Some(job.id), number).await?;
            Some(crate::pipe::source::validate(job, verified)?)
        } else {
            None
        };
        if let Some(number) = number {
            if !self.private() {
                self.observe_pr(number).await?;
            } else if recovery {
                crate::origin::recovery_pr(db, self, job.id, number).await?;
            } else if issue && !job.own() {
                self.check_issue(db, job).await?;
            }
        } else if issue {
            self.check_issue(db, job).await?;
        } else if job.kind != "hunt"
            && !(job.kind == "fix" && job.num == 0 && (job.hunt() || job.valid_external_report()))
        {
            return Err("Unknown job origin".into());
        }
        if !self.current(db, Some(job.id)) {
            return Err("Job authorization changed during source validation".into());
        }
        Ok(source)
    }

    pub(crate) fn check_source_in(&self, c: &Connection, job: &Job) -> Result<()> {
        if self.full != job.repo || !self.current_in(c, Some(job.id))? || !self.source_current(job)
        {
            return Err(Error::InvalidQuery);
        }
        crate::db::followup::check_in(c, self, job)?;
        crate::pipe::findings::check_in(c, self, job)?;
        crate::actions::check_in(c, self, job)
    }

    pub(crate) fn source_current(&self, job: &Job) -> bool {
        match (job.d.get("private_grant"), job.d.get("private_source")) {
            (None, None) => true,
            (Some(proof), Some(source)) => {
                self.private() && proof == &self.evidence() && source.is_object()
            }
            _ => false,
        }
    }

    pub(crate) async fn thread(&self, db: &Db, job: &Job) -> std::result::Result<Value, String> {
        if self.full != job.repo || !self.current(db, Some(job.id)) {
            return Err("Issue admission expired".into());
        }
        let (row, comments) = if self.private() {
            crate::origin::thread(db, self, job.id, job.num).await?
        } else {
            let row = self.check_issue(db, job).await?;
            let target = format!("repos/{}/issues/{}", self.full, job.num);
            let items = crate::sh::apip_unique(&format!("{target}/comments?per_page=100")).await?;
            if row["comments"].as_u64() != Some(items.len() as u64) {
                return Err("Incomplete issue comment inventory".into());
            }
            (row, items)
        };
        if !self.current(db, Some(job.id)) {
            return Err("Incomplete issue comment inventory or approval revoked".into());
        }
        let mut allowed = Vec::new();
        for item in comments {
            if !self.private() && !self.comment(&item, job.num, true)? {
                continue;
            }
            allowed.push(
                json!({"author":item["user"],"body":item["body"],"createdAt":item["created_at"],
                "authorAssociation":item["author_association"]}),
            );
        }
        let state = match row["state"].as_str() {
            Some("open") => "OPEN",
            Some("closed") => "CLOSED",
            _ => return Err("Issue state unavailable".into()),
        };
        Ok(
            json!({"state":state,"title":row["title"],"body":row["body"],"author":row["user"],
            "labels":row["labels"],"assignees":row["assignees"],"comments":allowed}),
        )
    }

    pub(crate) fn issue(&self, row: &serde_json::Value) -> bool {
        self.owner(&row["author"])
            && row["number"].as_i64().is_some_and(|number| {
                number > 0
                    && row["url"].as_str().is_some_and(|url| {
                        url.eq_ignore_ascii_case(&format!(
                            "https://github.com/{}/issues/{number}",
                            self.full
                        ))
                    })
            })
    }

    pub(crate) async fn authorized(
        db: &Db,
        repo: &str,
        job: Option<i64>,
    ) -> std::result::Result<Self, String> {
        let grant = Self::read(db, repo, job)?;
        grant.verify(db, job).await?;
        Ok(grant)
    }

    pub(crate) fn read(db: &Db, repo: &str, job: Option<i64>) -> std::result::Result<Self, String> {
        snapshot(&db.0.lock().unwrap(), repo, job)
            .map_err(|_| "Repository approval unavailable")?
            .ok_or_else(|| "Repository or job requires individual approval".into())
    }

    pub(crate) fn matches(&self, id: &OwnedRepository) -> bool {
        self.full.eq_ignore_ascii_case(&id.full)
            && self.owner_id == id.owner_id
            && self.repository_id == id.repository_id
    }

    pub(crate) fn current(&self, db: &Db, job: Option<i64>) -> bool {
        Self::read(db, &self.full, job).as_ref() == Ok(self)
    }

    pub(crate) fn current_in(&self, c: &Connection, job: Option<i64>) -> Result<bool> {
        Ok(snapshot(c, &self.full, job)?.as_ref() == Some(self))
    }

    pub(crate) async fn verify(
        &self,
        db: &Db,
        job: Option<i64>,
    ) -> std::result::Result<OwnedRepository, String> {
        if self.private() {
            return crate::origin::verified_identity(db, self, job).await;
        }
        let id = gh::verify_owned_repository(&self.full).await?;
        if !self.matches(&id) || !self.current(db, job) {
            return Err("Repository identity or approval changed".into());
        }
        Ok(id)
    }
}

// An uncertain POST may be confirmed after revocation, but the numeric
// identity recorded at enqueue time must never authorize another POST.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReplyOrigin {
    owner_id: i64,
    repository_id: i64,
}

impl From<&Grant> for ReplyOrigin {
    fn from(grant: &Grant) -> Self {
        Self {
            owner_id: grant.owner_id,
            repository_id: grant.repository_id,
        }
    }
}

impl ReplyOrigin {
    pub(crate) fn load(c: &Connection, row: &Value) -> Result<Option<Self>> {
        let (Some(id), Some(repo), Some(number), Some(author), Some(created)) = (
            row["id"].as_str(),
            row["repo"].as_str(),
            row["num"].as_i64(),
            row["author"].as_str(),
            row["created"].as_i64(),
        ) else {
            return Err(Error::InvalidQuery);
        };
        if id.is_empty()
            || !valid_name(repo)
            || gh::reserved_repository(repo)
            || number <= 0
            || author.is_empty()
            || created <= 0
        {
            return Err(Error::InvalidQuery);
        }
        c.query_row("select r.owner_id,r.repository_id from repository_replies r
         join repository_bindings b on b.full=r.full and b.owner_id=r.owner_id and b.repository_id=r.repository_id
         where r.reply=? and r.full=? and r.number=? and r.author=? and r.created=?
           and r.owner_id>0 and r.repository_id>0 and r.repository_id<>?",
         params![id,repo,number,author,created,gh::COORDINATION_REPOSITORY_ID],
         |x|Ok(Self{ owner_id:x.get(0)?,repository_id:x.get(1)? })).optional()
    }

    pub(crate) fn confirmed(
        &self,
        remote: &OwnedRepository,
        pending: &Value,
        rows: &[Value],
    ) -> bool {
        let (Some(repo), Some(number), Some(body), Some(author)) = (
            pending["repo"].as_str(),
            pending["num"].as_i64(),
            pending["body"].as_str(),
            pending["author"].as_str(),
        ) else {
            return false;
        };
        if pending["state"] != "uncertain"
            || number <= 0
            || body.is_empty()
            || !repo.eq_ignore_ascii_case(&remote.full)
            || self.repository_id != remote.repository_id
            || self.owner_id != remote.owner_id
            || !repo
                .split_once('/')
                .is_some_and(|(login, _)| login.eq_ignore_ascii_case(author))
        {
            return false;
        }
        let url = format!("https://api.github.com/repos/{repo}/issues/{number}");
        rows.iter()
            .filter(|row| {
                row["id"].as_i64().is_some_and(|id| id > 0)
                    && row["user"]["id"] == self.owner_id
                    && row["user"]["login"].as_str() == Some(author)
                    && row["issue_url"]
                        .as_str()
                        .is_some_and(|value| value.eq_ignore_ascii_case(&url))
                    && row["body"].as_str() == Some(body)
            })
            .take(2)
            .count()
            == 1
    }

    pub(crate) async fn reconcile(
        a: &crate::app::Ax,
        row: &Value,
        created: Option<&crate::origin::publication::Created>,
    ) -> std::result::Result<Option<Self>, String> {
        let db = &a.db;
        let origin = Self::load(&db.0.lock().unwrap(), row)
            .map_err(|_| "Invalid reply snapshot")?
            .ok_or("Reply origin unavailable")?;
        let repo = row["repo"].as_str().ok_or("Reply repository missing")?;
        let number = row["num"].as_i64().ok_or("Reply number missing")?;
        if row["state"] != "uncertain" {
            return Err("Only uncertain replies may be reconciled".into());
        }
        let pending =
            |c: &Connection| Db::watcher_receipt_matches(c, row, "uncertain", Some(&origin));
        if a.coordinator.is_some() {
            let grant = Grant::for_receipt(db, repo).map_err(|_| "Reply binding unavailable")?;
            if origin != Self::from(&grant) {
                return Err("Reply binding changed".into());
            }
            let operation = crate::coordination::Operation::reply(&grant, row)?;
            let receipt = operation.receipt(a, &pending)?;
            let evidence =
                crate::origin::observe(&receipt, number, crate::origin::Target::Comments).await?;
            if !origin.confirmed(&evidence.repository, row, &evidence.comments)
                || created.is_some_and(|proof| {
                    !evidence
                        .comments
                        .iter()
                        .any(|observed| proof.matches(observed) && observed["body"] == row["body"])
                })
            {
                return Ok(None);
            }
            receipt.observed().await?;
            return Ok(Some(origin));
        }
        if created.is_some() {
            return Err("Missing private comment coordination".into());
        }
        {
            let c = db.0.lock().unwrap();
            if !crate::coordination::dispatch_current_in(&c, None)
                || !matches!(pending(&c), Ok(true))
            {
                return Err("Reply snapshot unavailable".into());
            }
        }
        let remote = gh::verify_owned_repository(repo).await?;
        if origin.owner_id != remote.owner_id || origin.repository_id != remote.repository_id {
            return Err("Reply target changed".into());
        }
        let rows = crate::sh::apip_unique(&format!(
            "repos/{repo}/issues/{number}/comments?per_page=100"
        ))
        .await?;
        Ok(origin.confirmed(&remote, row, &rows).then_some(origin))
    }
}
