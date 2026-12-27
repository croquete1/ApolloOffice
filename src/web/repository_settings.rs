//! Validate the whole form before attempting remote authorization. All
//! column identifiers come from the same closed list as the export.
use super::{pr_lang, RPF};
use crate::db::Db;
use crate::repository::{registration::Edit, Activation};
use rusqlite::{params, types::Value as Sql, Connection, Error, Result, TransactionBehavior};
use serde_json::Value;
use std::collections::BTreeMap;

const MAX_TEXT: usize = 4000;
const MAX_JOBS: i64 = 10_000;
const MAX_BUDGET: f64 = 100_000.0;

type Fields = BTreeMap<&'static str, Sql>;
pub(super) struct Changes(Fields);

pub(super) enum Invalid {
    Trust,
    Value,
}

type Parsed<T> = std::result::Result<T, Invalid>;

fn setting(field: &str, value: &Value, strict: bool) -> Parsed<Sql> {
    match field {
        "maxo" | "maxd" => {
            let count = value.as_i64();
            if strict && !count.is_some_and(|n| (0..=MAX_JOBS).contains(&n)) {
                return Err(Invalid::Value);
            }
            Ok(Sql::Integer(count.unwrap_or(3).clamp(0, MAX_JOBS)))
        }
        "bud" => {
            let amount = value.as_f64();
            if strict && !amount.is_some_and(|n| (0.0..=MAX_BUDGET).contains(&n)) {
                return Err(Invalid::Value);
            }
            Ok(Sql::Real(amount.unwrap_or(0.0).clamp(0.0, MAX_BUDGET)))
        }
        "ci" | "setup" | "rules" | "mode" | "lang" | "skl" | "trust" => {
            let text = value.as_str().unwrap_or("").trim();
            if strict && (!value.is_string() || text.len() > MAX_TEXT || text.contains('\0')) {
                return Err(Invalid::Value);
            }
            let normalized = match field {
                "trust" if !matches!(text, "trusted" | "untrusted") => return Err(Invalid::Trust),
                "mode" if strict && !matches!(text, "auto" | "ask") => return Err(Invalid::Value),
                "mode" if text != "auto" => "ask",
                "lang" if strict && !matches!(text, "en" | "pt-PT") => return Err(Invalid::Value),
                "lang" => pr_lang(text),
                _ => text,
            };
            Ok(Sql::Text(crate::sh::head(normalized, MAX_TEXT)))
        }
        "iss" | "hunt" | "feat" | "nm" | "on_" | "merge" | "auto_merge" | "local_merge"
        | "steward_repair" | "steward_close" | "auto_recover_drops" => {
            let flag = value.as_bool().map(i64::from).or_else(|| value.as_i64());
            if (strict || field == "on_") && !matches!(flag, Some(0 | 1)) {
                return Err(Invalid::Value);
            }
            Ok(Sql::Integer(flag.unwrap_or(0).clamp(0, 1)))
        }
        _ => Err(Invalid::Value),
    }
}

fn snapshot(c: &Connection, repo: &str) -> Result<Fields> {
    c.query_row("select * from rp where full=?1", [repo], |row| {
        RPF.iter()
            .map(|&field| Ok((field, row.get::<_, Sql>(field)?)))
            .collect()
    })
}

impl Changes {
    pub(super) fn parse(body: &Value, strict: bool) -> Parsed<Self> {
        let row = body.as_object().ok_or(Invalid::Value)?;
        if strict
            && row.keys().any(|key| {
                !matches!(key.as_str(), "full" | "op" | "generation")
                    && !RPF.contains(&key.as_str())
            })
        {
            return Err(Invalid::Value);
        }
        let mut changes = Fields::new();
        for &field in RPF {
            if let Some(value) = row.get(field) {
                if !strict && field != "on_" && value.is_null() {
                    continue;
                }
                changes.insert(field, setting(field, value, strict)?);
            }
        }
        if strict && changes.is_empty() {
            return Err(Invalid::Value);
        }
        Ok(Self(changes))
    }

    pub(super) fn enabled(&self) -> Option<bool> {
        self.0.get("on_").map(|v| v == &Sql::Integer(1))
    }

    pub(super) fn trust(&self) -> Option<&str> {
        match self.0.get("trust") {
            Some(Sql::Text(value)) => Some(value),
            _ => None,
        }
    }

    fn apply(&self, c: &Connection, repo: &str) -> Result<()> {
        for &field in RPF {
            let Some(value) = self.0.get(field) else {
                continue;
            };
            if c.execute(
                &format!("update rp set {field}=?1 where full=?2"),
                params![value, repo],
            )? != 1
            {
                return Err(Error::InvalidQuery);
            }
        }
        Ok(())
    }

    pub(super) fn save(
        &self,
        db: &Db,
        repo: &str,
        approval: Option<&Activation>,
        edit: Option<&Edit<'_>>,
    ) -> Result<Option<String>> {
        let mut c = db.0.lock().unwrap();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Edit::require(&tx, repo, edit)?;
        let mut expected = snapshot(&tx, repo)?;
        expected.extend(self.0.clone());
        let active = expected.get("on_") == Some(&Sql::Integer(1));
        let authorize = self.enabled() == Some(true) || edit.is_some() && active;
        match (approval, authorize) {
            (Some(proof), true) => proof.save(&tx, repo)?,
            (None, false) => {}
            _ => return Err(Error::InvalidQuery),
        }
        self.apply(&tx, repo)?;
        // Changing settings cannot establish that the default branch has
        // recovered. Only the CI reconciliation path may release its holds.
        crate::db::sync_trust_schema_version(&tx)?;
        let generation = edit
            .map(|e| e.finish(&tx, active))
            .transpose()
            .map_err(|_| Error::InvalidQuery)?;
        if snapshot(&tx, repo)? != expected {
            return Err(Error::InvalidQuery);
        }
        if let Some(grant) = approval {
            grant.confirm(&tx, repo)?;
        }
        tx.commit()?;
        crate::app::chg();
        Ok(generation)
    }
}
