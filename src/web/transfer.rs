//! Transfer configuration between service accounts without transferring
//! authority. A download is a single snapshot. An upload is a single decision.
mod policy;

use super::{
    clear_host_readiness, er, host_readiness_exists, host_record, host_setup_exists, js,
    registration, repository_settings::Changes, save_settings, Ax, Body, HostRecord, Response,
    StatusCode, DASHBOARD_BODY_LIMIT, RPF,
};
use crate::db::{now, Db};
use crate::pa;
use crate::session::Session;
use policy::{Plan, MACHINES, REPOSITORIES};
use rusqlite::{
    params, Connection, Error, OptionalExtension, Result, Transaction, TransactionBehavior,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const HSF: &[&str] = &[
    "id", "ssh", "dk", "ln", "ci", "gb", "raw", "no", "cpu", "trust",
];

fn require(test: bool) -> Result<()> {
    test.then_some(()).ok_or(Error::InvalidQuery)
}

// An explicit zero can disable the daily budget. Once decoded into a
// Value, a nonzero decimal that underflowed is indistinguishable from zero.
// Only inspect numeric tokens in otherwise valid JSON. Commands and other
// quoted text, including escaped quotes, must remain opaque.
pub(super) fn configuration_json(raw: &str) -> Option<Value> {
    static TOKENS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#""(?:[^"\\]|\\.)*"|-?[0-9][0-9.eE+-]*"#).unwrap()
    });
    let value = crate::codex_usage::unique_json(raw).ok()?;
    for token in TOKENS.find_iter(raw).map(|token| token.as_str()) {
        if token.starts_with('"') || !token.contains(['.', 'e', 'E']) {
            continue;
        }
        let mantissa = token.split(['e', 'E']).next()?;
        if mantissa.bytes().any(|b| matches!(b, b'1'..=b'9'))
            && !token.parse::<f64>().ok()?.is_normal()
        {
            return None;
        }
    }
    Some(value)
}

pub(super) fn stored_settings(c: &Connection) -> Result<Value> {
    let Some(raw) = c
        .query_row("select v from kv where k='set'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
    else {
        return Ok(json!({}));
    };
    let value = configuration_json(&raw).ok_or(Error::InvalidQuery)?;
    require(crate::app::valid_settings(&value))?;
    Ok(value)
}

pub(super) fn verify_settings(c: &Connection, expected: &str) -> Result<()> {
    let saved: String = c.query_row("select v from kv where k='set'", [], |r| r.get(0))?;
    require(saved == expected)
}

type Rows = BTreeMap<String, Value>;

fn keyed(rows: Vec<Value>, key: &str, limit: usize) -> Result<Rows> {
    require(rows.len() <= limit)?;
    let mut result = Rows::new();
    for row in rows {
        let id = row[key]
            .as_str()
            .ok_or(Error::InvalidQuery)?
            .to_ascii_lowercase();
        require(result.insert(id, row).is_none())?;
    }
    Ok(result)
}

#[derive(PartialEq)]
struct Inventory {
    repos: Rows,
    hosts: Rows,
    bindings: Vec<Value>,
}

fn pick(row: &Value, fields: &[&str]) -> Result<Value> {
    let mut value = json!({});
    for &field in fields {
        require(!row[field].is_null())?;
        value[field] = row[field].clone();
    }
    Ok(value)
}

impl Inventory {
    // Project the same columns for a single record and the whole inventory.
    // Large test reports are not part of a portable configuration.
    fn repo_rows(c: &Connection, full: Option<String>) -> Result<Vec<Value>> {
        let sql = format!(
            "select id,full,t0,steward_activation,recovery_activation,merge_activation,{} from rp",
            RPF.join(",")
        );
        match full {
            Some(name) => Db::strict_rows(c, &format!("{sql} where full=?1"), pa![name]),
            None => Db::strict_rows(
                c,
                &format!("{sql} limit ?1"),
                pa![(REPOSITORIES + 1) as i64],
            ),
        }
    }

    fn host_rows(c: &Connection, id: Option<String>) -> Result<Vec<Value>> {
        let sql = format!("select on_,t0,{} from hs", HSF.join(","));
        match id {
            Some(name) => Db::strict_rows(c, &format!("{sql} where id=?1"), pa![name]),
            None => Db::strict_rows(c, &format!("{sql} limit ?1"), pa![(MACHINES + 1) as i64]),
        }
    }

    fn read(c: &Connection) -> Result<Self> {
        let repos = Self::repo_rows(c, None)?;
        let hosts = Self::host_rows(c, None)?;
        let bindings = Db::strict_rows(
            c,
            "select full,owner_id,repository_id,approved from repository_bindings order by full",
            pa![],
        )?;
        Ok(Self {
            repos: keyed(repos, "full", REPOSITORIES)?,
            hosts: keyed(hosts, "id", MACHINES)?,
            bindings,
        })
    }

    fn file(&self, settings: Value) -> Result<Value> {
        let mut repos = Vec::new();
        for row in self.repos.values() {
            let mut repo = pick(row, RPF)?;
            repo["full"] = row["full"].clone();
            repos.push(repo);
        }
        let hosts = self
            .hosts
            .values()
            .map(|row| pick(row, HSF))
            .collect::<Result<Vec<_>>>()?;
        let file = json!({"apollo_office": crate::app::V, "t":now(), "set":settings,"repos":repos, "hosts":hosts});
        require(file.to_string().len() <= DASHBOARD_BODY_LIMIT)?;
        Ok(file)
    }

    fn add_repositories(
        &mut self,
        tx: &Transaction<'_>,
        repos: Vec<(String, Changes)>,
    ) -> Result<usize> {
        let prior = self.repos.len();
        for (full, changes) in repos {
            let key = full.to_ascii_lowercase();
            if self.repos.contains_key(&key) {
                continue;
            }
            require(self.repos.len() < REPOSITORIES)?;
            changes.insert_paused(tx, &full, now())?;
            let mut rows = Self::repo_rows(tx, Some(full))?;
            self.repos
                .insert(key, rows.pop().ok_or(Error::InvalidQuery)?);
        }
        Ok(self.repos.len() - prior)
    }

    fn add_hosts(&mut self, tx: &Transaction<'_>, hosts: Vec<HostRecord>) -> Result<Vec<String>> {
        let mut added = Vec::new();
        for h in hosts {
            let key = h.id.to_ascii_lowercase();
            if self.hosts.contains_key(&key) {
                continue;
            }
            require(self.hosts.len() < MACHINES && !host_setup_exists(tx, &h.id)?)?;
            clear_host_readiness(tx, &h.id)?;
            let changed = tx.execute(
                "insert into hs(id,ssh,dk,ln,ci,gb,raw,on_,t0,no,cpu,trust)
                    values(?,?,?,?,?,?,?,0,?,?,?,?)",
                params![h.id, h.ssh, h.dk, h.ln, h.ci, h.gb, h.raw, h.t0, h.no, h.cpu, h.trust],
            )?;
            require(changed == 1)?;
            require(host_record(tx, &h.id)?.as_ref() == Some(&h))?;
            let mut rows = Self::host_rows(tx, Some(h.id.clone()))?;
            self.hosts
                .insert(key, rows.pop().ok_or(Error::InvalidQuery)?);
            added.push(h.id);
        }
        Ok(added)
    }
}

pub(super) struct Access<'a> {
    pub session: Session,
    pub tunnel: Option<&'a tokio::sync::watch::Receiver<bool>>,
}

