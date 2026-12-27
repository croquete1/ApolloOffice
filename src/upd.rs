use crate::app::Ax;
use crate::db::now;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

mod channel;
pub(crate) use channel::key as trusted_public_key;
mod distribution;
#[cfg(any(windows, target_os = "linux"))]
pub(crate) use distribution::match_installations;
mod native;
mod proof;
pub(crate) use proof::{boot, register};
#[cfg(any(windows, target_os = "linux"))]
pub(crate) use proof::{inspect_installed, InstalledRelease};
mod storage;
use channel::channel;
#[cfg(test)]
use channel::trusted_channel_inputs;

pub(crate) fn release_identity() -> Result<Value, String> {
    native::identity()
}

pub(crate) fn release_manifest(
    directory: &Path,
    version: &str,
    commit: &str,
    verify: bool,
) -> Result<Value, String> {
    distribution::manifest(directory, version, commit, verify)
}

/// Never substitute an x64 executable for an unknown architecture.
pub const fn asset() -> &'static str {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        distribution::WINDOWS
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        distribution::LINUX
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        "apollo-office-windows-arm64.exe"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "apollo-office-linux-arm64"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "apollo-office-macos-arm64"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "apollo-office-macos-x64"
    } else {
        "unsupported"
    }
}

static CK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const MAX_UPDATE_BYTES: usize = 128 * 1024 * 1024;

fn release_version(value: &str) -> Result<semver::Version, semver::Error> {
    semver::Version::parse(value.strip_prefix('v').unwrap_or(value))
}

/// Rejects malformed versions and compares SemVer precedence, not build metadata.
pub fn newer(a: &str, b: &str) -> bool {
    match (release_version(a), release_version(b)) {
        (Ok(a), Ok(b)) => a.cmp_precedence(&b).is_gt(),
        _ => false,
    }
}

fn manifest_version(manifest: &Value) -> Result<String, String> {
    let version = manifest["v"]
        .as_str()
        .ok_or("signed manifest has no release version")?;
    release_version(version).map_err(|_| "invalid release version in signed manifest")?;
    Ok(version.to_string())
}

/// Confirms that the executable directory allows atomic replacement.
fn writable(me: &Path) -> bool {
    let Some(d) = me.parent() else { return false };
    storage::Temporary::create(d)
        .and_then(|(probe, file)| {
            drop(file);
            probe.discard()
        })
        .is_ok()
}

/// Verifies the exact manifest bytes against the pinned fork signing key.
pub fn check_sig(pk: &str, body: &[u8], sig: &str) -> Result<Value, String> {
    let k: [u8; 32] = hex::decode(pk)
        .map_err(|_| "key")?
        .try_into()
        .map_err(|_| "key")?;
    let vk = verification_key(&k)?;
    if body.is_empty() || body.len() > 128 * 1024 || sig.len() > 4096 {
        return Err("invalid signed update size".into());
    }
    let encoded = sig
        .strip_suffix("\r\n")
        .or_else(|| sig.strip_suffix('\n'))
        .unwrap_or(sig);
    let sb = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| "broken signature")?;
    let s = Signature::from_slice(&sb).map_err(|_| "broken signature")?;
    vk.verify_strict(body, &s)
        .map_err(|_| "invalid signature on update manifest")?;
    let text = std::str::from_utf8(body).map_err(|_| "invalid update manifest encoding")?;
    crate::codex_usage::unique_json(text)
        .map_err(|_| "ambiguous or unreadable update manifest".into())
}

fn verification_key(raw: &[u8; 32]) -> Result<VerifyingKey, String> {
    let key = VerifyingKey::from_bytes(raw).map_err(|_| "Invalid fork signing key")?;
    if key.is_weak() {
        return Err("Invalid fork signing key".into());
    }
    Ok(key)
}

/// Transactional read-modify-write of the update state. A failed read, a
/// non-object or duplicate-key state, an ignored write or a readback that
/// differs all abort without committing, so the signed staging receipt is
/// never erased and never reported as stored when it was not.
fn update_state_rmw(
    db: &crate::db::Db,
    f: impl FnOnce(&mut serde_json::Map<String, Value>),
) -> rusqlite::Result<()> {
    try_update_state_rmw(db, |fields| {
        f(fields);
        Ok(())
    })
}

fn try_update_state_rmw(
    db: &crate::db::Db,
    f: impl FnOnce(&mut serde_json::Map<String, Value>) -> rusqlite::Result<()>,
) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let mut connection = db.0.lock().unwrap();
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let raw: Option<String> = tx
        .query_row("select v from kv where k='upd'", [], |row| row.get(0))
        .optional()?;
    let mut state = match raw {
        Some(raw) => {
            crate::codex_usage::unique_json(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?
        }
        None => json!({}),
    };
    f(state.as_object_mut().ok_or(rusqlite::Error::InvalidQuery)?)?;
    let encoded = state.to_string();
    let changed = tx.execute(
        "insert into kv(k,v) values('upd',?) on conflict(k) do update set v=excluded.v",
        [&encoded],
    )?;
    let stored: Option<String> = tx
        .query_row("select v from kv where k='upd'", [], |row| row.get(0))
        .optional()?;
    if changed != 1 || stored.as_deref() != Some(encoded.as_str()) {
        return Err(rusqlite::Error::StatementChangedRows(changed));
    }
    tx.commit()
}

fn st(a: &Ax, f: impl FnOnce(&mut Value)) -> Result<(), String> {
    update_state_rmw(&a.db, |fields| {
        let mut v = Value::Object(std::mem::take(fields));
        f(&mut v);
        if let Value::Object(map) = v {
            *fields = map;
        }
    })
    .map_err(|e| format!("update state write failed: {e}"))
}

// Pin both the greatest authenticated version and its exact bytes before
// downloading executables. A failed transfer cannot reactivate an older stage.
fn observe_manifest(db: &crate::db::Db, version: &str, body: &[u8]) -> Result<String, String> {
    let hash = hex::encode(Sha256::digest(body));
    let observed = release_version(version).map_err(|_| "invalid update version")?;
    try_update_state_rmw(db, |fields| {
        let invalid = rusqlite::Error::InvalidQuery;
        for key in ["ready", "latest"] {
            if let Some(prior) = fields.get(key) {
                let prior = prior
                    .as_str()
                    .and_then(|v| release_version(v).ok())
                    .ok_or(rusqlite::Error::InvalidQuery)?;
                if observed.cmp_precedence(&prior).is_lt() {
                    return Err(invalid);
                }
            }
        }
        if let Some(digest) = fields.get("latest_manifest_sha256") {
            let Some(latest) = fields.get("latest").and_then(Value::as_str) else {
                return Err(invalid);
            };
            if !digest.as_str().is_some_and(valid_sha256)
                || (!newer(version, latest) && (version != latest || digest != &hash))
            {
                return Err(invalid);
            }
        }
        fields.insert("latest".to_owned(), json!(version));
        fields.insert("latest_manifest_sha256".to_owned(), json!(hash));
        Ok(())
    })
    .map_err(|_| "cannot accept stale, inconsistent or unrecorded update metadata")?;
    Ok(hash)
}

fn persist_staged_receipt(db: &crate::db::Db, receipt: &Value) -> rusqlite::Result<()> {
    let proof = receipt
        .as_object()
        .ok_or(rusqlite::Error::InvalidQuery)?
        .clone();
    try_update_state_rmw(db, |fields| {
        if fields.get("latest_manifest_sha256") != proof.get("latest_manifest_sha256")
            || fields.get("latest") != proof.get("ready")
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        fields.extend(proof);
        Ok(())
    })
}

fn channel_id(url: &str, key: &str) -> String {
    hex::encode(Sha256::digest(format!("{url}\n{key}").as_bytes()))
}

pub fn configured() -> bool {
    channel().is_ok()
}

pub fn on(a: &Ax) -> bool {
    automatic_enabled(&a.db) && configured()
}

pub fn info(a: &Ax) -> Value {
    let mut v = a.db.try_kg_strict("upd").ok().flatten().unwrap_or_default();
    if !v.is_object() {
        v = json!({});
    }
    // The signed staging proof is internal, not dashboard state.
    if let Some(fields) = v.as_object_mut() {
        fields.remove("manifest_body");
        fields.remove("manifest_sig");
    }
    v["configured"] = json!(configured());
    v["auto"] = json!(on(a));
    v
}

