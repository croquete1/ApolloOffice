//! Bind local approvals to GitHub numeric identities. A matching name alone
//! cannot authorize an old checkout, pending job or remote side effect.
use crate::db::{Db, Job};
use crate::gh::{self, OwnedRepository};
use rusqlite::{
    params, Connection, Error, OptionalExtension, Result, Transaction, TransactionBehavior,
};
use serde_json::{json, Value};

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
pub(crate) struct Grant {
    pub full: String,
    pub owner_id: i64,
    pub repository_id: i64,
    generation: String,
}

fn snapshot(c: &Connection, repo: &str, job: Option<i64>) -> Result<Option<Grant>> {
    if !valid_name(repo) || gh::reserved_repository(repo) {
        return Ok(None);
    }
    c.query_row("select r.full,b.owner_id,b.repository_id,r.merge_activation
        from rp r join repository_bindings b on b.full=r.full
        where r.full=?1 and r.on_=1 and b.approved=1 and b.owner_id>0
          and b.repository_id>0 and b.repository_id<>?2
          and length(r.merge_activation)=32 and r.merge_activation not glob '*[^0-9a-f]*'
          and (select count(*) from rp where full=?1 collate nocase)=1
          and not exists(select 1 from repository_bindings where owner_id<>b.owner_id)
          and (?3 is null or exists(select 1 from repository_jobs a join jobs j on j.id=a.job
              where a.job=?3 and j.repo=r.full and a.owner_id=b.owner_id and a.repository_id=b.repository_id))",
        params![repo,gh::COORDINATION_REPOSITORY_ID,job], |r|Ok(Grant{
            full:r.get(0)?,owner_id:r.get(1)?,repository_id:r.get(2)?,generation:r.get(3)?
        })).optional()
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

impl Grant {
    pub(crate) async fn for_job(db: &Db, job: &Job) -> std::result::Result<Self, String> {
        let grant = Self::read(db, &job.repo, Some(job.id))?;
        grant.verify_job(db, job).await?;
        Ok(grant)
    }

    fn remote_issue(&self, row: &Value, number: i64) -> bool {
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

    pub(crate) fn pull_request(&self, row: &Value, number: i64) -> bool {
        number > 0
            && row["number"] == number
            && self.owner(&row["user"])
            && ["head", "base"].iter().all(|side| {
                let repo = &row[*side]["repo"];
                repo["id"] == self.repository_id
                    && self.owner(&repo["owner"])
                    && repo["full_name"]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(&self.full))
            })
    }

    pub(crate) async fn check_pr(&self, number: i64) -> std::result::Result<Value, String> {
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
        let grant = Self::authorized(db, repo, None).await?;
        let row = grant.check_pr(number).await?;
        if !grant.current(db, None) {
            return Err("Repository approval changed during PR validation".into());
        }
        Ok((grant, row))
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

    async fn check_issue(&self, number: i64) -> std::result::Result<Value, String> {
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
        self.verify(db, Some(job.id)).await?;
        if let Some(number) = job.pr.or_else(|| job.d["after"].as_i64()) {
            self.check_pr(number).await?;
        } else if job.kind == "fix" && job.num > 0 {
            self.check_issue(job.num).await?;
        } else if job.kind != "hunt"
            && !(job.kind == "fix" && job.num == 0 && (job.hunt() || job.valid_external_report()))
        {
            return Err("Unknown job origin".into());
        }
        if !self.current(db, Some(job.id)) {
            return Err("Job authorization changed during source validation".into());
        }
        Ok(())
    }

    pub(crate) async fn thread(&self, db: &Db, job: &Job) -> std::result::Result<Value, String> {
        if self.full != job.repo || !self.current(db, Some(job.id)) {
            return Err("Issue admission expired".into());
        }
        let row = self.check_issue(job.num).await?;
        let target = format!("repos/{}/issues/{}", self.full, job.num);
        let comments = crate::sh::apip_unique(&format!("{target}/comments?per_page=100")).await?;
        if row["comments"].as_u64() != Some(comments.len() as u64)
            || !self.current(db, Some(job.id))
        {
            return Err("Incomplete issue comment inventory or approval revoked".into());
        }
        let mut allowed = Vec::new();
        for item in comments {
            if !self.comment(&item, job.num, true)? {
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

    pub(crate) fn owner(&self, actor: &serde_json::Value) -> bool {
        actor["id"].as_i64() == Some(self.owner_id)
            && self.full.split_once('/').is_some_and(|(login, _)| {
                actor["login"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(login))
            })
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

    pub(crate) async fn verify(
        &self,
        db: &Db,
        job: Option<i64>,
    ) -> std::result::Result<OwnedRepository, String> {
        let id = gh::verify_owned_repository(&self.full).await?;
        if !self.matches(&id) || !self.current(db, job) {
            return Err("Repository identity or approval changed".into());
        }
        Ok(id)
    }
}
