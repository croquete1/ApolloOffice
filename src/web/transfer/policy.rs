//! Only portable fields are eligible for transfer. Credentials, automatic
//! installation policy and local service approvals stay on their original host.
use super::{require, Ax, Changes, HostRecord, Result, Value, HSF};
use crate::db::now;
use crate::web::{private_settings, registration, rid};
use rusqlite::Error::InvalidQuery;
use serde_json::json;
use std::collections::BTreeSet;

pub(super) const REPOSITORIES: usize = 500;
pub(super) const MACHINES: usize = 50;
const PORTABLE: &[&str] = &["md", "hunters", "tokday", "budday", "px", "wh"];
// Older copies also contained service-specific switches. Recognize them
// without making a file an instruction to enable them on this installation.
const LOCAL: &[&str] = &[
    "updates",
    "big",
    "codex_hunt_reserve_percent",
    "codex_forecast_deferral",
    "resource_profile",
    "adaptive_routing",
    "adaptive_support_routing",
    "supervised_lessons",
];

fn allowed(row: &Value, fields: &[&str]) -> Result<()> {
    require(
        row.as_object()
            .is_some_and(|r| r.keys().all(|k| fields.contains(&k.as_str()))),
    )
}

fn inventory<'a>(data: &'a Value, key: &str, limit: usize) -> Result<&'a [Value]> {
    let rows = data[key].as_array().ok_or(InvalidQuery)?;
    require(rows.len() <= limit)?;
    Ok(rows)
}

pub(super) fn portable(settings: &Value, private: bool) -> Value {
    let mut result = json!({});
    for key in PORTABLE {
        if let Some(v) = settings.get(*key) {
            result[*key] = v.clone();
        }
    }
    if !private {
        if let Some(updates) = settings.get("updates") {
            result["updates"] = updates.clone();
        }
    }
    result
}

fn validate_settings(settings: &Value) -> Result<()> {
    require(crate::app::valid_settings(settings))?;
    let fields = settings.as_object().ok_or(InvalidQuery)?;
    require(
        fields
            .keys()
            .all(|k| PORTABLE.contains(&k.as_str()) || LOCAL.contains(&k.as_str())),
    )?;
    if let Some(n) = fields.get("hunters") {
        require(n.as_i64().is_some_and(|i| (0..=12).contains(&i)))?;
    }
    if let Some(n) = fields.get("tokday") {
        require(n.as_i64().is_some_and(|i| i >= 0))?;
    }
    if let Some(n) = fields.get("budday") {
        require(n.as_f64().is_some_and(|x| (0.0..=100_000.0).contains(&x)))?;
    }
    if let Some(v) = fields.get("resource_profile") {
        require(
            v.as_str()
                .is_some_and(|s| crate::resources::PROFILES.contains(&s)),
        )?;
    }
    if let Some(wh) = fields.get("wh") {
        allowed(wh, &["on", "from", "to"])?;
        let clock = |v: &Value| {
            v.as_str()
                .is_some_and(|s| crate::web::SETTING_TIME.is_match(s))
        };
        require(wh["on"].is_boolean() && clock(&wh["from"]) && clock(&wh["to"]))?;
    }
    if let Some(v) = fields.get("md") {
        let defaults = crate::app::dset();
        require(v.as_object().is_some_and(|values| {
            values.iter().all(|(role, md)| {
                defaults["md"].get(role).is_some()
                    && md
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && crate::web::SETTING_MODEL.is_match(s))
            })
        }))?;
    }
    if let Some(prices) = fields.get("px") {
        let prices = prices.as_object().ok_or(InvalidQuery)?;
        require(prices.len() <= 100)?;
        for (k, v) in prices {
            let amounts = v.as_array().ok_or(InvalidQuery)?;
            require(
                crate::web::SETTING_PRICE_KEY.is_match(k)
                    && matches!(amounts.len(), 2 | 4)
                    && amounts
                        .iter()
                        .all(|v| v.as_f64().is_some_and(|n| (0.0..10_000.0).contains(&n))),
            )?;
        }
    }
    Ok(())
}