/// Compares the GitHub source branch with the latest published GitHub fork
/// release. This is informational only: no code download or executable stage.
fn main_comparison(main: &Value, release: &Value, compare: &Value) -> Result<Value, String> {
    let head = main["sha"]
        .as_str()
        .filter(|sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("GitHub devolveu um SHA inválido para a main")?;
    let tag = release["tag"]
        .as_str()
        .filter(|tag| {
            tag.strip_prefix("fork-v").is_some_and(|version| {
                version.split('.').count() == 3
                    && version
                        .split('.')
                        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            })
        })
        .ok_or("A última release GitHub não pertence ao canal de versões deste fork")?;
    let ahead = compare["ahead_by"]
        .as_u64()
        .filter(|v| *v <= 100_000)
        .ok_or("Comparação GitHub sem contagem válida")?;
    let behind = compare["behind_by"]
        .as_u64()
        .filter(|v| *v <= 100_000)
        .ok_or("Comparação GitHub sem contagem válida")?;
    let status = compare["status"]
        .as_str()
        .filter(|s| matches!(*s, "ahead" | "behind" | "identical" | "diverged"))
        .ok_or("Comparação GitHub sem estado válido")?;
    Ok(json!({
        "sha": head,
        "tag": tag,
        "ahead": ahead,
        "behind": behind,
        "status": status,
        "source": "croquete1/ApolloOffice:main",
        "installable": false
    }))
}

/// Checks the code on main separately from the signed binary release channel.
/// Never presents a source commit as a verified, installable binary.
pub async fn check_main() -> Result<Value, String> {
    let main = crate::sh::ghj(
        &[
            "api",
            "repos/croquete1/ApolloOffice/branches/main",
            "--jq",
            "{sha: .commit.sha}",
        ],
        45,
    )
    .await?;
    let release = crate::sh::ghj(
        &[
            "api",
            "repos/croquete1/ApolloOffice/releases/latest",
            "--jq",
            "{tag: .tag_name}",
        ],
        45,
    )
    .await?;
    let tag = release["tag"]
        .as_str()
        .ok_or("A release GitHub não tem tag")?;
    if !tag.starts_with("fork-v")
        || tag["fork-v".len()..].split('.').count() != 3
        || !tag["fork-v".len()..]
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err("Tag da release GitHub inesperada".into());
    }
    let head = main["sha"]
        .as_str()
        .filter(|sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("GitHub devolveu um SHA inválido para a main")?;
    // Pin comparison to the validated commit. The compare response has no
    // `head_commit` field, and a moving branch could otherwise race this check.
    let endpoint = format!("repos/croquete1/ApolloOffice/compare/{tag}...{head}");
    let compare = crate::sh::ghj(
        &[
            "api",
            &endpoint,
            "--jq",
            "{status: .status, ahead_by: .ahead_by, behind_by: .behind_by}",
        ],
        60,
    )
    .await?;
    main_comparison(&main, &release, &compare)
}

/// Downloads a bounded asset, including when Content-Length is absent.
fn write_synced_update(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    storage::replace(path, bytes)
}

/// Stages only a signed, integrity-checked update for this installation.
pub async fn check(a: &Ax) -> Result<Value, String> {
    let _g = CK.lock().await;
    // No network access or staged binary mutation without an explicit
    // independently signed channel for this fork.
    if a.restart.lock().unwrap().is_some() {
        return Err("update already committed".into());
    }
    if asset() == "unsupported" {
        return Err("unsupported update target".into());
    }
    let mut source = channel()?;
    let cid = source.id();
    let private = source.offline()
        || a.coordinator.is_some()
        || proof::required(&a.dd).map_err(|_| "cannot confirm installation policy")?;
    let r: Result<Value, String> = async {
        source.inventory()?;
        let body = source.get(distribution::INDEX, 128 * 1024).await?;
        let sig_bytes = source.get(distribution::SIGNATURE, 4 * 1024).await?;
        let sig = String::from_utf8(sig_bytes).map_err(|_| "invalid signature encoding")?;
        let m = check_sig(&source.key, &body, &sig)?;
        let v = manifest_version(&m)?;
        source.bind(&v)?;
        let paired = distribution::paired(&m, private)?;
        let want = m["files"][asset()]
            .as_str()
            .filter(|v| valid_sha256(v))
            .ok_or("no valid build for this system in the release")?
            .to_owned();
        if rejected(&a.dd, &want).map_err(|_| "cannot verify failed release history")? {
            return Err("this release previously failed its health check".into());
        }
        let fingerprint = observe_manifest(&a.db, &v, &body)?;
        if !newer(&v, crate::app::V) {
            return Ok(json!({"latest": v, "new": false}));
        }
        if paired {
            let other = distribution::partner(asset())?;
            let counterpart = source.get(other, MAX_UPDATE_BYTES).await?;
            distribution::verify_asset(&m, other, &counterpart, true)?;
        }
        let bin = source.get(asset(), MAX_UPDATE_BYTES).await?;
        source.inventory()?;
        distribution::verify_asset(&m, asset(), &bin, private)?;
        let f = staged(a);
        write_synced_update(&f, &bin).map_err(|_| "update staging unavailable")?;
        if !staged_file_matches(&f, &want).map_err(|_| "staged file could not be confirmed")? {
            return Err("staged file checksum mismatch".into());
        }
        let receipt = json!({
            "ready":v,"sha":want,"channel":cid,"latest_manifest_sha256":fingerprint,
            "manifest_body":base64::engine::general_purpose::STANDARD.encode(&body),
            "manifest_sig":sig
        });
        persist_staged_receipt(&a.db, &receipt).map_err(|_| "staging receipt not saved")?;
        a.say(
            "submit",
            &format!("update {v} downloaded, it installs once the running jobs are done"),
            None,
        );
        Ok(json!({"latest": v, "new": true}))
    }
    .await;
    if let Err(e) = st(a, |x| {
        x["t"] = json!(now());
        x["err"] = json!(r.as_ref().err().cloned().unwrap_or_default());
    }) {
        eprintln!("update check status not recorded: {e}");
        a.say(
            "watcher",
            &format!("update check status not recorded: {e}"),
            None,
        );
    }
    r
}

pub fn staged(a: &Ax) -> PathBuf {
    a.dd.join(if cfg!(windows) {
        "update.exe"
    } else {
        "update.bin"
    })
}

fn signed_manifest(state: &Value, key: &str) -> Result<(Value, Vec<u8>), String> {
    let encoded = state["manifest_body"]
        .as_str()
        .filter(|s| s.len() <= 4 * (128 * 1024_usize).div_ceil(3))
        .ok_or("staged signed manifest missing or oversized")?;
    let signature = state["manifest_sig"]
        .as_str()
        .filter(|s| s.len() <= 4 * 1024)
        .ok_or("staged manifest signature missing or oversized")?;
    let body = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| "invalid staged manifest encoding")?;
    if body.len() > 128 * 1024 {
        return Err("staged manifest exceeds size limit".into());
    }
    let manifest = check_sig(key, &body, signature)?;
    Ok((manifest, body))
}

// A cached checksum is not itself an authenticated update manifest.
// Legacy staging records without signed proof must be downloaded again.
fn staged_manifest(
    state: &Value,
    channel_id: &str,
    key: &str,
    current: &str,
    target: &str,
    private: bool,
) -> Result<Value, String> {
    if target == "unsupported" || state["channel"].as_str() != Some(channel_id) {
        return Err("staged update belongs to another channel or target".into());
    }
    let (manifest, body) = signed_manifest(state, key)?;
    let version = manifest_version(&manifest)?;
    if state["ready"].as_str() != Some(version.as_str()) || !newer(&version, current) {
        return Err("staged manifest version does not authorize this update".into());
    }
    let checksum = manifest["files"][target]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("missing or invalid signed update checksum")?;
    if state["sha"].as_str() != Some(checksum) {
        return Err("cached checksum differs from signed manifest".into());
    }
    let paired = distribution::paired(&manifest, private)?;
    if (paired && (state.get("latest").is_none() || state.get("latest_manifest_sha256").is_none()))
        || state.get("latest").is_some_and(|v| v != &version)
        || state
            .get("latest_manifest_sha256")
            .is_some_and(|v| v != &hex::encode(Sha256::digest(&body)))
    {
        return Err("staged manifest superseded or inconsistent".into());
    }
    Ok(manifest)
}

#[cfg(test)]
fn staged_checksum(
    state: &Value,
    url: &str,
    key: &str,
    current: &str,
    target: &str,
) -> Result<String, String> {
    let m = staged_manifest(state, &channel_id(url, key), key, current, target, false)?;
    Ok(m["files"][target].as_str().unwrap().to_owned())
}

#[derive(Clone, Copy)]
pub(crate) struct InstallRequest {
    manual: bool,
    evidence: [u8; 32],
}

impl InstallRequest {
    #[cfg(test)]
    pub(crate) fn fixture(manual: bool) -> Self {
        Self {
            manual,
            evidence: [1; 32],
        }
    }

    fn authorized(&self, a: &Ax) -> bool {
        if self.manual {
            manually_paused(a) && matches!(a.db.try_kg_strict("man"), Ok(Some(Value::Bool(true))))
        } else {
            automatic_enabled(&a.db)
        }
    }

    fn confirms(&self, a: &Ax, stage: &VerifiedStage) -> bool {
        self.evidence == stage.evidence && self.authorized(a)
    }
}

fn automatic_enabled(db: &crate::db::Db) -> bool {
    matches!(db.try_kg_strict("set"),Ok(Some(settings)) if crate::app::valid_settings(&settings) && settings["updates"]==true)
}

// Only authenticated identity is pinned across shutdown. Status timestamps
// and error diagnostics do not identify a release.
fn evidence(state: &Value) -> [u8; 32] {
    Sha256::digest(
        json!([
            state["channel"],
            state["manifest_body"],
            state["manifest_sig"]
        ])
        .to_string(),
    )
    .into()
}

struct VerifiedStage {
    evidence: [u8; 32],
    version: String,
    bin: Vec<u8>,
    proof: Option<proof::Proof>,
}

fn verified_stage(a: &Ax) -> Result<VerifiedStage, String> {
    let source = channel()?;
    let private = source.offline()
        || a.coordinator.is_some()
        || proof::required(&a.dd).map_err(|_| "cannot confirm installation policy")?;
    let state =
        a.db.try_kg_strict("upd")
            .map_err(|_| "invalid update state")?
            .ok_or("no staged update")?;
    let m = staged_manifest(
        &state,
        &source.id(),
        &source.key,
        crate::app::V,
        asset(),
        private,
    )?;
    source.bind(&manifest_version(&m)?)?;
    if rejected(
        &a.dd,
        m["files"][asset()]
            .as_str()
            .ok_or("invalid staged checksum")?,
    )
    .map_err(|_| "cannot verify failed release history")?
    {
        return Err("staged release previously failed its health check".into());
    }
    let bin = storage::open(&staged(a))
        .and_then(|f| read_bounded_update(f, MAX_UPDATE_BYTES))
        .map_err(|_| "staged file unavailable")?;
    distribution::verify_asset(&m, asset(), &bin, private)?;
    let proof = if distribution::paired(&m, private)? {
        proof::installed(&a.dd, &a.me).map_err(|_| "previous signed release is not registered")?;
        Some(proof::Proof::from_state(&state))
    } else {
        None
    };
    Ok(VerifiedStage {
        bin,
        proof,
        evidence: evidence(&state),
        version: manifest_version(&m)?,
    })
}

fn valid_staged_size(size: u64) -> bool {
    (1..=MAX_UPDATE_BYTES as u64).contains(&size)
}

fn staged_file_matches(path: &Path, checksum: &str) -> std::io::Result<bool> {
    let file = storage::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || !valid_staged_size(meta.len()) {
        return Ok(false);
    }
    let mut reader = file.take(MAX_UPDATE_BYTES as u64 + 1);
    let mut digest = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        digest.update(&buf[..n]);
    }
    Ok(total == meta.len()
        && valid_staged_size(total)
        && hex::encode(digest.finalize()) == checksum)
}

/// Checks that the staged update is still authorized by the trusted signer.
pub fn ready(a: &Ax) -> bool {
    verified_stage(a).is_ok()
}

/// Reports whether no admitted job, merge, or machine setup is still running.
pub fn idle(a: &Ax) -> bool {
    // Release each mutex before checking the SQLite state: workers may lock
    // these structures in a different order.
    if !a.act.lock().unwrap().is_empty() {
        return false;
    }
    if !a.lk.lock().unwrap().is_empty() {
        return false;
    }
    if !a.merge_in_progress.lock().unwrap().is_empty() {
        return false;
    }
    if !a.vtk.lock().unwrap().is_empty() {
        return false;
    }
    if !a.cache_maintenance.lock().unwrap().is_empty() {
        return false;
    }
    if !a.host_setup.lock().unwrap().is_empty() {
        return false;
    }
    if !a.host_ing.lock().unwrap().is_empty() {
        return false;
    }
    // A queued 'submit' row may be retried after a machine error. Only
    // admitted work (act/lk) can prevent shutdown in that state.
    // A failed inventory read is not proof that the office is idle.
    matches!(
        a.db.try_n(
            "select count(*) from jobs where st in ('hunt','repro','fix','ci','review','gate')",
            crate::pa![],
        ),
        Ok(0)
    )
}

/// Requires the explicit Pause office switch for manual installation.
pub fn manually_paused(a: &Ax) -> bool {
    a.lv.lock().unwrap().o.man
}

/// Watches the signed channel and drains jobs before a safe idle restart.
pub fn spawn(a: Ax) {
    // Start the watcher whenever a trusted channel exists: the user's
    // automatic-updates switch may be enabled later without restarting.
    if !configured() {
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            if on(&a) {
                let _ = check(&a).await;
            }
            for _ in 0..(6 * 60) {
                tokio::time::sleep(Duration::from_secs(60)).await;
                if !on(&a) || !ready(&a) || !writable(&a.me) {
                    cancel_watcher_drain(&a);
                    continue;
                }
                if request_drain(&a) {
                    a.say(
                        "submit",
                        "update ready: finishing running jobs, then restarting",
                        None,
                    );
                }
                if apply(&a, false) {
                    return;
                }
            }
        }
    });
}

/// Reserves the update drain under the work-admission lock.
/// A failed manual request never clears a drain owned by the automatic watcher.
fn request_drain(a: &Ax) -> bool {
    let _transition = a.update_transition.lock().unwrap();
    !a.drain.swap(true, std::sync::atomic::Ordering::SeqCst)
}

