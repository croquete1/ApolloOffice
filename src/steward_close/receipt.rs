//! Write-ahead proof for a PR closure. Once an attempt exists neither a
//! timeout nor a restart can authorize a second PATCH or comment.
use crate::coordination::Dispatch;
use crate::db::Db;
use crate::repository::{recorded_pull, Grant};
use rusqlite::{params, Connection, Error, OptionalExtension, Result, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Closure {
    pub repo: String,
    pub number: i64,
    pub owner_id: i64,
    pub repository_id: i64,
    pub epoch: String,
    pub head: String,
    pub base: String,
    pub issue: i64,
    pub replacement: i64,
    pub updated: String,
    pub comment: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<crate::origin::closure::Identity>,
}

pub(super) fn epoch(db: &Db, repo: &str) -> Result<String> {
    db.0.lock().unwrap().query_row(
        "select steward_activation from rp where full=? and on_=1 and steward_close=1
           and length(steward_activation)=32 and steward_activation not glob '*[^0-9a-f]*'",
        [repo],
        |r| r.get(0),
    )
}

impl Closure {
    pub(super) fn operation(
        &self,
        grant: &Grant,
        comment: bool,
    ) -> std::result::Result<crate::coordination::Operation, String> {
        if self.repo != grant.full
            || self.owner_id != grant.owner_id
            || self.repository_id != grant.repository_id
        {
            return Err("Closure binding changed".into());
        }
        let stage = if comment { "closure-comment" } else { "close" };
        let payload = self.payload().map_err(|_| "Invalid closure operation")?;
        crate::coordination::Operation::pull(grant, self.number, &[stage, &payload])
    }

    fn payload(&self) -> Result<String> {
        if !crate::repository::valid_name(&self.repo)
            || self.number <= 0
            || self.issue <= 0
            || self.replacement <= 0
            || self.replacement == self.number
            || self.owner_id <= 0
            || self.target.as_ref().is_some_and(|target| !target.valid())
            || self.repository_id <= 0
            || !crate::db::valid_git_sha(&self.head)
            || self.base.is_empty()
            || self.base.len() > 255
            || self.base.chars().any(char::is_control)
            || self.epoch.len() != 32
            || !self.epoch.bytes().all(|b| b.is_ascii_hexdigit())
            || crate::clock::remote_time(&self.updated).is_err()
            || self.comment.is_empty()
            || self.comment.len() > 2048
        {
            return Err(Error::InvalidQuery);
        }
        serde_json::to_string(self).map_err(|_| Error::InvalidQuery)
    }

    fn exact(&self, c: &Connection, state: &str, at: &str) -> Result<bool> {
        c.query_row(
            "select exists(select 1 from steward_closures
                where repo=? and num=? and payload=? and state=? and remote_at=?)",
            params![self.repo, self.number, self.payload()?, state, at],
            |r| r.get(0),
        )
    }

    fn allowed(&self, c: &Connection, grant: &Grant) -> Result<bool> {
        if self.repo != grant.full
            || self.owner_id != grant.owner_id
            || self.repository_id != grant.repository_id
            || !grant.current_in(c, None)?
        {
            return Ok(false);
        }
        c.query_row("select exists(select 1 from rp where full=?1 and steward_close=1 and steward_activation=?2
             and not exists(select 1 from jobs where repo=?1 and pr=?3 and st not in ('done','drop'))
             and not exists(select 1 from watcher_retry where repo=?1 and num=?3 and analysis_ticket is not null)
             and not exists(select 1 from watcher_outbox where repo=?1 and num=?3 and state in ('pending','uncertain')))",
             params![self.repo,self.epoch,self.number],|r|r.get(0))
    }

    fn tracked(&self, c: &Connection, state: &str, at: &str) -> Result<bool> {
        c.query_row(
            "select exists(select 1 from prs where repo=? and num=? and st=? and upd=?
              and case when json_valid(d) then json_extract(d,'$.watcher_head') end=?)",
            params![self.repo, self.number, state, at, self.head],
            |r| r.get(0),
        )
    }

    pub(super) fn reserve(&self, dispatch: Dispatch<'_>, grant: &Grant) -> Result<bool> {
        let mut c = dispatch.db.0.lock().unwrap();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = || dispatch.current_in(&tx, &self.repo, |g| self.operation(g, false));
        if !current()
            || !self.allowed(&tx, grant)?
            || !self.tracked(&tx, "open", &self.updated)?
            || Db::pr_operation_blocks_job(&tx, &self.repo, self.number)?
            || tx.query_row(
                "select exists(select 1 from steward_closures where repo=? and state='uncertain')",
                [&self.repo],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(false);
        }
        if tx.execute(
            "insert into steward_closures(repo,num,payload,state,remote_at)
           values(?,?,?,'uncertain','')",
            params![self.repo, self.number, self.payload()?],
        )? != 1
            || !current()
            || !self.reserved_in(&tx, grant)?
        {
            return Err(Error::InvalidQuery);
        }
        tx.commit()?;
        Ok(true)
    }

    pub(super) fn reserved_in(&self, c: &rusqlite::Transaction<'_>, grant: &Grant) -> Result<bool> {
        Ok(self.exact(c, "uncertain", "")?
            && self.allowed(c, grant)?
            && self.tracked(c, "open", &self.updated)?
            && !Db::merge_or_update_pending(c, &self.repo, self.number)?)
    }

    pub(super) fn confirmed(&self, row: &Value) -> bool {
        row["number"] == self.number
            && self
                .target
                .as_ref()
                .is_none_or(|target| target.confirms_closure(row, &self.updated))
            && row["head"]["sha"] == self.head
            && row["base"]["ref"] == self.base
            && row["state"] == "closed"
            && row.get("merged_at").is_some_and(Value::is_null)
            && row["merged"] == false
            && row["user"]["id"] == self.owner_id
            && row["base"]["repo"]["id"] == self.repository_id
            && row["head"]["repo"]["id"] == self.repository_id
            && row["updated_at"].as_str().is_some_and(|at| {
                matches!(
                    (crate::clock::remote_time(at),crate::clock::remote_time(&self.updated)),
                    (Ok(current),Ok(original)) if current>=original
                )
            })
    }

    // Only the original caller may publish the comment and only after the
    // closed state and the comment reservation are both durable.
    pub(super) fn finish(&self, db: &Db, closed: &Value, live: Option<&Grant>) -> Result<bool> {
        let at = closed["updated_at"].as_str().ok_or(Error::InvalidQuery)?;
        if !self.confirmed(closed) || recorded_pull(db, &self.repo, self.number, closed).is_err() {
            return Err(Error::InvalidQuery);
        }
        let mut c = db.0.lock().unwrap();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !self.exact(&tx, "uncertain", "")? {
            return Ok(false);
        }
        if !self.tracked(&tx,"closed",at)? && (!self.tracked(&tx,"open",&self.updated)?
            || tx.execute("update prs set st='closed',upd=? where repo=? and num=? and st='open' and upd=?",
                params![at,self.repo,self.number,self.updated])? !=1) {
            return Err(Error::InvalidQuery);
        }
        let send = match live {
            Some(grant) => self.allowed(&tx, grant)?,
            None => false,
        };
        let next = if send {
            "comment_uncertain"
        } else {
            "observed"
        };
        if tx.execute(
            "update steward_closures set state=?,remote_at=?
              where repo=? and num=? and state='uncertain' and payload=?",
            params![next, at, self.repo, self.number, self.payload()?],
        )? != 1
            || !self.exact(&tx, next, at)?
            || !self.tracked(&tx, "closed", at)?
            || (send && !self.allowed(&tx, live.ok_or(Error::InvalidQuery)?)?)
        {
            return Err(Error::InvalidQuery);
        }
        tx.commit()?;
        crate::app::chg();
        Ok(send)
    }

    pub(super) fn comment_pending(&self, db: &Db, grant: &Grant, at: &str) -> Result<bool> {
        self.check_comment(db, grant, at, None)
    }

    pub(super) fn comment_authorized(
        &self,
        dispatch: Dispatch<'_>,
        grant: &Grant,
        at: &str,
    ) -> Result<bool> {
        self.check_comment(dispatch.db, grant, at, Some(&dispatch))
    }

    fn check_comment(
        &self,
        db: &Db,
        grant: &Grant,
        at: &str,
        dispatch: Option<&Dispatch<'_>>,
    ) -> Result<bool> {
        let mut c = db.0.lock().unwrap();
        let tx = c.transaction()?;
        let authorized = dispatch
            .is_none_or(|d| d.current_in(&tx, &self.repo, |g| self.operation(g, true)))
            && self.comment_ready_in(&tx, grant, at)?;
        tx.commit()?;
        Ok(authorized)
    }

    pub(super) fn comment_ready_in(
        &self,
        c: &rusqlite::Transaction<'_>,
        grant: &Grant,
        at: &str,
    ) -> Result<bool> {
        Ok(self.exact(c, "comment_uncertain", at)?
            && self.tracked(c, "closed", at)?
            && self.allowed(c, grant)?
            && !Db::merge_or_update_pending(c, &self.repo, self.number)?)
    }

    pub(super) fn comment_recorded(&self, db: &Db, at: &str) -> Result<()> {
        let mut c = db.0.lock().unwrap();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute(
            "update steward_closures set state='complete'
             where repo=? and num=? and remote_at=? and payload=? and state='comment_uncertain'",
            params![self.repo, self.number, at, self.payload()?],
        )? != 1
            || !self.exact(&tx, "complete", at)?
        {
            return Err(Error::InvalidQuery);
        }
        tx.commit()
    }
}