impl Access<'_> {
    fn check(&self, a: &Ax, c: &Connection) -> Result<()> {
        require(self.session.dashboard_active(c, self.tunnel))?;
        match &a.coordinator {
            Some(coordinator) => require(coordinator.bound_to(c)),
            None => registration::legacy(c),
        }
    }

    pub(super) fn export(&self, a: &Ax) -> Result<Value> {
        let file = {
            let mut c = a.db.0.lock().unwrap();
            let tx = c.transaction()?;
            self.check(a, &tx)?;
            let settings = policy::portable(&stored_settings(&tx)?, a.coordinator.is_some());
            let file = Inventory::read(&tx)?.file(settings)?;
            tx.commit()?;
            file
        };
        // Model checks can read the settings database. Run them outside
        // the connection lock, then verify the session again.
        Plan::parse(a, &file)?;
        self.check(a, &a.db.0.lock().unwrap())?;
        Ok(file)
    }

    pub(super) fn import(&self, a: &Ax, data: &Value) -> Result<(usize, usize)> {
        let plan = Plan::parse(a, data)?;
        let _transition = a.update_transition.lock().unwrap();
        require(
            !a.drain.load(std::sync::atomic::Ordering::SeqCst)
                && a.host_setup.lock().unwrap().is_empty(),
        )?;
        let counts = {
            let mut c = a.db.0.lock().unwrap();
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            self.check(a, &tx)?;
            let mut expected = Inventory::read(&tx)?;
            let settings = save_settings(&tx, &plan.settings)?;
            let nr = expected.add_repositories(&tx, plan.repositories)?;
            let added = expected.add_hosts(&tx, plan.hosts)?;
            crate::db::sync_trust_schema_version(&tx)?;
            // A later insert can also update an earlier row. Check the
            // pre-existing inventory and every new row at the final boundary.
            require(Inventory::read(&tx)? == expected)?;
            for id in &added {
                require(!host_readiness_exists(&tx, id)? && !host_setup_exists(&tx, id)?)?;
            }
            verify_settings(&tx, &settings)?;
            // The input can be compact and the local installation may
            // already have rows. Bound the combined portable state too.
            let private = a.coordinator.is_some();
            let combined = expected.file(policy::portable(&stored_settings(&tx)?, private))?;
            Plan::decode(&combined, private)?;
            self.check(a, &tx)?;
            tx.commit()?;
            (nr, added.len())
        };
        crate::app::chg();
        a.tick();
        a.sw.notify_one();
        Ok(counts)
    }

    pub(super) fn download(&self, a: &Ax) -> Response<Body> {
        match self.export(a) {
            Ok(data) => js(data),
            Err(error) => {
                eprintln!("configuration export unavailable: {error}");
                er(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Cannot export a complete, restorable configuration.",
                )
            }
        }
    }

    pub(super) fn upload(&self, a: &Ax, data: &Value) -> Response<Body> {
        match self.import(a, data) {
            Ok((repos, hosts)) => {
                let message=format!("Imported settings, {repos} new repositories and {hosts} new machines. New entries are switched off. Review them before enabling.");
                js(json!({"ok":true,"m":message}))
            }
            Err(error) => {
                eprintln!("configuration import refused: {error}");
                er(
                    StatusCode::BAD_REQUEST,
                    "Configuration import refused. No changes were saved.",
                )
            }
        }
    }
}