/// Releases a watcher-owned drain when automatic updates are turned off.
/// A committed restart is never cancelled while shutdown is in progress.
fn cancel_watcher_drain(a: &Ax) {
    let _transition = a.update_transition.lock().unwrap();
    if a.restart.lock().unwrap().is_none() {
        a.drain.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Prevents new jobs and merges atomically with the final idle decision.
/// The manual path additionally requires an explicit operator pause.
fn reserve_install(a: &Ax, request: InstallRequest) -> bool {
    let _transition = a.update_transition.lock().unwrap();
    if a.restart.lock().unwrap().is_some() || !request.authorized(a) || !idle(a) {
        return false;
    }
    // Do not allow drain cancellation between claiming the update and shutdown.
    a.drain.store(true, std::sync::atomic::Ordering::SeqCst);
    *a.restart.lock().unwrap() = Some(request);
    true
}

/// Only an authenticated, verified, idle update can request process replacement.
pub fn apply(a: &Ax, manual: bool) -> bool {
    let Ok(_check) = CK.try_lock() else {
        return false;
    };
    let Ok(stage) = verified_stage(a) else {
        return false;
    };
    let request = InstallRequest {
        manual,
        evidence: stage.evidence,
    };
    if !writable(&a.me) || !reserve_install(a, request) {
        return false;
    }
    let v = stage.version;
    a.say(
        "submit",
        &format!("installing update {} -> {v}, restarting", crate::app::V),
        None,
    );
    a.quit.notify_waiters();
    true
}

fn read_bounded_update(reader: impl Read, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut bin = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bin)?;
    if bin.is_empty() || bin.len() > limit {
        return Err(std::io::Error::other(
            "staged update size outside allowed bounds",
        ));
    }
    Ok(bin)
}

fn create_recovery_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(windows)]
    crate::windows_storage::prepare(&std::path::absolute(path)?, true)
}

/// Retain a consistent logical SQLite snapshot before replacing an executable.
/// The directory is new and private; never overwrite an earlier recovery copy.
fn backup_update_database(a: &Ax) -> std::io::Result<PathBuf> {
    let dir = a.dd.join(format!(
        "update-backup-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    create_recovery_dir(&dir)?;
    let path = dir.join("office.db");
    let name = path
        .to_str()
        .ok_or_else(|| std::io::Error::other("backup path is not UTF-8"))?;
    let c =
        a.db.0
            .lock()
            .map_err(|_| std::io::Error::other("database lock unavailable"))?;
    let version: i64 = c
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(std::io::Error::other)?;
    c.execute("VACUUM INTO ?1", [name])
        .map_err(std::io::Error::other)?;
    let check = crate::db::security::open(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let integrity: String = check
        .query_row("pragma quick_check", [], |r| r.get(0))
        .map_err(std::io::Error::other)?;
    let copied_version: i64 = check
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(std::io::Error::other)?;
    if integrity != "ok" || copied_version != version {
        return Err(std::io::Error::other("database backup validation failed"));
    }
    drop(check);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)?
        .sync_all()?;
    #[cfg(unix)]
    {
        std::fs::File::open(&dir)?.sync_all()?;
        std::fs::File::open(&a.dd)?.sync_all()?;
    }
    Ok(path)
}

// Recovery receipts detect incomplete copies and accidental corruption. They
// are local checksums, not release signatures or proof of authenticity.
fn recovery_executable(dir: &Path) -> PathBuf {
    dir.join(if cfg!(windows) {
        "office.exe"
    } else {
        "office"
    })
}

fn recovery_hash(path: &Path) -> std::io::Result<String> {
    if !std::fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(std::io::Error::other("recovery file is not a regular file"));
    }
    let mut file = storage::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}

fn recovery_receipt(dir: &Path) -> std::io::Result<Value> {
    storage::directory(dir)?;
    let database = dir.join("office.db");
    let executable = recovery_executable(dir);
    // A logical snapshot is self-contained; never accept external journals.
    for suffix in ["office.db-wal", "office.db-shm", "office.db-journal"] {
        match std::fs::symlink_metadata(dir.join(suffix)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
            Ok(_) => return Err(std::io::Error::other("recovery database has sidecars")),
        }
    }
    let db_hash = recovery_hash(&database)?;
    let executable_hash = recovery_hash(&executable)?;
    let c = crate::db::security::open(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let integrity: String = c
        .query_row("pragma quick_check", [], |row| row.get(0))
        .map_err(std::io::Error::other)?;
    let version: i64 = c
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(std::io::Error::other)?;
    if integrity != "ok" {
        return Err(std::io::Error::other("recovery database integrity failed"));
    }
    Ok(json!({
        "format": 1,
        "asset": asset(),
        "schema": version,
        "database_sha256": db_hash,
        "executable_sha256": executable_hash
    }))
}

fn write_recovery_receipt(dir: &Path) -> std::io::Result<()> {
    let receipt = recovery_receipt(dir)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join("recovery.json"))?;
    file.write_all(receipt.to_string().as_bytes())?;
    file.sync_all()?;
    Ok(())
}

fn read_recovery_receipt(dir: &Path) -> std::io::Result<Value> {
    storage::directory(dir)?;
    let path = dir.join("recovery.json");
    if !std::fs::symlink_metadata(&path)?.file_type().is_file() {
        return Err(std::io::Error::other("invalid recovery receipt file"));
    }
    let bytes = read_bounded_update(storage::open(&path)?, 16 * 1024)?;
    let raw = std::str::from_utf8(&bytes).map_err(std::io::Error::other)?;
    let expected = crate::codex_usage::unique_json(raw).map_err(std::io::Error::other)?;
    if expected != recovery_receipt(dir)? {
        return Err(std::io::Error::other("recovery receipt mismatch"));
    }
    Ok(expected)
}

// Export only into a new directory. No live database, executable, or
// credentials are replaced; the operator can inspect the restored pair first.
pub fn export_recovery(source: &Path, destination: &Path) -> std::io::Result<()> {
    let expected = read_recovery_receipt(source)?;
    let signed = proof::previous(source, false)?;
    create_recovery_dir(destination)?;
    for (from, to) in [
        (source.join("office.db"), destination.join("office.db")),
        (
            recovery_executable(source),
            recovery_executable(destination),
        ),
    ] {
        let mut input = storage::open(&from)?;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&to)?;
        std::io::copy(&mut input, &mut output)?;
        output.set_permissions(input.metadata()?.permissions())?;
        output.sync_all()?;
    }
    if expected != recovery_receipt(destination)? {
        return Err(std::io::Error::other("exported recovery pair mismatch"));
    }
    if let Some(signed) = signed {
        signed.activate(destination)?;
        proof::previous(destination, true)?;
    }
    write_recovery_receipt(destination)?;
    #[cfg(unix)]
    {
        std::fs::File::open(destination)?.sync_all()?;
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

// Pending-install marker. Written durably before the executable is replaced
// and removed only after the new executable confirms health on startup, before
// any worker or external effect can run. A start that cannot confirm health
// restores the recovery pair in place; a remaining marker on a second start
// means the previous attempt died before confirmation.
const PENDING_INSTALL: &str = "update-pending.json";

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn valid_recovery_name(name: &str) -> bool {
    name.strip_prefix("update-backup-").is_some_and(|hex| {
        hex.len() == 32
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Debug, Clone, PartialEq)]
struct PendingInstall {
    recovery: String,
    from: String,
    executable_sha256: String,
    starts: u64,
}

impl PendingInstall {
    fn to_json(&self) -> Value {
        json!({
            "format": 1,
            "recovery": self.recovery,
            "from": self.from,
            "executable_sha256": self.executable_sha256,
            "starts": self.starts
        })
    }

    fn parse(raw: &str) -> std::io::Result<PendingInstall> {
        let invalid = || std::io::Error::other("invalid pending update marker");
        let value = crate::codex_usage::unique_json(raw).map_err(|_| invalid())?;
        let object = value.as_object().ok_or_else(invalid)?;
        if object.len() != 5 || object.get("format") != Some(&json!(1)) {
            return Err(invalid());
        }
        let text = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(invalid)
        };
        let pending = PendingInstall {
            recovery: text("recovery")?,
            from: text("from")?,
            executable_sha256: text("executable_sha256")?,
            starts: object
                .get("starts")
                .and_then(Value::as_u64)
                .ok_or_else(invalid)?,
        };
        if !valid_recovery_name(&pending.recovery)
            || !valid_sha256(&pending.executable_sha256)
            || pending.from.is_empty()
            || pending.from.len() > 64
            || pending.starts > 1
        {
            return Err(invalid());
        }
        Ok(pending)
    }
}

fn read_pending_install(dd: &Path) -> std::io::Result<Option<PendingInstall>> {
    let path = dd.join(PENDING_INSTALL);
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(std::io::Error::other("invalid pending update marker file"))
        }
        Ok(_) => {}
    }
    let bytes = read_bounded_update(storage::open(&path)?, 4 * 1024)?;
    let raw = std::str::from_utf8(&bytes).map_err(std::io::Error::other)?;
    PendingInstall::parse(raw).map(Some)
}

// Atomic replace with readback: a marker that cannot be confirmed durably
// must stop the caller before the executable changes or workers start.
fn write_pending_install(dd: &Path, pending: &PendingInstall) -> std::io::Result<()> {
    storage::replace(
        &dd.join(PENDING_INSTALL),
        pending.to_json().to_string().as_bytes(),
    )?;
    if read_pending_install(dd)?.as_ref() != Some(pending) {
        return Err(std::io::Error::other(
            "pending update marker readback failed",
        ));
    }
    Ok(())
}