fn pending(db: &Db, repo: &str) -> Result<Option<(Closure, String, String)>> {
    let c = db.0.lock().unwrap();
    c.query_row(
        "select num,payload,state,remote_at from steward_closures
         where repo=? and state in ('uncertain','comment_uncertain') order by num limit 1",
        [repo],
        |r| {
            let raw = r.get::<_, String>(1)?;
            let intent: Closure = serde_json::from_str(&raw).map_err(|_| Error::InvalidQuery)?;
            let state = r.get::<_, String>(2)?;
            let at = r.get::<_, String>(3)?;
            if intent.repo != repo
                || intent.number != r.get::<_, i64>(0)?
                || intent.payload()? != raw
                || (state == "uncertain" && !at.is_empty())
                || (state == "comment_uncertain" && crate::clock::remote_time(&at).is_err())
            {
                return Err(Error::InvalidQuery);
            }
            Ok((intent, state, at))
        },
    )
    .optional()
}

pub(crate) async fn reconcile(
    a: &crate::app::Ax,
    grant: &Grant,
) -> std::result::Result<(), String> {
    let db = &a.db;
    let Some((intent, state, at)) =
        pending(db, &grant.full).map_err(|_| "Closure inventory unavailable")?
    else {
        return Ok(());
    };
    if intent.owner_id != grant.owner_id || intent.repository_id != grant.repository_id {
        return Err("Closure target changed".into());
    }
    let n = intent.number;
    let comment = state == "comment_uncertain";
    let operation = intent.operation(grant, comment)?;
    let matches = |c: &Connection| intent.exact(c, &state, &at);
    let receipt = if grant.private() || a.coordinator.is_some() {
        Some(operation.receipt(a, &matches)?)
    } else {
        None
    };
    let (row, comments) = if let Some(receipt) = &receipt {
        let valid = |row: &Value| intent.confirmed(row);
        let target = if comment {
            crate::origin::Target::ClosedComments(&valid)
        } else {
            crate::origin::Target::Pull
        };
        let evidence = crate::origin::observe(receipt, n, target).await?;
        (evidence.pull, evidence.comments)
    } else {
        if !crate::coordination::dispatch_current_in(&db.0.lock().unwrap(), None) {
            return Err("Private closure installation unavailable".into());
        }
        let row = grant.observe_pr(n).await?;
        let rows = if comment && intent.confirmed(&row) {
            crate::sh::apip_unique(&format!(
                "repos/{}/issues/{n}/comments?per_page=100",
                grant.full
            ))
            .await?
        } else {
            Vec::new()
        };
        (row, rows)
    };
    if !intent.confirmed(&row) {
        return Err("PR closure uncertain. Verify on GitHub before any new action.".into());
    }
    if comment {
        let url = format!("https://api.github.com/repos/{}/issues/{n}", grant.full);
        let count = comments
            .iter()
            .filter(|row| {
                grant.owner(&row["user"])
                    && row["body"] == intent.comment
                    && row["issue_url"] == url
                    && row["id"].as_i64().is_some_and(|i| i > 0)
            })
            .take(2)
            .count();
        if count != 1 {
            return Err("Closure comment uncertain. No automatic replay.".into());
        }
    }
    if let Some(receipt) = receipt {
        receipt.observed().await?;
    }
    if comment {
        intent
            .comment_recorded(db, &at)
            .map_err(|_| "Closure comment receipt unavailable")?;
    } else {
        intent
            .finish(db, &row, None)
            .map_err(|_| "Closure receipt unavailable")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CLOSED: &str = "2026-02-01T00:01:00Z";
    fn setup() -> (Db, Grant, Closure, Value) {
        let db = Db::mem();
        crate::test_support::approve_fixture(&db);
        db.run("update rp set steward_close=1", vec![]);
        let grant = Grant::read(&db, "o/r", None).unwrap();
        let intent = Closure {
            repo: "o/r".into(),
            target: None,
            number: 8,
            issue: 1,
            replacement: 9,
            owner_id: 1,
            repository_id: 2,
            head: "a".repeat(40),
            base: "main".into(),
            epoch: epoch(&db, "o/r").unwrap(),
            comment: "verified".into(),
            updated: "2026-02-01T00:00:00Z".into(),
        };
        db.run(
            "insert into prs(repo,num,st,upd,d) values('o/r',8,'open',?,?)",
            crate::pa![
                intent.updated.clone(),
                json!({"watcher_head":intent.head}).to_string()
            ],
        );
        let actor = json!({"login":"o","id":1});
        let repo = json!({"id":2,"full_name":"o/r","owner":actor});
        let closed = json!({"number":8,"user":actor,"state":"closed","merged_at":null,"merged":false,
          "updated_at":CLOSED,"head":{"sha":intent.head,"repo":repo},"base":{"ref":"main","repo":repo}});
        (db, grant, intent, closed)
    }

    #[tokio::test]
    async fn dispatch_guard_rolls_back_closure_on_intent_loss() {
        let ((a, g), _) = crate::coordination::tests::two_installations();
        a.db.run("update rp set steward_close=1", vec![]);
        let g = Grant::read(&a.db, &g.full, None).unwrap();
        let intent = Closure {
            repo: g.full.clone(),
            target: None,
            number: 8,
            issue: 1,
            replacement: 9,
            owner_id: g.owner_id,
            repository_id: g.repository_id,
            head: "a".repeat(40),
            base: "main".into(),
            epoch: epoch(&a.db, &g.full).unwrap(),
            comment: "verified".into(),
            updated: "2026-02-01T00:00:00Z".into(),
        };
        a.db.run(
            "insert into prs(repo,num,st,upd,d) values(?,8,'open',?,?)",
            crate::pa![
                g.full.clone(),
                intent.updated.clone(),
                json!({"watcher_head":intent.head}).to_string()
            ],
        );
        let operation = intent.operation(&g, false).unwrap();
        let reserve = |dispatch: Dispatch<'_>| {
            intent
                .reserve(dispatch, &g)
                .map(|ok| ok.then_some(()))
                .map_err(|e| e.to_string())
        };
        let other = intent.operation(&g, true).unwrap();
        assert_eq!(other.admit(&a, async { Ok(true) }, reserve).await, Ok(None));
        assert!(pending(&a.db, &g.full).unwrap().is_none());
        a.db.0
            .lock()
            .unwrap()
            .execute_batch(
                "create trigger lose_intent after insert on steward_closures
             begin delete from coordination_state; end;",
            )
            .unwrap();
        let denied = operation.admit(&a, async { Ok(true) }, reserve).await;
        assert!(denied.is_err(), "{denied:?}");
        assert!(pending(&a.db, &g.full).unwrap().is_none());
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger lose_intent")
            .unwrap();
        assert_eq!(
            operation.admit(&a, async { Ok(true) }, reserve).await,
            Ok(Some(()))
        );
        assert_eq!(pending(&a.db, &g.full).unwrap().unwrap().0, intent);
    }

    #[test]
    fn no_replay_after_lost_response_or_revocation() {
        let (db, grant, intent, closed) = setup();
        assert!(intent.reserve(Dispatch::local(&db), &grant).unwrap());
        assert!(!intent.reserve(Dispatch::local(&db), &grant).unwrap());
        let (saved, state, _) = pending(&db, "o/r").unwrap().unwrap();
        assert_eq!(saved, intent);
        assert_eq!(state, "uncertain");
        for (path, bad) in [
            ("/user/id", json!(6)),
            ("/head/repo/id", json!(3)),
            ("/base/repo/id", json!(3)),
            ("/merged", json!(true)),
            ("/head/sha", json!("b".repeat(40))),
            ("/state", json!("open")),
            ("/updated_at", json!("2025-02-01T00:01:00Z")),
        ] {
            let mut observed = closed.clone();
            *observed.pointer_mut(path).unwrap() = bad;
            assert!(intent.finish(&db, &observed, None).is_err(), "{path}");
            assert!(intent
                .exact(&db.0.lock().unwrap(), "uncertain", "")
                .unwrap());
        }
        db.run("update rp set on_=0", vec![]);
        assert!(!intent.finish(&db, &closed, Some(&grant)).unwrap());
        assert!(intent
            .exact(&db.0.lock().unwrap(), "observed", CLOSED)
            .unwrap());
        assert!(intent
            .tracked(&db.0.lock().unwrap(), "closed", CLOSED)
            .unwrap());
        assert!(!intent.finish(&db, &closed, Some(&grant)).unwrap());
        assert!(pending(&db, "o/r").unwrap().is_none());
    }

    #[test]
    fn reserve_and_confirmation_require_exact_atomic_readback() {
        let (db, grant, intent, closed) = setup();
        for fault in [
            "create trigger corrupt before insert on steward_closures begin select raise(ignore); end",
            "create trigger corrupt after insert on steward_closures begin update steward_closures set payload='{}'; end",
            "create trigger corrupt after insert on steward_closures begin update rp set steward_close=0; end",
            "create trigger corrupt after insert on steward_closures begin update prs set upd='changed'; end"
        ] {
            db.0.lock().unwrap().execute_batch(fault).unwrap();
            assert!(intent.reserve(Dispatch::local(&db),&grant).is_err());
            assert!(pending(&db,"o/r").unwrap().is_none());
            db.run("drop trigger corrupt",vec![]);
        }
        assert!(intent.reserve(Dispatch::local(&db), &grant).unwrap());
        for fault in [
            "create trigger corrupt before update on prs begin select raise(ignore); end",
            "create trigger corrupt after update on prs begin update prs set st='open'; end",
            "create trigger corrupt after update on steward_closures begin update steward_closures set remote_at='changed'; end",
            "create trigger corrupt after update on steward_closures begin update rp set steward_close=0; end"
        ] {
            db.0.lock().unwrap().execute_batch(fault).unwrap();
            assert!(intent.finish(&db,&closed,Some(&grant)).is_err());
            assert!(intent.exact(&db.0.lock().unwrap(),"uncertain","").unwrap());
            assert!(intent.tracked(&db.0.lock().unwrap(),"open",&intent.updated).unwrap());
            db.run("drop trigger corrupt",vec![]);
        }
        assert!(intent.finish(&db, &closed, Some(&grant)).unwrap());
        assert!(intent
            .comment_authorized(Dispatch::local(&db), &grant, CLOSED)
            .unwrap());
        assert!(!intent
            .comment_authorized(Dispatch::local(&db), &grant, &intent.updated)
            .unwrap());
        db.run("update rp set steward_close=0", vec![]);
        db.run("update rp set steward_close=1", vec![]);
        assert!(!intent
            .comment_authorized(Dispatch::local(&db), &grant, CLOSED)
            .unwrap());
        assert!(!intent.finish(&db, &closed, Some(&grant)).unwrap());
        db.run("create trigger corrupt before update on steward_closures begin select raise(ignore); end",vec![]);
        assert!(intent.comment_recorded(&db, CLOSED).is_err());
        assert!(intent
            .exact(&db.0.lock().unwrap(), "comment_uncertain", CLOSED)
            .unwrap());
        db.run("drop trigger corrupt", vec![]);
        intent.comment_recorded(&db, CLOSED).unwrap();
        assert!(intent
            .exact(&db.0.lock().unwrap(), "complete", CLOSED)
            .unwrap());
    }

    #[test]
    fn policy_aba_and_competing_merge_block_reservation() {
        let (db, grant, mut intent, _) = setup();
        db.run("update rp set steward_close=0", vec![]);
        db.run("update rp set steward_close=1", vec![]);
        assert!(!intent.reserve(Dispatch::local(&db), &grant).unwrap());
        intent.epoch = epoch(&db, "o/r").unwrap();
        db.run(
            "insert into kv(k,v) values('steward:merge_attempt:o/r#8','{}')",
            vec![],
        );
        assert!(!intent.reserve(Dispatch::local(&db), &grant).unwrap());
        db.run(
            "delete from kv where k='steward:merge_attempt:o/r#8'",
            vec![],
        );
        assert!(intent.reserve(Dispatch::local(&db), &grant).unwrap());
        let mut c = db.0.lock().unwrap();
        let tx = c.transaction().unwrap();
        assert!(Db::remote_pr_operation_pending(&tx, "o/r", 8).unwrap());
        assert!(!Db::remote_pr_operation_pending(&tx, "o/r", 9).unwrap());
    }
}