fn settings(input: &Value, private: bool) -> Result<Value> {
    // Early exports with no settings stored used a null value.
    if input.is_null() {
        return Ok(json!({}));
    }
    require(input.is_object())?;
    let mut result = portable(input, private);
    if private {
        validate_settings(input)?;
    } else {
        let prov = &input["prov"];
        if let Some(v) = prov["ollama"]["base"].as_str() {
            result["ollama"] = json!(v);
        }
        if let Some(v) = prov["ollama"]["ctx"].as_i64() {
            result["octx"] = json!(v);
        }
        if let Some(v) = prov["cc"]["kc"].as_str() {
            result["cckc"] = json!(v);
        }
    }
    Ok(result)
}

fn host(row: &Value, private: bool) -> Result<HostRecord> {
    let id = row["id"].as_str().ok_or(InvalidQuery)?;
    require(!crate::net::reserved_host_id(id))?;
    let ssh = row
        .get("ssh")
        .map_or(Some(""), Value::as_str)
        .ok_or(InvalidQuery)?;
    let no = row
        .get("no")
        .map_or(Some(""), Value::as_str)
        .ok_or(InvalidQuery)?;
    require(no.len() <= 2000 && !no.contains('\0'))?;
    let number = |key: &str, default: i64, lo: i64, hi: i64| -> Result<i64> {
        let v = row
            .get(key)
            .map_or(Some(default), Value::as_i64)
            .ok_or(InvalidQuery)?;
        require((lo..=hi).contains(&v))?;
        Ok(v)
    };
    let dk = number("dk", 0, 0, 1)?;
    let raw = number("raw", 0, 0, 1)?;
    if private {
        allowed(row, HSF)?;
        require(id == "local" && dk == 1 && raw == 0 && ssh.is_empty())?;
    } else {
        require(
            (1..=40).contains(&id.len())
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                && ssh.len() <= 100
                && ssh
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._@-".contains(&c)),
        )?;
    }
    let trust = match row.get("trust") {
        None => "any",
        Some(Value::Null) if !private => "any",
        Some(Value::String(t)) if matches!(t.as_str(), "trusted" | "untrusted" | "any") => t,
        _ => return Err(InvalidQuery),
    };
    Ok(HostRecord {
        id: id.into(),
        ssh: if id == "local" {
            String::new()
        } else {
            ssh.into()
        },
        dk,
        raw,
        ln: number("ln", 1, 1, 8)?,
        ci: number("ci", 1, 1, 8)?,
        gb: number("gb", 50, 5, 10000)?,
        cpu: number("cpu", 0, 0, 256)?,
        on: 0,
        t0: now(),
        no: no.into(),
        trust: trust.into(),
    })
}

pub(super) struct Plan {
    pub settings: Value,
    pub repositories: Vec<(String, Changes)>,
    pub hosts: Vec<HostRecord>,
}

impl Plan {
    pub(super) fn parse(a: &Ax, data: &Value) -> Result<Self> {
        let plan = Self::decode(data, a.coordinator.is_some())?;
        private_settings(a, &plan.settings)?;
        Ok(plan)
    }

    pub(super) fn decode(data: &Value, private: bool) -> Result<Self> {
        let version = data["apollo_office"].as_str().ok_or(InvalidQuery)?;
        if private {
            allowed(data, &["apollo_office", "t", "set", "repos", "hosts"])?;
            require(version.len() <= 64 && semver::Version::parse(version).is_ok())?;
            if let Some(at) = data.get("t") {
                require(at.as_i64().is_some_and(|n| n > 0))?;
            }
        }
        let settings = settings(data.get("set").ok_or(InvalidQuery)?, private)?;
        let mut repositories = Vec::new();
        let mut seen = BTreeSet::new();
        for row in inventory(data, "repos", REPOSITORIES)? {
            let name = row["full"].as_str().ok_or(InvalidQuery)?;
            let full = if private {
                require(registration::allowed_name(name))?;
                name.to_string()
            } else {
                let name = rid(name).ok_or(InvalidQuery)?;
                if crate::gh::reserved_repository(&name) {
                    continue;
                }
                name
            };
            require(seen.insert(full.to_ascii_lowercase()))?;
            repositories.push((full, Changes::from_backup(row, private)?));
        }
        let mut hosts = Vec::new();
        seen.clear();
        for row in inventory(data, "hosts", MACHINES)? {
            let h = host(row, private)?;
            require(seen.insert(h.id.to_ascii_lowercase()))?;
            hosts.push(h);
        }
        Ok(Self {
            settings,
            repositories,
            hosts,
        })
    }
}
