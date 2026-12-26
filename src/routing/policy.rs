//! Only operator files authorize outbound provider traffic for a private office.
//! They are deliberately outside the backup, not cached in the dashboard.
use super::{is_free, is_opencode, REVIEWERS};
use crate::{
    app::{Ax, R, X},
    prov::{self, Pv},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};

const MAX_BYTES: u64 = 64 * 1024;
const MAX_ROUTES: usize = 128;
// Last representable second of 9999. Reject milliseconds and floating-point values.
const MAX_EPOCH: u64 = 253_402_300_799;

pub(crate) struct Files {
    pub(crate) providers: Option<PathBuf>,
    pub(crate) free: Option<PathBuf>,
}

impl Files {
    pub(crate) fn configured() -> Self {
        let path = |name| std::env::var_os(name).map(PathBuf::from);
        Self {
            providers: path("APOLLO_OFFICE_PROVIDER_APPROVALS"),
            free: path("APOLLO_OFFICE_FREE_APPROVALS"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    version: u8,
    instance: String,
    expires_at: u64,
    providers: Vec<Route>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    provider: String,
    model: String,
    access: Access,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Access {
    Subscription,
    Free,
    Api,
}

fn denied() -> X {
    X::E("provider route not authorized for this installation".into())
}

fn current(expires_at: u64) -> bool {
    let now = crate::db::now();
    now > 0 && expires_at > (now / 1000) as u64 && expires_at <= MAX_EPOCH
}

fn read(a: &Ax, path: Option<&Path>) -> Option<Value> {
    let file = path?;
    if a.coordinator.is_some() {
        let data = a.dd.canonicalize().ok()?;
        if file.canonicalize().ok()?.starts_with(data) {
            return None;
        }
    }
    let raw = crate::service_file::private_text(file, 2, MAX_BYTES).ok()?;
    crate::codex_usage::unique_json(&raw).ok()
}

fn valid_name(provider: &str, model: &str) -> bool {
    if model.is_empty() {
        return provider == "codex";
    }
    let lower = model.to_ascii_lowercase();
    model.len() <= 120
        && !lower.contains("qwen")
        && !lower.contains("ollama")
        && model.split('/').all(|segment| {
            segment
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        })
}

fn valid_route(route: &Route) -> bool {
    let id = route.provider.as_str();
    if !valid_name(id, &route.model) {
        return false;
    }
    match id {
        "cc" | "codex" => route.access == Access::Subscription,
        "nvidia" | "mistral" | "groq" | "opencode" => {
            route.access == Access::Free && is_free(&format!("{id}:{}", route.model))
        }
        "openai" | "anthropic" | "gemini" => route.access == Access::Api,
        _ => false,
    }
}

fn approved(a: &Ax) -> R<Vec<Route>> {
    let office = a.coordinator.as_ref().ok_or_else(denied)?;
    let policy: Policy =
        serde_json::from_value(read(a, a.provider_files.providers.as_deref()).ok_or_else(denied)?)
            .map_err(|_| denied())?;
    let mut keys = HashSet::new();
    if policy.version != 1
        || policy.instance != office.instance()
        || !current(policy.expires_at)
        || policy.providers.len() > MAX_ROUTES
        || !policy
            .providers
            .iter()
            .all(|r| valid_route(r) && keys.insert((&r.provider, &r.model)))
    {
        return Err(denied());
    }
    Ok(policy.providers)
}

fn free_proof(a: &Ax, p: &Pv, model: &str) -> Option<()> {
    let proof = read(a, a.provider_files.free.as_deref())?;
    let rows = proof["providers"].as_array()?;
    if rows.len() > MAX_ROUTES {
        return None;
    }
    let mut keys = HashSet::new();
    let mut matched = false;
    for row in rows {
        let id = row["provider"].as_str()?;
        let name = row["model"].as_str()?;
        let url = row["base_url"].as_str()?;
        let expires = row["expires_at"].as_u64()?;
        let user = row["user_approved_free_only"].as_bool()?;
        let billing = row["billing_disabled_verified"].as_bool()?;
        let tools = row["tool_calling_verified"].as_bool()?;
        if id.is_empty()
            || name.is_empty()
            || url.is_empty()
            || expires > MAX_EPOCH
            || !keys.insert((id, name))
        {
            return None;
        }
        if id == p.id && model == name {
            matched = user && billing && tools && current(expires) && url == p.base;
        }
    }
    matched.then_some(())
}

fn fixed_endpoint(settings: &Value, p: &Pv) -> bool {
    let Some(providers) = settings.get("prov") else {
        return true;
    };
    let Some(provider) = providers.get(p.id) else {
        return providers.is_object();
    };
    provider.is_object()
        && provider.get("base").is_none_or(|value| {
            value
                .as_str()
                .is_some_and(|url| url.is_empty() || url == p.base)
        })
}

fn settings(a: &Ax) -> R<Value> {
    let settings =
        a.db.try_kg_strict("set")
            .map_err(|_| denied())?
            .unwrap_or_else(crate::app::dset);
    if !crate::app::valid_settings(&settings)
        || settings.get("free_first").is_some_and(|v| !v.is_boolean())
    {
        return Err(denied());
    }
    Ok(settings)
}

fn check(a: &Ax, settings: &Value, p: &Pv, model: &str, md: &str) -> R<()> {
    let free_first = super::free_first(settings);
    if free_first && !is_free(md) && !REVIEWERS.contains(&md) {
        return Err(X::E("route denied by free-first policy".into()));
    }
    if a.coordinator.is_some() || free_first {
        if !fixed_endpoint(settings, p) {
            return Err(X::E("provider endpoint override denied".into()));
        }
        if is_free(md) && !is_opencode(md) && free_proof(a, p, model).is_none() {
            return Err(X::E(
                "free-tier approval missing, invalid or expired".into(),
            ));
        }
    }
    if a.coordinator.is_some() && p.id == "opencode" {
        bridge()?;
    }
    Ok(())
}

pub(super) fn validate(a: &Ax, md: &str) -> R<()> {
    let (id, model) = prov::parse(md);
    let p = prov::pv(id).ok_or_else(denied)?;
    if a.coordinator.is_some()
        && !approved(a)?
            .iter()
            .any(|r| r.provider == id && r.model == model)
    {
        return Err(denied());
    }
    check(a, &settings(a)?, p, &model, md)
}

pub(crate) fn catalogue(a: &Ax) -> BTreeMap<String, Vec<String>> {
    let mut list = BTreeMap::<String, Vec<String>>::new();
    if let (Ok(rows), Ok(settings)) = (approved(a), settings(a)) {
        for row in rows {
            let Some(provider) = prov::pv(&row.provider) else {
                continue;
            };
            let md = format!("{}:{}", row.provider, row.model);
            if check(a, &settings, provider, &row.model, &md).is_ok() {
                list.entry(row.provider).or_default().push(row.model);
            }
        }
    }
    list
}

pub(crate) fn models(a: &Ax, id: &str) -> Vec<String> {
    catalogue(a).remove(id).unwrap_or_default()
}

pub(crate) fn enabled(a: &Ax, id: &str) -> bool {
    a.coordinator.is_none() || !models(a, id).is_empty()
}

#[cfg(unix)]
pub(crate) fn bridge_path() -> PathBuf {
    std::env::var_os("APOLLO_OFFICE_OPENCODE_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(".local/state/apollo-opencode/bridge.sock")
        })
}

fn bridge() -> R<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let path = bridge_path();
        let parent = path.parent().ok_or_else(denied)?;
        let dir = parent.symlink_metadata().map_err(|_| denied())?;
        let socket = path.symlink_metadata().map_err(|_| denied())?;
        // SAFETY: geteuid has no arguments.
        let uid = unsafe { libc::geteuid() };
        if path.is_absolute()
            && path.canonicalize().is_ok_and(|p| p == path)
            && dir.is_dir()
            && dir.uid() == uid
            && dir.mode() & 0o7777 == 0o700
            && socket.file_type().is_socket()
            && socket.uid() == uid
            && socket.mode() & 0o7777 == 0o600
            && socket.nlink() == 1
        {
            return Ok(());
        }
    }
    Err(denied())
}

/// A private service uses the provisioned executable, never a search in a
/// repository, a batch wrapper or an inherited user PATH.
pub(crate) fn cli(a: &Ax, id: &str) -> R<String> {
    let (name, setting) = match id {
        "cc" => ("claude", "APOLLO_OFFICE_CLAUDE"),
        "codex" => ("codex", "APOLLO_OFFICE_CODEX"),
        _ => return Err(denied()),
    };
    if a.coordinator.is_none() {
        return Ok(crate::sh::tool(name));
    }
    if !enabled(a, id) {
        return Err(denied());
    }
    let program = std::env::var(setting).map_err(|_| denied())?;
    let path = Path::new(&program);
    if !path.is_absolute() {
        return Err(denied());
    }
    let meta = path.symlink_metadata().map_err(|_| denied())?;
    if !meta.is_file() {
        return Err(denied());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        crate::windows_storage::validate_local_path(path).map_err(|_| denied())?;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Err(denied());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no arguments.
        let uid = unsafe { libc::geteuid() };
        if !path.canonicalize().is_ok_and(|p| p == path)
            || (meta.uid() != uid && meta.uid() != 0)
            || meta.mode() & 0o6022 != 0
            || meta.mode() & 0o111 == 0
        {
            return Err(denied());
        }
    }
    Ok(program)
}

#[cfg(test)]
pub(crate) mod tests;
