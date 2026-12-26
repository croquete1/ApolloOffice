//! Report credentials are separate from dashboard sessions. Keep the identity
//! observed at authentication until the admission transaction commits.
use super::{auth, er, js, now, th, Ax, Body, HeaderMap, Response, StatusCode};
use crate::db::Db;
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Api,
    Hook,
}

impl Purpose {
    fn key(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Hook => "hook",
        }
    }

    pub(super) fn manage(self, a: &Ax, body: &Value) -> Response<Body> {
        match body["op"].as_str() {
            Some("new") => {
                if self == Self::Hook && !inbound(a) {
                    return er(StatusCode::FORBIDDEN, "inbound reports disabled");
                }
                let random = hex::encode(rand::random::<[u8; 24]>());
                let (token, message) = match self {
                    Self::Api => (format!("ao_{random}"), "new API token created"),
                    Self::Hook => (random, "new error tracker link created"),
                };
                if a.db
                    .try_ks(self.key(), &json!({"h":th(&token),"t0":now()}))
                    .is_err()
                {
                    return er(StatusCode::CONFLICT, "token was not saved");
                }
                a.say("scout", message, None);
                js(json!({"ok":true,"tok":token}))
            }
            Some("off") => {
                if a.db.try_kd(self.key()).is_err() {
                    return er(StatusCode::CONFLICT, "token was not revoked");
                }
                let message = match self {
                    Self::Api => "API token revoked",
                    Self::Hook => "error tracker link revoked",
                };
                a.say("scout", message, None);
                js(json!({"ok":true}))
            }
            _ => er(StatusCode::BAD_REQUEST, "op"),
        }
    }
}

pub(super) fn inbound(a: &Ax) -> bool {
    a.inbound_reports && !a.actions_poll && a.coordinator.is_none()
}

pub(super) struct Proof {
    purpose: Purpose,
    hash: String,
    created: i64,
}

fn receipt(db: &Connection, purpose: Purpose, hash: &str, at: i64) -> Option<(String, Value, i64)> {
    let raw: String = db
        .query_row("select v from kv where k=?", [purpose.key()], |row| {
            row.get(0)
        })
        .ok()?;
    let value = crate::codex_usage::unique_json(&raw).ok()?;
    let created = value["t0"].as_i64()?;
    if !(1..=at).contains(&created)
        || value["h"].as_str()? != hash
        || value
            .as_object()?
            .keys()
            .any(|k| !matches!(k.as_str(), "h" | "t0" | "last"))
    {
        return None;
    }
    if let Some(last) = value.get("last") {
        if !(created..=at).contains(&last.as_i64()?) {
            return None;
        }
    }
    Some((raw, value, created))
}

impl Proof {
    pub(super) fn current(&self, db: &Connection) -> bool {
        receipt(db, self.purpose, &self.hash, now())
            .is_some_and(|(_, _, created)| created == self.created)
    }

    fn authenticate(db: &Db, purpose: Purpose, token: &str) -> Option<Self> {
        if !(20..=256).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        let hash = th(token);
        let mut connection = db.0.lock().ok()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .ok()?;
        let at = now();
        let (raw, mut value, created) = receipt(&tx, purpose, &hash, at)?;
        if purpose == Purpose::Api {
            value["last"] = json!(at);
            let expected = value.to_string();
            let changed = tx
                .execute("update kv set v=? where k='api' and v=?", [&expected, &raw])
                .ok()?;
            let saved: String = tx
                .query_row("select v from kv where k='api'", [], |row| row.get(0))
                .ok()?;
            if changed != 1 || saved != expected {
                return None;
            }
        }
        tx.commit().ok()?;
        Some(Self {
            purpose,
            hash,
            created,
        })
    }
}

pub(super) fn api(db: &Db, headers: &HeaderMap) -> Option<Proof> {
    if headers.contains_key("x-hook-key") {
        return None;
    }
    let token = auth::single(headers, "authorization")?.strip_prefix("Bearer ")?;
    Proof::authenticate(db, Purpose::Api, token)
}

pub(super) fn parameter<'a>(query: &'a str, name: &str) -> Result<Option<&'a str>, ()> {
    let mut result = None;
    for part in query.split('&') {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        if key == name && result.replace(value).is_some() {
            return Err(());
        }
    }
    Ok(result)
}

pub(super) fn hook(db: &Db, headers: &HeaderMap, query: &str) -> Option<Proof> {
    let token = match (
        headers.contains_key("x-hook-key"),
        headers.contains_key("authorization"),
        parameter(query, "key").ok()?,
    ) {
        (true, false, None) => auth::single(headers, "x-hook-key")?,
        (false, true, None) => auth::single(headers, "authorization")?,
        (false, false, Some(key)) => key,
        _ => return None,
    };
    Proof::authenticate(
        db,
        Purpose::Hook,
        token.strip_prefix("Bearer ").unwrap_or(token),
    )
}

pub(super) fn report(raw: &[u8]) -> Option<Value> {
    let value = crate::codex_usage::unique_json(std::str::from_utf8(raw).ok()?).ok()?;
    value.is_object().then_some(value)
}