fn remove_pending_install(dd: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(dd.join(PENDING_INSTALL)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    sync_dir(dd)?;
    match std::fs::symlink_metadata(dd.join(PENDING_INSTALL)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(std::io::Error::other("pending update marker still present")),
    }
}

#[derive(Debug, PartialEq)]
pub enum StartupUpdate {
    /// No unconfirmed installation; start normally.
    Normal,
    /// First start of a newly installed executable; confirm health before
    /// starting workers, otherwise roll back in place.
    Pending,
    /// An earlier start of the installed executable did not confirm health.
    RollBack,
}

/// Classify the start while holding the data-directory lock and before the
/// database is opened. Fails closed on any marker or executable it cannot
/// attribute to the recorded installation.
pub fn begin_startup(dd: &Path, me: &Path) -> std::io::Result<StartupUpdate> {
    let Some(mut pending) = read_pending_install(dd)? else {
        return Ok(StartupUpdate::Normal);
    };
    let current = recovery_hash(me)?;
    if current == pending.executable_sha256 {
        if pending.starts >= 1 {
            return Ok(StartupUpdate::RollBack);
        }
        pending.starts = 1;
        write_pending_install(dd, &pending)?;
        return Ok(StartupUpdate::Pending);
    }
    let recovery = dd.join(&pending.recovery);
    let receipt = read_recovery_receipt(&recovery)?;
    if receipt["executable_sha256"].as_str() == Some(current.as_str()) {
        if pending.starts != 0 {
            // The new executable may have migrated the database before dying.
            // Restoring only the executable does not prove a safe rollback.
            return Ok(StartupUpdate::RollBack);
        }
        // Replacement or launch failed before the new executable started.
        proof::previous(&recovery, proof::required(dd)?)?;
        remember_failure(dd, &pending.executable_sha256)?;
        remove_pending_install(dd)?;
        eprintln!("unconfirmed update did not take effect; marker cleared");
        return Ok(StartupUpdate::Normal);
    }
    Err(std::io::Error::other(
        "executable matches neither the pending update nor its recovery pair; \
         refusing to start (use recover-update)",
    ))
}

/// Health confirmation for a pending installation. Called after the database
/// opened and migrated, job recovery succeeded and the listener is bound, but
/// before workers, schedulers or the updater start.
pub fn confirm_install(a: &Ax) -> std::io::Result<()> {
    let pending = read_pending_install(&a.dd)?
        .ok_or_else(|| std::io::Error::other("no pending update to confirm"))?;
    if pending.starts != 1 || recovery_hash(&a.me)? != pending.executable_sha256 {
        return Err(std::io::Error::other(
            "pending update does not match this start",
        ));
    }
    let receipt = read_recovery_receipt(&a.dd.join(&pending.recovery))?;
    let signed = proof::candidate(&a.dd, &a.me, &pending, true)?;
    proof::previous(&a.dd.join(&pending.recovery), signed.is_some())?;
    let snapshot_schema = receipt["schema"]
        .as_i64()
        .ok_or_else(|| std::io::Error::other("invalid recovery schema"))?;
    {
        let c =
            a.db.0
                .lock()
                .map_err(|_| std::io::Error::other("database lock unavailable"))?;
        let integrity: String = c
            .query_row("pragma quick_check", [], |r| r.get(0))
            .map_err(std::io::Error::other)?;
        let schema: i64 = c
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(std::io::Error::other)?;
        if integrity != "ok" {
            return Err(std::io::Error::other("database integrity check failed"));
        }
        if schema < snapshot_schema {
            return Err(std::io::Error::other(
                "database schema is older than the pre-update snapshot",
            ));
        }
    }
    let record = json!({
        "version": crate::app::V,
        "from": pending.from,
        "executable_sha256": pending.executable_sha256,
        "recovery": pending.recovery,
        "at": now()
    });
    a.db.try_ks("upd_confirmed", &record)
        .map_err(std::io::Error::other)?;
    if a.db.kg("upd_confirmed") != record {
        return Err(std::io::Error::other("health confirmation readback failed"));
    }
    if let Some(signed) = signed {
        signed.activate(&a.dd)?;
        proof::installed(&a.dd, &a.me)?;
    }
    remove_pending_install(&a.dd)
}

const REJECTED: &str = "update-rejected.json";

fn failure_record(dd: &Path) -> std::io::Result<Option<(String, bool)>> {
    let path = dd.join(REJECTED);
    let file = match storage::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let invalid = || std::io::Error::other("invalid failed update identity");
    let bytes = read_bounded_update(file, 256)?;
    let raw = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
    let record = crate::codex_usage::unique_json(raw).map_err(|_| invalid())?;
    let sha = record["sha256"]
        .as_str()
        .filter(|v| valid_sha256(v))
        .ok_or_else(invalid)?;
    let pause = record["pause_required"].as_bool().ok_or_else(invalid)?;
    if record.as_object().map(|m| m.len()) != Some(2) {
        return Err(invalid());
    }
    Ok(Some((sha.to_owned(), pause)))
}

fn write_failure(dd: &Path, sha: &str, pause: bool) -> std::io::Result<()> {
    let record = json!({"sha256":sha,"pause_required":pause});
    storage::replace(&dd.join(REJECTED), record.to_string().as_bytes())?;
    if failure_record(dd)? != Some((sha.to_owned(), pause)) {
        return Err(std::io::Error::other("failed update not recorded"));
    }
    Ok(())
}

fn remember_failure(dd: &Path, sha: &str) -> std::io::Result<()> {
    write_failure(dd, sha, true)
}

fn rejected(dd: &Path, sha: &str) -> std::io::Result<bool> {
    Ok(failure_record(dd)?.is_some_and(|(failed, _)| failed == sha))
}

// A failed automatic update may restore an office that used to be active.
// Persist the pause before App::new reads any live controls or a worker starts.
pub(crate) fn hold_recovered_office(dd: &Path, db: &crate::db::Db) -> std::io::Result<()> {
    if let Some((sha, true)) = failure_record(dd)? {
        db.try_ks("man", &json!(true))
            .map_err(std::io::Error::other)?;
        write_failure(dd, &sha, false)?;
        eprintln!("update recovery verified; office remains paused until manually resumed");
    }
    Ok(())
}

/// Restore the verified recovery pair in place after a failed or unconfirmed
/// start. The caller holds the data-directory lock and no database handle.
/// The failed database (with sidecars) is moved aside, never deleted. Each
/// step is idempotent, so an interrupted rollback resumes on the next start.
pub fn rollback_in_place(dd: &Path, me: &Path) -> std::io::Result<PathBuf> {
    let pending = read_pending_install(dd)?
        .ok_or_else(|| std::io::Error::other("no pending update to roll back"))?;
    let recovery = dd.join(&pending.recovery);
    let receipt = read_recovery_receipt(&recovery)?;
    if receipt["asset"].as_str() != Some(asset()) {
        return Err(std::io::Error::other(
            "recovery pair is for another platform",
        ));
    }
    let previous_sha = receipt["executable_sha256"]
        .as_str()
        .ok_or_else(|| std::io::Error::other("invalid recovery receipt"))?
        .to_string();
    let current = recovery_hash(me)?;
    if current != pending.executable_sha256 && current != previous_sha {
        return Err(std::io::Error::other(
            "executable matches neither the pending update nor its recovery pair",
        ));
    }
    // Prepare and verify both private copies before disturbing live data.
    let signed = proof::previous(&recovery, proof::required(dd)?)?;
    if signed.is_some() {
        storage::installed(me)?;
    }
    let database_sha = receipt["database_sha256"]
        .as_str()
        .ok_or_else(|| std::io::Error::other("invalid database hash"))?;
    let database = storage::checked_copy(&recovery.join("office.db"), dd, database_sha)?;
    let binary = if current != previous_sha {
        Some(storage::checked_copy(
            &recovery_executable(&recovery),
            storage::parent(me)?,
            &previous_sha,
        )?)
    } else {
        None
    };
    let names = [
        "office.db",
        "office.db-wal",
        "office.db-shm",
        "office.db-journal",
    ];
    for name in names {
        storage::available(&dd.join(name))?;
    }
    let failed = dd.join(format!(
        "update-failed-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    create_recovery_dir(&failed)?;
    let mut note = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(failed.join("rollback.json"))?;
    note.write_all(
        json!({"pending": pending.to_json(), "executable_sha256": current, "at": now()})
            .to_string()
            .as_bytes(),
    )?;
    note.sync_all()?;
    drop(note);
    for name in names {
        let path = dd.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => storage::relocate(&path, &failed.join(name), false)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    sync_dir(&failed)?;
    sync_dir(dd)?;
    database.publish(&dd.join("office.db"))?;
    if recovery_hash(&dd.join("office.db"))? != database_sha {
        return Err(std::io::Error::other(
            "restored database does not match receipt",
        ));
    }
    if let Some(binary) = binary {
        let failed_bin = me.with_extension(format!(
            "failed-{}.exe",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        binary.install(me, &failed_bin)?;
    }
    if recovery_hash(me)? != previous_sha {
        return Err(std::io::Error::other(
            "restored executable does not match receipt",
        ));
    }
    if let Some(signed) = signed {
        signed.activate(dd)?;
    }
    proof::restored(dd, me)?;
    // A scheduled check must not automatically re-install a failed binary.
    remember_failure(dd, &pending.executable_sha256)?;
    remove_pending_install(dd)?;
    eprintln!(
        "update rolled back in place from {}; failed state kept at {}",
        recovery.display(),
        failed.display()
    );
    Ok(failed)
}

// A second SQLite connection reserves the writer slot without preventing the
// existing read connection from producing a logical VACUUM INTO snapshot.
// Keep the reservation until binary replacement is complete.
fn reserve_database_writer(path: &Path) -> std::io::Result<rusqlite::Connection> {
    let c = crate::db::security::open(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    c.busy_timeout(Duration::ZERO)
        .map_err(std::io::Error::other)?;
    c.execute_batch("begin immediate")
        .map_err(std::io::Error::other)?;
    Ok(c)
}

/// Installs the hash-verified staged binary, preserving the previous executable.
pub fn install(a: &Ax) -> std::io::Result<()> {
    let _writer = reserve_database_writer(&a.dd.join("office.db"))?;
    let verified = verified_stage(a).map_err(std::io::Error::other)?;
    if !a
        .restart
        .lock()
        .unwrap()
        .is_some_and(|request| request.confirms(a, &verified))
    {
        return Err(std::io::Error::other(
            "update authorization changed during shutdown",
        ));
    }
    let f0 = staged(a);
    replace_verified_update(a, &verified.bin, &f0, verified.proof.as_ref())
}

// Only called after signed staging and checksum verification (or isolated
// tests). A failed backup must leave the executable and staged update intact.
fn replace_verified_update(
    a: &Ax,
    bin: &[u8],
    f0: &Path,
    proof: Option<&proof::Proof>,
) -> std::io::Result<()> {
    // An earlier installation must be confirmed or rolled back first.
    if read_pending_install(&a.dd)?.is_some() {
        return Err(std::io::Error::other(
            "an earlier update is still unconfirmed",
        ));
    }
    let backup = backup_update_database(a)?;
    let me = &a.me;
    // Keep a version-specific executable beside its database snapshot.
    // The rolling .old file alone is overwritten by a subsequent update.
    let recovery_dir = backup
        .parent()
        .ok_or_else(|| std::io::Error::other("no backup directory"))?;
    let executable = recovery_dir.join(if cfg!(windows) {
        "office.exe"
    } else {
        "office"
    });
    let mut source = storage::open(me)?;
    let mut target = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&executable)?;
    std::io::copy(&mut source, &mut target)?;
    target.set_permissions(source.metadata()?.permissions())?;
    target.sync_all()?;
    drop(target);
    drop(source);
    proof::backup(&a.dd, recovery_dir, proof, f0, &executable)?;
    write_recovery_receipt(recovery_dir)?;
    let receipt = read_recovery_receipt(recovery_dir)?;
    let previous_sha = receipt["executable_sha256"]
        .as_str()
        .ok_or_else(|| std::io::Error::other("invalid recovery executable hash"))?;
    #[cfg(unix)]
    std::fs::File::open(recovery_dir)?.sync_all()?;
    eprintln!("recovery pair retained at {}", recovery_dir.display());
    let pending = PendingInstall {
        recovery: recovery_dir
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| valid_recovery_name(name))
            .ok_or_else(|| std::io::Error::other("invalid recovery directory"))?
            .to_string(),
        from: crate::app::V.to_string(),
        executable_sha256: hex::encode(Sha256::digest(bin)),
        starts: 0,
    };
    write_pending_install(&a.dd, &pending)?;
    let replaced = replace_executable(me, bin, previous_sha);
    if replaced.is_err() && previous_executable_confirmed(me, previous_sha) {
        // Only positive evidence of the original executable permits clearing
        // the marker. An unreadable or unrelated executable is uncertain.
        remove_pending_install(&a.dd)?;
    }
    replaced?;
    let _ = std::fs::remove_file(f0);
    Ok(())
}

fn previous_executable_confirmed(me: &Path, previous_sha: &str) -> bool {
    recovery_hash(me).is_ok_and(|hash| hash == previous_sha)
}

/// CLI commands that open the database must not bypass pending recovery.
pub fn ensure_no_pending_install(dd: &Path) -> std::io::Result<()> {
    if read_pending_install(dd)?.is_some() {
        return Err(std::io::Error::other(
            "update recovery pending; start Apollo Office before accessing its database",
        ));
    }
    Ok(())
}

fn replace_executable(me: &Path, bin: &[u8], previous_sha: &str) -> std::io::Result<()> {
    let dir = storage::parent(me)?;
    let (temp, mut file) = storage::Temporary::create(dir)?;
    file.write_all(bin)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    file.sync_all()?;
    drop(file);
    let next = hex::encode(Sha256::digest(bin));
    if recovery_hash(temp.path())? != next || recovery_hash(me)? != previous_sha {
        return Err(std::io::Error::other(
            "executable changed during preparation",
        ));
    }
    let old = previous_executable(me);
    #[cfg(not(windows))]
    storage::checked_copy(me, dir, previous_sha)?.publish(&old)?;
    temp.install(me, &old)?;
    if recovery_hash(me)? != next || recovery_hash(&old)? != previous_sha {
        return Err(std::io::Error::other(
            "executable replacement not confirmed",
        ));
    }
    Ok(())
}

fn previous_executable(me: &Path) -> PathBuf {
    me.with_extension(if cfg!(windows) { "old.exe" } else { "old" })
}

// A launch failure occurs before the new process starts. The rolling copy
// must match the verified snapshot; it never authorizes a restore on its own.
fn restore_previous_executable(me: &Path, expected: &str) -> std::io::Result<()> {
    let old = previous_executable(me);
    storage::checked_copy(&old, storage::parent(me)?, expected)?.publish(me)?;
    if recovery_hash(me)? != expected {
        return Err(std::io::Error::other("previous executable not restored"));
    }
    Ok(())
}

fn verify_launch(dd: &Path, me: &Path) -> std::io::Result<String> {
    let pending =
        read_pending_install(dd)?.ok_or_else(|| std::io::Error::other("missing update marker"))?;
    if pending.starts != 0 || recovery_hash(me)? != pending.executable_sha256 {
        return Err(std::io::Error::other("unconfirmed update identity"));
    }
    let dir = dd.join(&pending.recovery);
    let next = proof::candidate(dd, me, &pending, false)?;
    proof::previous(&dir, next.is_some())?;
    read_recovery_receipt(&dir)?["executable_sha256"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| std::io::Error::other("incorrect recovery identity"))
}

/// Relaunch after a successful installation only. A failed launch is an error,
/// even if the previous executable can be restored. Leave recovery to the
/// operator rather than starting an unverified binary or hiding the failure.
fn exec_self(me: &Path) -> std::io::Error {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        std::process::Command::new(me).args(&args).exec()
    }
    #[cfg(not(unix))]
    match std::process::Command::new(me).args(&args).spawn() {
        Ok(_) => std::process::exit(0),
        Err(error) => error,
    }
}

/// Start the executable restored by an in-place rollback. A launch failure
/// leaves the restored pair in place for a manual start.
pub fn relaunch_restored(me: &Path) -> ! {
    let error = exec_self(me);
    eprintln!("restart after rollback failed: {error}; start Apollo Office manually");
    std::process::exit(1);
}

pub fn relaunch(dd: &Path, me: &Path) -> ! {
    let previous = match verify_launch(dd, me) {
        Ok(hash) => hash,
        Err(_) => {
            eprintln!("installed release could not be verified; manual recovery required");
            std::process::exit(1)
        }
    };
    let error = exec_self(me);
    eprintln!("restart failed: {error}");
    match restore_previous_executable(me, &previous) {
        Ok(()) => eprintln!("previous executable restored; manual restart required"),
        Err(error) => eprintln!("executable rollback failed: {error}"),
    }
    std::process::exit(1);
}

#[cfg(test)]
mod t {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn update_writer_reservation_allows_snapshot_but_rejects_other_writers() {
        let root = std::env::temp_dir().join(format!(
            "apollo-update-writer-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        let _cleanup = crate::test_support::TempDirGuard::new(root.clone());
        std::fs::create_dir(&root).unwrap();
        let path = root.join("office.db");
        let c = rusqlite::Connection::open(&path).unwrap();
        c.busy_timeout(Duration::ZERO).unwrap();
        c.execute_batch("pragma journal_mode=wal; create table fixture(value integer); insert into fixture values(1);").unwrap();
        let reservation = reserve_database_writer(&path).unwrap();
        assert!(reserve_database_writer(&path).is_err());
        assert!(c.execute("insert into fixture values(2)", []).is_err());
        let snapshot = root.join("snapshot.db");
        c.execute("vacuum into ?1", [snapshot.to_str().unwrap()])
            .unwrap();
        let copy = rusqlite::Connection::open(&snapshot).unwrap();
        let value: i64 = copy
            .query_row("select value from fixture", [], |row| row.get(0))
            .unwrap();
        assert_eq!(value, 1);
        drop(reservation);
        assert_eq!(c.execute("insert into fixture values(2)", []).unwrap(), 1);
    }

    #[test]
    fn rollback_restores_previous_binary_without_consuming_the_backup() {
        let root = std::env::temp_dir().join(format!(
            "apollo-rollback-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        let _cleanup = crate::test_support::TempDirGuard::new(root.clone());
        std::fs::create_dir(&root).unwrap();
        let me = root.join(if cfg!(windows) {
            "office.exe"
        } else {
            "office"
        });
        let old = previous_executable(&me);
        std::fs::write(&me, b"failed replacement").unwrap();
        let expected = hex::encode(Sha256::digest(b"previous executable"));
        assert!(restore_previous_executable(&me, &expected).is_err());
        std::fs::write(&old, b"unrelated binary").unwrap();
        assert!(restore_previous_executable(&me, &expected).is_err());
        assert_eq!(std::fs::read(&me).unwrap(), b"failed replacement");
        std::fs::write(&old, b"previous executable").unwrap();
        restore_previous_executable(&me, &expected).unwrap();
        assert_eq!(std::fs::read(&me).unwrap(), b"previous executable");
        assert_eq!(std::fs::read(&old).unwrap(), b"previous executable");
    }

    #[test]
    fn replacement_requires_a_verified_database_backup_and_preserves_old_binary() {
        let root = std::env::temp_dir().join(format!(
            "apollo-install-backup-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        let _cleanup = crate::test_support::TempDirGuard::new(root.clone());
        std::fs::create_dir(&root).unwrap();
        let data = root.join("data");
        let me = root.join(if cfg!(windows) {
            "office.exe"
        } else {
            "office"
        });
        let staged = root.join("staged.bin");
        std::fs::write(&me, b"old executable").unwrap();
        std::fs::write(&staged, b"new executable").unwrap();
        // Force backup-directory creation to fail before binary replacement.
        std::fs::write(&data, b"not a directory").unwrap();
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            data.clone(),
            1,
            me.clone(),
        ));
        assert!(replace_verified_update(&a, b"new executable", &staged, None).is_err());
        assert_eq!(std::fs::read(&me).unwrap(), b"old executable");
        assert_eq!(std::fs::read(&staged).unwrap(), b"new executable");
        drop(a);
        std::fs::remove_file(&data).unwrap();
        std::fs::create_dir(&data).unwrap();
        let db = crate::db::Db::open(&data.join("office.db")).unwrap();
        {
            let c = db.0.lock().unwrap();
            c.execute(
                "insert into rp(on_,full,trust) values(1,'o/r','untrusted')",
                [],
            )
            .unwrap();
            c.pragma_update(None, "user_version", 17).unwrap();
        }
        let a = std::sync::Arc::new(crate::app::App::new(db, data.clone(), 1, me.clone()));
        replace_verified_update(&a, b"new executable", &staged, None).unwrap();
        assert_eq!(std::fs::read(&me).unwrap(), b"new executable");
        assert_eq!(
            std::fs::read(me.with_extension(if cfg!(windows) { "old.exe" } else { "old" }))
                .unwrap(),
            b"old executable"
        );
        assert!(!staged.exists());
        let backups: Vec<_> = std::fs::read_dir(&data)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("update-backup-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        let paired_executable = backups[0].join(if cfg!(windows) {
            "office.exe"
        } else {
            "office"
        });
        assert_eq!(
            std::fs::read(&paired_executable).unwrap(),
            b"old executable"
        );
        // A subsequent rolling backup must not change this recovery pair.
        std::fs::write(previous_executable(&me), b"later executable").unwrap();
        assert_eq!(
            std::fs::read(&paired_executable).unwrap(),
            b"old executable"
        );
        let c = rusqlite::Connection::open_with_flags(
            backups[0].join("office.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let tier: String = c
            .query_row("select trust from rp where full='o/r'", [], |r| r.get(0))
            .unwrap();
        let version: i64 = c
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(tier, "untrusted");
        assert_eq!(version, 17);
        drop(c);
        // Simulate a later schema and data change in the live database.
        {
            let c = a.db.0.lock().unwrap();
            c.execute("update rp set trust='trusted' where full='o/r'", [])
                .unwrap();
            c.pragma_update(None, "user_version", 18).unwrap();
        }
        let restored = root.join("restored");
        export_recovery(&backups[0], &restored).unwrap();
        assert_eq!(
            std::fs::read(recovery_executable(&restored)).unwrap(),
            b"old executable"
        );
        let c = rusqlite::Connection::open_with_flags(
            restored.join("office.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let tier: String = c
            .query_row("select trust from rp where full='o/r'", [], |r| r.get(0))
            .unwrap();
        let version: i64 = c
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!((tier.as_str(), version), ("untrusted", 17));
        drop(c);
        assert!(export_recovery(&backups[0], &restored).is_err());
        let live_version: i64 =
            a.db.0
                .lock()
                .unwrap()
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
        assert_eq!(live_version, 18);
        // Tampering with the backup must not create another export.
        std::fs::write(&paired_executable, b"corrupt").unwrap();
        let rejected = root.join("rejected");
        assert!(export_recovery(&backups[0], &rejected).is_err());
        assert!(!rejected.exists());
    }

    #[test]
    fn staged_write_syncs_the_writable_handle() {
        let dir = std::env::temp_dir().join(format!("apollo-sync-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let temporary = dir.join("update.part");
        let staged = dir.join("update.bin");
        write_synced_update(&temporary, b"first candidate").unwrap();
        write_synced_update(&temporary, b"new").unwrap();
        std::fs::rename(&temporary, &staged).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"new");
        assert!(!temporary.exists());
        assert!(write_synced_update(&dir, b"invalid destination").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ignored_or_invalid_update_state_is_never_reported_as_stored() {
        let db = crate::db::Db::mem();
        db.ks("upd", &json!({"latest":"1.0.0","ready":"0.9.0"}));
        db.0.lock().unwrap().execute_batch(
            "create trigger ignore_update_receipt before update on kv when new.k='upd' begin select raise(ignore); end;"
        ).unwrap();
        let receipt = json!({"ready":"1.0.0","sha":"fixture"});
        assert!(persist_staged_receipt(&db, &receipt).is_err());
        assert_eq!(db.kg("upd")["ready"], "0.9.0");
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger ignore_update_receipt")
            .unwrap();
        for corrupt in ["[]", "\"text\"", r#"{"ready":"0.9.0","ready":"2.0.0"}"#] {
            db.0.lock()
                .unwrap()
                .execute("update kv set v=? where k='upd'", [corrupt])
                .unwrap();
            assert!(persist_staged_receipt(&db, &receipt).is_err());
            let raw: String =
                db.0.lock()
                    .unwrap()
                    .query_row("select v from kv where k='upd'", [], |r| r.get(0))
                    .unwrap();
            assert_eq!(raw, corrupt);
        }
    }

    #[test]
    fn staging_receipt_reports_sqlite_write_failure() {
        let db = crate::db::Db::mem();
        db.ks("upd", &json!({"latest":"1.0.0","ready":"0.9.0"}));
        db.0.lock().unwrap().execute_batch(
            "create trigger reject_update_receipt before update on kv when new.k='upd' begin select raise(abort,'fixture'); end;"
        ).unwrap();
        let receipt = json!({"ready":"1.0.0","sha":"fixture"});
        assert!(persist_staged_receipt(&db, &receipt).is_err());
        assert_eq!(db.kg("upd")["ready"], "0.9.0");
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger reject_update_receipt")
            .unwrap();
        persist_staged_receipt(&db, &receipt).unwrap();
        assert_eq!(db.kg("upd")["ready"], "1.0.0");
        assert_eq!(db.kg("upd")["latest"], "1.0.0");
    }

    #[test]
    fn staged_update_reader_enforces_size_bound() {
        assert!(!valid_staged_size(0));
        assert!(valid_staged_size(1));
        assert!(valid_staged_size(MAX_UPDATE_BYTES as u64));
        assert!(!valid_staged_size(MAX_UPDATE_BYTES as u64 + 1));
        assert_eq!(read_bounded_update(&b"1234"[..], 4).unwrap(), b"1234");
        assert!(read_bounded_update(&b"12345"[..], 4).is_err());
        assert!(read_bounded_update(&b""[..], 4).is_err());
    }

    #[test]
    fn rejected_staging_stays_ineligible_until_valid_replacement() {
        let path = std::env::temp_dir().join(format!("apollo-stage-{}", rand::random::<u64>()));
        let checksum = hex::encode(Sha256::digest(b"valid"));
        std::fs::write(&path, b"wrong").unwrap();
        assert!(!staged_file_matches(&path, &checksum).unwrap());
        // A fresh eligibility check has no dependency on process-local state.
        assert!(!staged_file_matches(&path, &checksum).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"wrong");
        std::fs::write(&path, b"valid").unwrap();
        assert!(staged_file_matches(&path, &checksum).unwrap());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_main_is_not_a_signed_installable_update() {
        let main = json!({"sha": "0123456789abcdef0123456789abcdef01234567"});
        let release = json!({"tag": "fork-v0.10.3"});
        // Mirrors the GitHub compare response shape: it has no `head_commit`.
        let comparison: Value = serde_json::from_str(
            r#"{"base_commit":{"sha":"abcdef0123456789abcdef0123456789abcdef01"},"merge_base_commit":{"sha":"abcdef0123456789abcdef0123456789abcdef01"},"status":"ahead","ahead_by":2,"behind_by":0,"total_commits":2,"commits":[]}"#,
        )
        .unwrap();
        assert!(comparison.get("head_commit").is_none());
        let status = main_comparison(&main, &release, &comparison).unwrap();
        assert_eq!(status["ahead"], 2);
        assert_eq!(status["sha"], main["sha"]);
        assert_eq!(status["tag"], "fork-v0.10.3");
        assert_eq!(status["installable"], false);
        assert!(main_comparison(&json!({"sha":"wrong"}), &release, &comparison).is_err());
        assert!(main_comparison(&main, &json!({"tag":"v0.10.3"}), &comparison).is_err());
        assert!(main_comparison(
            &main,
            &release,
            &json!({
                "status":"diverged", "ahead_by":2, "behind_by":1
            })
        )
        .is_ok());
    }

    #[test]
    fn versions() {
        assert!(newer("0.5.0", "0.4.0"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(!newer("0.4.0", "0.4.0"));
        assert!(newer("0.5.0", "0.5.0-rc1"));
        assert!(!newer("0.5.0-rc1", "0.5.0"));
        // A primeira atualização assinada do fork parte da release 0.10.1.
        assert!(newer("0.10.2", "0.10.1"));
        assert!(!newer("0.10.1", "0.10.2"));
    }

    #[test]
    fn malformed_versions_never_authorize_an_update() {
        for bad in [
            "",
            "999",
            "999.1",
            "999.bad.1",
            "999.1.1.2",
            "999.1.01",
            "vv999.1.1",
            "999.1.1-",
            "18446744073709551616.0.0",
        ] {
            assert!(!newer(bad, "0.10.15"), "{bad}");
            assert!(!newer("999.1.1", bad), "{bad}");
            assert!(manifest_version(&json!({"v": bad})).is_err(), "{bad}");
        }
        assert!(manifest_version(&json!({})).is_err());
        assert!(manifest_version(&json!({"v": 123})).is_err());
        assert_eq!(
            manifest_version(&json!({"v": "0.10.16"})).unwrap(),
            "0.10.16"
        );
    }

    #[test]
    fn version_precedence_orders_prereleases_and_ignores_build_metadata() {
        assert!(newer("0.10.16-rc.10", "0.10.16-rc.2"));
        assert!(!newer("0.10.16-rc.2", "0.10.16-rc.10"));
        assert!(newer("0.10.16", "0.10.16-rc.10"));
        assert!(!newer("0.10.16-rc.10", "0.10.16"));
        assert!(!newer("0.10.16+new", "0.10.16+old"));
        assert!(newer("0.10.17+build", "0.10.16"));
    }

    #[test]
    fn update_state_write_never_erases_receipt_when_read_fails() {
        let db = crate::db::Db::mem();
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            PathBuf::from("/tmp/apollo-upd-test"),
            47301,
            PathBuf::from("/tmp/apollo-upd-test/apollo-office"),
        ));
        a.db.ks("upd", &json!({"ready":"0.9.0","sha":"receipt"}));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table kv rename to unavailable_kv")
            .unwrap();
        assert!(st(&a, |x| x["t"] = json!(1)).is_err());
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table unavailable_kv rename to kv")
            .unwrap();
        assert_eq!(a.db.kg("upd")["sha"], "receipt");
        st(&a, |x| x["t"] = json!(1)).unwrap();
        assert_eq!(a.db.kg("upd")["sha"], "receipt");
        assert_eq!(a.db.kg("upd")["t"], 1);
    }

    #[test]
    fn running_work_or_merge_blocks_update() {
        let db = crate::db::Db::mem();
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            PathBuf::from("/tmp/apollo-upd-test"),
            47300,
            PathBuf::from("/tmp/apollo-upd-test/apollo-office"),
        ));
        assert!(idle(&a));
        assert!(!manually_paused(&a));
        assert!(!apply(&a, true));
        assert!(!a.drain.load(std::sync::atomic::Ordering::SeqCst));
        a.db.run("insert into jobs(st) values('fix')", crate::pa![]);
        assert!(!idle(&a));
        a.db.run("delete from jobs", crate::pa![]);
        a.merge_in_progress.lock().unwrap().insert("test".into());
        assert!(!idle(&a));
        a.merge_in_progress.lock().unwrap().clear();
        a.act.lock().unwrap().insert("test".into());
        assert!(!idle(&a));
        a.act.lock().unwrap().clear();
        a.lv.lock().unwrap().o.man = true;
        assert!(manually_paused(&a));
        assert!(idle(&a));
    }

    #[test]
    fn maintenance_and_database_failure_block_idle_and_restart() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            PathBuf::from("/tmp/apollo-idle-failure-test"),
            47300,
            PathBuf::from("/tmp/apollo-idle-failure-test/apollo-office"),
        ));
        a.db.ks("man", &json!(true));
        a.lv.lock().unwrap().o.man = true;
        assert!(idle(&a));
        a.cache_maintenance.lock().unwrap().insert("test".into());
        assert!(!idle(&a));
        assert!(!reserve_install(&a, InstallRequest::fixture(true)));
        a.cache_maintenance.lock().unwrap().clear();
        assert!(idle(&a));
        a.host_setup.lock().unwrap().insert("worker".into());
        assert!(!idle(&a));
        assert!(!reserve_install(&a, InstallRequest::fixture(true)));
        a.host_setup.lock().unwrap().remove("worker");
        a.host_ing.lock().unwrap().insert(
            "worker".into(),
            crate::sh::Ho {
                id: "worker".into(),
                ssh: String::new(),
                dk: true,
                ln: 1,
                ci: 1,
                gb: 50,
                on: true,
                no: Vec::new(),
                cpu: 0,
                trust: "any".into(),
            },
        );
        assert!(!idle(&a));
        assert!(!reserve_install(&a, InstallRequest::fixture(true)));
        a.host_ing.lock().unwrap().clear();
        assert!(idle(&a));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop table jobs")
            .unwrap();
        assert!(!idle(&a));
        assert!(!reserve_install(&a, InstallRequest::fixture(true)));
        assert!(!a.drain.load(std::sync::atomic::Ordering::SeqCst));
        assert!(a.restart.lock().unwrap().is_none());
    }

    #[test]
    fn manual_failure_never_clears_auto_drain() {
        let db = crate::db::Db::mem();
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            PathBuf::from("/tmp/apollo-drain-test"),
            47300,
            PathBuf::from("/tmp/apollo-drain-test/apollo-office"),
        ));
        a.db.ks("set", &json!({"updates":true}));
        a.db.run("insert into hs(id,on_) values('local',1)", crate::pa![]);
        a.db.run(
            "insert or ignore into rp(on_,full,ci) values(1,'sample/repo','true'),(1,'other/repo','true')",
            crate::pa![],
        );
        crate::test_support::bind_scheduler_fixtures(&a.db);
        let timestamp = now();
        a.db.run(
            "insert into jobs(id,repo,kind,st,t0,t1) values(42,'sample/repo','fix','ready',?,?)",
            crate::pa![timestamp, timestamp],
        );
        assert!(crate::pipe::admit(&a, "sample/repo", "local", 42));
        assert!(request_drain(&a));
        assert!(!reserve_install(&a, InstallRequest::fixture(false)));
        assert!(a.drain.load(std::sync::atomic::Ordering::SeqCst));
        a.db.run(
            "insert into jobs(id,repo,kind,st,t0,t1) values(43,'other/repo','fix','ready',?,?)",
            crate::pa![timestamp, timestamp],
        );
        assert!(!crate::pipe::admit(&a, "other/repo", "local", 43));
        a.act.lock().unwrap().clear();
        a.lk.lock().unwrap().clear();
        assert!(reserve_install(&a, InstallRequest::fixture(false)));
        assert!(a.drain.load(std::sync::atomic::Ordering::SeqCst));
        assert!(a.restart.lock().unwrap().is_some());
        cancel_watcher_drain(&a);
        assert!(a.drain.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn disabling_automatic_updates_releases_uncommitted_drain() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            PathBuf::from("/tmp/apollo-cancel-test"),
            47300,
            PathBuf::from("/tmp/apollo-cancel-test/apollo-office"),
        ));
        a.db.run("insert into hs(id,on_) values('local',1)", crate::pa![]);
        assert!(request_drain(&a));
        cancel_watcher_drain(&a);
        assert!(!a.drain.load(std::sync::atomic::Ordering::SeqCst));
        a.db.run(
            "insert or ignore into rp(on_,full,ci) values(1,'sample/repo','true')",
            crate::pa![],
        );
        crate::test_support::bind_scheduler_fixtures(&a.db);
        let timestamp = now();
        a.db.run(
            "insert into jobs(id,repo,kind,st,t0,t1) values(42,'sample/repo','fix','ready',?,?)",
            crate::pa![timestamp, timestamp],
        );
        assert!(crate::pipe::admit(&a, "sample/repo", "local", 42));
    }

    #[test]
    fn queued_submit_does_not_block_update_when_not_admitted() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            PathBuf::from("/tmp/apollo-submit-test"),
            47300,
            PathBuf::from("/tmp/apollo-submit-test/apollo-office"),
        ));
        a.db.ks("set", &json!({"updates":true}));
        a.db.run("insert into jobs(st) values('submit')", crate::pa![]);
        assert!(idle(&a));
        assert!(reserve_install(&a, InstallRequest::fixture(false)));
        assert!(a.drain.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn admitted_vet_work_prevents_update_until_completion() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            PathBuf::from("/tmp/apollo-vet-test"),
            47300,
            PathBuf::from("/tmp/apollo-vet-test/apollo-office"),
        ));
        a.db.ks("set", &json!({"updates":true}));
        a.db.run(
            "insert into rp(on_,full) values(1,'sample/repo')",
            crate::pa![],
        );
        a.db.run(
            "insert into jobs(id,repo,st) values(42,'sample/repo','vet'),(43,'sample/repo','drop'),(44,'missing/repo','vet')",
            crate::pa![],
        );
        assert!(!crate::wk::admit_vet(&a, 44));
        a.db.run("update rp set on_=0", crate::pa![]);
        assert!(!crate::wk::admit_vet(&a, 42));
        assert!(a.vtk.lock().unwrap().is_empty());
        a.db.run("update rp set on_=1", crate::pa![]);
        a.lv.lock().unwrap().o.man = true;
        assert!(!crate::wk::admit_vet(&a, 42));
        a.lv.lock().unwrap().o.man = false;
        assert!(!crate::wk::admit_vet(&a, 43));
        assert!(crate::wk::admit_vet(&a, 42));
        assert!(!idle(&a));
        assert!(!reserve_install(&a, InstallRequest::fixture(false)));
        a.vtk.lock().unwrap().remove(&42);
        assert!(reserve_install(&a, InstallRequest::fixture(false)));
        assert!(!crate::wk::admit_vet(&a, 43));
    }

    #[test]
    fn restart_requires_current_durable_auto_authorization() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            PathBuf::new(),
            47300,
            PathBuf::new(),
        ));
        a.db.ks("set", &json!({"updates":true}));
        assert_eq!(a.set()["updates"], true);
        a.db.0
            .lock()
            .unwrap()
            .execute(
                "update kv set v=? where k='set'",
                [r#"{"updates":false,"updates":true}"#],
            )
            .unwrap();
        assert_eq!(a.set()["updates"], true);
        assert!(a.settings_unavailable());
        assert!(!reserve_install(&a, InstallRequest::fixture(false)));
        assert!(a.restart.lock().unwrap().is_none());
        a.db.ks("set", &json!({"updates":false}));
        assert!(!reserve_install(&a, InstallRequest::fixture(false)));
        a.db.ks("set", &json!({"updates":true}));
        assert!(reserve_install(&a, InstallRequest::fixture(false)));
    }

    #[test]
    fn restart_requires_a_durable_pause_as_well_as_a_live_pause() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            PathBuf::new(),
            47300,
            PathBuf::new(),
        ));
        a.lv.lock().unwrap().o.man = true;
        assert!(!reserve_install(&a, InstallRequest::fixture(true)));
        assert!(a.restart.lock().unwrap().is_none());
        a.db.ks("man", &json!(false));
        assert!(!reserve_install(&a, InstallRequest::fixture(true)));
        a.db.ks("man", &json!(true));
        assert!(reserve_install(&a, InstallRequest::fixture(true)));
    }

    #[test]
    fn manual_update_requires_pause_and_blocks_admission() {
        let db = crate::db::Db::mem();
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            PathBuf::from("/tmp/apollo-manual-test"),
            47300,
            PathBuf::from("/tmp/apollo-manual-test/apollo-office"),
        ));
        assert!(!reserve_install(&a, InstallRequest::fixture(true)));
        assert!(!a.drain.load(std::sync::atomic::Ordering::SeqCst));
        a.db.ks("man", &json!(true));
        a.lv.lock().unwrap().o.man = true;
        assert!(reserve_install(&a, InstallRequest::fixture(true)));
        assert!(!crate::pipe::admit(&a, "sample/repo", "local", 42));
    }

    #[test]
    fn signed_manifest_rejects_repeated_fields_at_every_level() {
        let sk = SigningKey::from_bytes(&rand::random());
        let pk = hex::encode(sk.verifying_key().to_bytes());
        let verify = |body: &[u8]| {
            let sig = base64::engine::general_purpose::STANDARD.encode(sk.sign(body).to_bytes());
            check_sig(&pk, body, &sig)
        };
        assert!(verify(br#"{"v":"1.0.0","files":{"x":"ok"}}"#).is_ok());
        assert!(verify(br#"{"v":"0.1.0","\u0076":"1.0.0","files":{"x":"ok"}}"#).is_err());
        assert!(verify(br#"{"v":"1.0.0","files":{"x":"one","x":"two"}}"#).is_err());
        assert!(verify(br#"{"v":"1.0.0","files":{},"files":{"x":"two"}}"#).is_err());
    }

    #[test]
    fn staging_and_write_probe_never_modify_other_files() {
        let (root, _guard) = pending_fixture("stage-path");
        let unrelated = root.join("unrelated");
        let target = root.join("update.part");
        std::fs::write(&unrelated, b"keep").unwrap();
        std::fs::hard_link(&unrelated, &target).unwrap();
        let result = write_synced_update(&target, b"candidate");
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"keep");
        assert!(result.is_err());
        let sha = hex::encode(Sha256::digest(b"keep"));
        assert!(!staged_file_matches(&target, &sha).unwrap_or(false));
        let probe = root.join(format!(".apollo-office-w{}", std::process::id()));
        std::fs::write(&probe, b"unrelated").unwrap();
        assert!(writable(&root.join("office")));
        assert_eq!(std::fs::read(&probe).unwrap(), b"unrelated");
    }

    #[test]
    fn manifest() {
        let sk = SigningKey::from_bytes(&[5u8; 32]);
        let pk = hex::encode(sk.verifying_key().to_bytes());
        let body = br#"{"v":"0.5.0","files":{}}"#;
        let sig = base64::engine::general_purpose::STANDARD.encode(sk.sign(body).to_bytes());
        assert_eq!(check_sig(&pk, body, &sig).unwrap()["v"], "0.5.0");
        assert!(check_sig(&pk, br#"{"v":"9.9.9","files":{}}"#, &sig).is_err());
        assert!(check_sig(&hex::encode([0u8; 32]), body, &sig).is_err());
    }

    #[test]
    fn staged_update_requires_original_signed_manifest() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let key = hex::encode(sk.verifying_key().to_bytes());
        let url = "https://fork.example/releases";
        let target = asset();
        let checksum = hex::encode(Sha256::digest(b"fixture binary"));
        let mut manifest = json!({"v":"0.10.17","files":{}});
        manifest["files"][target] = json!(checksum);
        let body = serde_json::to_vec(&manifest).unwrap();
        let sig = base64::engine::general_purpose::STANDARD.encode(sk.sign(&body).to_bytes());
        let state = json!({
            "channel":channel_id(url, &key),
            "ready":"0.10.17",
            "sha":checksum,
            "manifest_body":base64::engine::general_purpose::STANDARD.encode(&body),
            "manifest_sig":sig
        });
        assert_eq!(
            staged_checksum(&state, url, &key, "0.10.16", target).unwrap(),
            checksum
        );
        for field in ["manifest_body", "manifest_sig", "sha", "ready", "channel"] {
            let mut missing = state.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(staged_checksum(&missing, url, &key, "0.10.16", target).is_err());
        }
        let mut forged = state.clone();
        forged["sha"] = json!("a".repeat(64));
        manifest["files"][target] = forged["sha"].clone();
        forged["manifest_body"] = json!(base64::engine::general_purpose::STANDARD
            .encode(serde_json::to_vec(&manifest).unwrap()));
        assert!(staged_checksum(&forged, url, &key, "0.10.16", target).is_err());
        let mut mismatched = state.clone();
        mismatched["sha"] = json!("a".repeat(64));
        assert!(staged_checksum(&mismatched, url, &key, "0.10.16", target).is_err());
        assert!(staged_checksum(&state, url, &key, "0.10.17", target).is_err());
        assert!(staged_checksum(&state, url, &key, "0.10.16", "wrong-target").is_err());
        assert!(staged_checksum(&state, "https://other.example", &key, "0.10.16", target).is_err());
        let other = hex::encode(
            SigningKey::from_bytes(&[8u8; 32])
                .verifying_key()
                .to_bytes(),
        );
        let mut wrong_key = state.clone();
        wrong_key["channel"] = json!(channel_id(url, &other));
        assert!(staged_checksum(&wrong_key, url, &other, "0.10.16", target).is_err());
    }

    #[test]
    fn fork_channel_fails_closed_until_url_and_signer_are_explicit() {
        let good = hex::encode(
            SigningKey::from_bytes(&[5u8; 32])
                .verifying_key()
                .to_bytes(),
        );
        assert!(trusted_channel_inputs(None, None).is_err());
        assert!(trusted_channel_inputs(Some("https://fork.example/releases"), None).is_err());
        assert!(trusted_channel_inputs(Some("http://fork.example/releases"), Some(&good)).is_err());
        assert!(trusted_channel_inputs(Some("https://fork.example?token=x"), Some(&good)).is_err());
        assert!(
            trusted_channel_inputs(Some("https://fork.example/releases"), Some("bad")).is_err()
        );
        let (base, key) =
            trusted_channel_inputs(Some("https://fork.example/releases/"), Some(&good)).unwrap();
        assert_eq!(base, "https://fork.example/releases");
        assert_eq!(key, good);
        assert_ne!(
            channel_id(&base, &key),
            channel_id("https://other.example", &key)
        );
    }

    #[test]
    fn manifest_floor_is_durable_and_an_interrupted_download_cannot_reactivate_an_older_stage() {
        let db = crate::db::Db::mem();
        let initial = observe_manifest(&db, "1.0.0", b"old").unwrap();
        let receipt =
            json!({"ready":"1.0.0","latest_manifest_sha256":initial,"sha":"a".repeat(64)});
        persist_staged_receipt(&db, &receipt).unwrap();
        let before = db.kg("upd");
        assert_eq!(observe_manifest(&db, "1.0.0", b"old").unwrap(), initial);
        for (version, body) in [
            ("0.9.9", "older"),
            ("1.0.0", "different"),
            ("1.0.0+build", "old"),
        ] {
            assert!(observe_manifest(&db, version, body.as_bytes()).is_err());
            assert_eq!(db.kg("upd"), before);
        }
        let current = observe_manifest(&db, "1.1.0", b"new").unwrap();
        let next = db.kg("upd");
        assert_ne!(initial, current);
        assert!(persist_staged_receipt(&db, &receipt).is_err());
        assert_eq!(db.kg("upd"), next);
        assert!(observe_manifest(&db, "1.0.0", b"old").is_err());
        assert_eq!(db.kg("upd"), next);
        assert_eq!(next["latest"], "1.1.0");
        assert_eq!(next["ready"], "1.0.0");
        let next_receipt =
            json!({"ready":"1.1.0","latest_manifest_sha256":current,"sha":"c".repeat(64)});
        persist_staged_receipt(&db, &next_receipt).unwrap();
        assert_eq!(db.kg("upd")["ready"], "1.1.0");
        db.0.lock().unwrap().execute_batch("create trigger corrupt_latest after update on kv when new.k='upd' begin update kv set v='{}' where k='upd';end;").unwrap();
        assert!(observe_manifest(&db, "1.2.0", b"newer").is_err());
        assert_eq!(db.kg("upd")["ready"], "1.1.0");
    }

    #[test]
    fn installed_failure_record_rejects_repeated_digest_and_corruption() {
        let (root, _guard) = pending_fixture("failure-record");
        let failed = "e".repeat(64);
        assert!(!rejected(&root, &failed).unwrap());
        remember_failure(&root, &failed).unwrap();
        assert!(rejected(&root, &failed).unwrap());
        assert!(!rejected(&root, &"f".repeat(64)).unwrap());
        std::fs::write(root.join(REJECTED), b"broken").unwrap();
        assert!(rejected(&root, &failed).is_err());
    }

    #[test]
    fn recovery_avoids_moving_data_or_retiring_marker_before_validating_all_paths() {
        let (root, _guard) = pending_fixture("unsafe-sidecar");
        let (data, me) = install_fixture(&root);
        let target = data.join("office.db-journal");
        let other = root.join("other");
        std::fs::write(&other, b"unrelated").unwrap();
        std::fs::hard_link(&other, &target).unwrap();
        let before = std::fs::read(data.join("office.db")).unwrap();
        let marker = pending(&data);
        assert!(rollback_in_place(&data, &me).is_err());
        assert_eq!(std::fs::read(data.join("office.db")).unwrap(), before);
        assert_eq!(snapshot_count(&data, "update-failed-"), 0);
        assert_eq!(pending(&data), marker);
        assert_eq!(std::fs::read(&other).unwrap(), b"unrelated");
        std::fs::remove_file(target).unwrap();
        rollback_in_place(&data, &me).unwrap();
        assert_eq!(std::fs::read(&me).unwrap(), b"old executable");
        assert_eq!(std::fs::read(&other).unwrap(), b"unrelated");
    }

    #[test]
    fn recovery_holds_an_active_office_once_and_never_ignores_a_missing_write() {
        let (root, _guard) = pending_fixture("paused-recovery");
        let db = crate::db::Db::mem();
        let sha = "a".repeat(64);
        db.ks("man", &json!(false));
        remember_failure(&root, &sha).unwrap();
        db.0.lock().unwrap().execute_batch("create trigger ignore_pause before update on kv when new.k='man' begin select raise(ignore); end;").unwrap();
        assert!(hold_recovered_office(&root, &db).is_err());
        assert_eq!(failure_record(&root).unwrap(), Some((sha.clone(), true)));
        assert_eq!(db.kg("man"), false);
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger ignore_pause;")
            .unwrap();
        hold_recovered_office(&root, &db).unwrap();
        assert_eq!(db.kg("man"), true);
        assert!(rejected(&root, &sha).unwrap());
        db.ks("man", &json!(false));
        hold_recovered_office(&root, &db).unwrap();
        assert_eq!(db.kg("man"), false);
    }

    #[test]
    fn shutdown_requires_the_reserved_proof_and_authorization_even_after_the_runtime_has_stopped() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            PathBuf::new(),
            47300,
            PathBuf::new(),
        ));
        a.db.ks("set", &json!({"updates":true}));
        let initial = json!({"manifest_body":"body","manifest_sig":"sig","channel":"source"});
        let request = InstallRequest {
            manual: false,
            evidence: evidence(&initial),
        };
        assert!(reserve_install(&a, request));
        let confirmed = |v: &Value| {
            request.confirms(
                &a,
                &VerifiedStage {
                    bin: vec![],
                    proof: None,
                    evidence: evidence(v),
                    version: "1".to_owned(),
                },
            )
        };
        assert!(confirmed(&initial));
        for key in ["manifest_body", "manifest_sig", "channel"] {
            let mut other = initial.clone();
            other[key] = json!("changed");
            assert!(!confirmed(&other));
        }
        let mut diagnostic = initial.clone();
        diagnostic["t"] = json!(123);
        assert!(confirmed(&diagnostic));
        a.db.ks("set", &json!({"updates":false}));
        assert!(!confirmed(&initial));
    }

    fn pending_fixture(name: &str) -> (PathBuf, crate::test_support::TempDirGuard) {
        let root = std::env::temp_dir().join(format!(
            "apollo-{name}-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        let guard = crate::test_support::TempDirGuard::new(root.clone());
        std::fs::create_dir_all(root.join("data")).unwrap();
        (root, guard)
    }

    fn exe_path(root: &Path) -> PathBuf {
        root.join(if cfg!(windows) {
            "office.exe"
        } else {
            "office"
        })
    }

    // Install through the production path: snapshot, recovery pair, marker.
    fn install_fixture(root: &Path) -> (PathBuf, PathBuf) {
        let data = root.join("data");
        let me = exe_path(root);
        std::fs::write(&me, b"old executable").unwrap();
        let staged = root.join("staged.bin");
        std::fs::write(&staged, b"new executable").unwrap();
        let db = crate::db::Db::open(&data.join("office.db")).unwrap();
        db.ks("fixture", &json!("before"));
        let a = std::sync::Arc::new(crate::app::App::new(db, data.clone(), 1, me.clone()));
        replace_verified_update(&a, b"new executable", &staged, None).unwrap();
        // A second install is refused until this one is confirmed.
        std::fs::write(&staged, b"newer executable").unwrap();
        assert!(replace_verified_update(&a, b"newer executable", &staged, None).is_err());
        assert_eq!(std::fs::read(&me).unwrap(), b"new executable");
        drop(a);
        (data, me)
    }

    #[test]
    fn only_a_verified_previous_executable_allows_marker_retirement() {
        let (root, _guard) = pending_fixture("previous-identity");
        let (data, me) = install_fixture(&root);
        let previous_sha = hex::encode(Sha256::digest(b"old executable"));
        assert!(!previous_executable_confirmed(&me, &previous_sha));
        std::fs::remove_file(&me).unwrap();
        assert!(!previous_executable_confirmed(&me, &previous_sha));
        assert!(ensure_no_pending_install(&data).is_err());
        std::fs::write(&me, b"unrelated executable").unwrap();
        assert!(!previous_executable_confirmed(&me, &previous_sha));
        std::fs::write(&me, b"old executable").unwrap();
        assert!(previous_executable_confirmed(&me, &previous_sha));
        assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::Normal);
        assert!(ensure_no_pending_install(&data).is_ok());
    }

    #[test]
    fn previous_binary_after_unconfirmed_start_still_requires_database_rollback() {
        let (root, _guard) = pending_fixture("previous-after-start");
        let (data, me) = install_fixture(&root);
        assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::Pending);
        std::fs::write(&me, b"old executable").unwrap();
        assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::RollBack);
        assert_eq!(pending(&data).starts, 1);
    }

    fn pending(data: &Path) -> PendingInstall {
        read_pending_install(data).unwrap().unwrap()
    }

    fn snapshot_count(data: &Path, prefix: &str) -> usize {
        std::fs::read_dir(data)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(prefix)
            })
            .count()
    }

    #[test]
    fn unconfirmed_install_rolls_back_database_and_executable_in_place() {
        let (root, _guard) = pending_fixture("rollback-in-place");
        let (data, me) = install_fixture(&root);
        let marker = pending(&data);
        assert_eq!(marker.starts, 0);
        assert_eq!(marker.from, crate::app::V);
        assert_eq!(
            marker.executable_sha256,
            hex::encode(Sha256::digest(b"new executable"))
        );
        assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::Pending);
        assert_eq!(pending(&data).starts, 1);
        // The new executable migrates and writes, then dies before confirming.
        {
            let c = rusqlite::Connection::open(data.join("office.db")).unwrap();
            c.execute_batch(
                "pragma journal_mode=wal; update kv set v='\"after\"' where k='fixture'; \
                 pragma user_version=999;",
            )
            .unwrap();
            // Keep a WAL sidecar on disk, as a crashed process would. On
            // Windows an open handle would block the rename a crash releases.
            if cfg!(windows) {
                drop(c);
            } else {
                std::mem::forget(c);
            }
        }
        assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::RollBack);
        let failed = rollback_in_place(&data, &me).unwrap();
        assert_eq!(std::fs::read(&me).unwrap(), b"old executable");
        assert!(read_pending_install(&data).unwrap().is_none());
        let db = crate::db::Db::open(&data.join("office.db")).unwrap();
        assert_eq!(db.kg("fixture"), json!("before"));
        drop(db);
        // The failed state is preserved for diagnosis, never deleted.
        let failed_db = rusqlite::Connection::open_with_flags(
            failed.join("office.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let version: i64 = failed_db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, 999);
        assert!(failed.join("rollback.json").is_file());
        assert_eq!(snapshot_count(&data, "update-backup-"), 1);
        assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::Normal);
    }

    #[test]
    fn healthy_start_confirms_once_and_keeps_the_new_executable() {
        let (root, _guard) = pending_fixture("confirm-install");
        let (data, me) = install_fixture(&root);
        assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::Pending);
        let db = crate::db::Db::open(&data.join("office.db")).unwrap();
        // Negative control: a database older than the snapshot is unhealthy.
        let schema: i64 = {
            let c = db.0.lock().unwrap();
            let v = c
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            c.pragma_update(None, "user_version", v - 1).unwrap();
            v
        };
        let a = std::sync::Arc::new(crate::app::App::new(db, data.clone(), 1, me.clone()));
        assert!(confirm_install(&a).is_err());
        assert_eq!(pending(&data).starts, 1);
        assert_eq!(a.db.kg("upd_confirmed"), Value::Null);
        a.db.0
            .lock()
            .unwrap()
            .pragma_update(None, "user_version", schema)
            .unwrap();
        confirm_install(&a).unwrap();
        assert!(read_pending_install(&data).unwrap().is_none());
        let record = a.db.kg("upd_confirmed");
        assert_eq!(record["version"], json!(crate::app::V));
        assert_eq!(record["recovery"], json!(pending_name(&data)));
        assert!(confirm_install(&a).is_err());
        drop(a);
        assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::Normal);
        assert_eq!(std::fs::read(&me).unwrap(), b"new executable");
    }

    fn pending_name(data: &Path) -> String {
        std::fs::read_dir(data)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with("update-backup-"))
            .unwrap()
    }

    #[test]
    fn rollback_refuses_tampered_pairs_and_unknown_executables_without_changes() {
        let (root, _guard) = pending_fixture("rollback-refused");
        let (data, me) = install_fixture(&root);
        assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::Pending);
        let live = std::fs::read(data.join("office.db")).unwrap();
        let recovery = data.join(pending_name(&data));
        let saved = std::fs::read(recovery_executable(&recovery)).unwrap();
        std::fs::write(recovery_executable(&recovery), b"tampered").unwrap();
        assert!(rollback_in_place(&data, &me).is_err());
        assert_eq!(std::fs::read(&me).unwrap(), b"new executable");
        assert_eq!(std::fs::read(data.join("office.db")).unwrap(), live);
        assert_eq!(pending(&data).starts, 1);
        assert_eq!(snapshot_count(&data, "update-failed-"), 0);
        std::fs::write(recovery_executable(&recovery), &saved).unwrap();
        // An executable attributable to neither side fails closed.
        std::fs::write(&me, b"unknown executable").unwrap();
        assert!(begin_startup(&data, &me).is_err());
        assert!(rollback_in_place(&data, &me).is_err());
        assert_eq!(std::fs::read(data.join("office.db")).unwrap(), live);
        assert_eq!(pending(&data).starts, 1);
        // Positive control: the restored pair is still usable.
        std::fs::write(&me, b"new executable").unwrap();
        rollback_in_place(&data, &me).unwrap();
        assert_eq!(std::fs::read(&me).unwrap(), b"old executable");
    }

    #[test]
    fn install_that_never_took_effect_clears_marker_without_touching_data() {
        let (root, _guard) = pending_fixture("install-not-taken");
        let (data, me) = install_fixture(&root);
        // Launch failed and the previous executable was restored.
        std::fs::write(&me, b"old executable").unwrap();
        let live = std::fs::read(data.join("office.db")).unwrap();
        assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::Normal);
        assert!(read_pending_install(&data).unwrap().is_none());
        assert_eq!(std::fs::read(data.join("office.db")).unwrap(), live);
        assert_eq!(snapshot_count(&data, "update-failed-"), 0);
    }

    #[test]
    fn pending_marker_rejects_ambiguous_or_unsafe_contents() {
        let sha = "a".repeat(64);
        let ok = format!(
            r#"{{"format":1,"recovery":"update-backup-{}","from":"1.0.0","executable_sha256":"{sha}","starts":0}}"#,
            "0".repeat(32)
        );
        assert!(PendingInstall::parse(&ok).is_ok());
        for bad in [
            ok.replace("update-backup-", "../update-backup-"),
            ok.replace(r#""starts":0"#, r#""starts":2"#),
            ok.replace(r#""starts":0"#, r#""starts":0,"starts":1"#),
            ok.replace(r#""format":1"#, r#""format":2"#),
            ok.replace(&sha, &"A".repeat(64)),
            ok.replace(r#""from":"1.0.0""#, r#""from":"""#),
            ok.replace('}', r#","extra":true}"#),
        ] {
            assert!(PendingInstall::parse(&bad).is_err(), "{bad}");
        }
        let (root, _guard) = pending_fixture("marker-invalid");
        let data = root.join("data");
        std::fs::write(data.join(PENDING_INSTALL), b"{not json").unwrap();
        let me = exe_path(&root);
        std::fs::write(&me, b"x").unwrap();
        assert!(begin_startup(&data, &me).is_err());
        assert!(rollback_in_place(&data, &me).is_err());
    }
}
