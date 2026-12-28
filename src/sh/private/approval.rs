//! Only a currently valid, independently signed worker scan admits private jobs.
//! The operator's local image pin and actual Docker checks are still required.
use super::{identifier, inspect, Image, Payload};
use base64::Engine;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const SETTING: &str = "APOLLO_OFFICE_WORKER_APPROVAL";
pub(super) const REFUSED: &str = "Private worker approval missing, expired or invalid";
const FORMAT: &str = "apollo-office.worker-security/v1";
const DAY: u64 = 86_400;
const MAX_BODY: usize = 8192;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    statement: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    format: String,
    repository: String,
    image_id: String,
    config: String,
    architecture: String,
    layers: Value,
    worker_tools: String,
    archive_sha256: String,
    trivy_result_sha256: String,
    independent_sha256: String,
    checked_at: u64,
    trivy_updated: u64,
    trivy_next: u64,
    osv_modified: u64,
    rustsec_updated: u64,
    trivy: BTreeMap<String, u64>,
    rust: BTreeMap<String, u64>,
    review_required: Vec<String>,
    unclassified: Vec<String>,
    worker_security_passed: bool,
    production_authorized: bool,
}

struct Window {
    checked: u64,
    until: u64,
}

impl Window {
    fn valid(&self, now: u64) -> bool {
        self.checked <= now && now < self.until
    }
}

fn now() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| REFUSED.into())
}

impl Report {
    fn check(self, image: &Image, at: u64) -> Result<(Payload, Window), String> {
        let hashes = [
            &self.archive_sha256,
            &self.trivy_result_sha256,
            &self.independent_sha256,
        ];
        if self.format != FORMAT
            || self.repository != "croquete1/ApolloOffice"
            || self.image_id != image.0
            || Image::parse(self.config).is_err()
            || !matches!(self.architecture.as_str(), "amd64" | "arm64")
            || !inspect::single_payload(&self.layers)
            || self.worker_tools != inspect::REVISION
            || !hashes.iter().all(|h| identifier(h))
            || hashes[0] == hashes[1]
            || hashes[1] == hashes[2]
            || hashes[2] == hashes[0]
            || self.trivy.len() != 4
            || !["LOW", "MEDIUM"]
                .iter()
                .all(|s| self.trivy.contains_key(*s))
            || self.trivy.get("CRITICAL") != Some(&0)
            || self.trivy.get("HIGH") != Some(&0)
            || self.rust.len() != 3
            || !["cargo", "fnm", "pnpm"]
                .iter()
                .all(|k| self.rust.get(*k).is_some_and(|n| *n > 0))
            || !self.review_required.is_empty()
            || !self.unclassified.is_empty()
            || !self.worker_security_passed
            || self.production_authorized
        {
            return Err(REFUSED.into());
        }
        let payload = Payload {
            arch: self.architecture,
            layers: self.layers,
        };
        if image
            .1
            .as_ref()
            .is_some_and(|expected| expected != &payload)
        {
            return Err(REFUSED.into());
        }
        let mut window = Window {
            checked: self.checked_at,
            until: self.trivy_next,
        };
        for (updated, lifetime) in [
            (self.trivy_updated, DAY),
            (self.osv_modified, DAY),
            (self.rustsec_updated, 7 * DAY),
        ] {
            if updated == 0 || updated > window.checked {
                return Err(REFUSED.into());
            }
            window.until = window
                .until
                .min(updated.checked_add(lifetime).ok_or(REFUSED)?);
        }
        if !window.valid(at) {
            return Err(REFUSED.into());
        }
        Ok((payload, window))
    }
}

fn read(path: &Path) -> Result<String, String> {
    crate::service_file::private_text(path, 1, (MAX_BODY * 2) as u64).map_err(|_| REFUSED.into())
}

fn unique(text: &str) -> Result<Value, String> {
    crate::codex_usage::unique_json(text).map_err(|_| REFUSED.into())
}

fn validate(
    raw: &str,
    key: Option<&str>,
    image: &Image,
    at: u64,
) -> Result<(String, Payload, Window), String> {
    let (body, data) = if let Some(key) = key {
        let envelope: Envelope = serde_json::from_value(unique(raw)?).map_err(|_| REFUSED)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(envelope.statement)
            .map_err(|_| REFUSED)?;
        let signed =
            crate::upd::check_sig(key, &bytes, &envelope.signature).map_err(|_| REFUSED)?;
        (String::from_utf8(bytes).map_err(|_| REFUSED)?, signed)
    } else {
        (raw.to_owned(), unique(raw)?)
    };
    if body.len() > MAX_BODY {
        return Err(REFUSED.into());
    }
    let report: Report = serde_json::from_value(data).map_err(|_| REFUSED)?;
    let (payload, window) = report.check(image, at)?;
    Ok((body, payload, window))
}

pub(crate) fn report(path: &Path, id: &str, signed: bool) -> Result<String, String> {
    let image = Image::parse(id.to_owned())?;
    let key = signed.then(crate::upd::trusted_public_key).transpose()?;
    Ok(validate(&read(path)?, key.as_deref(), &image, now()?)?.0)
}

pub(crate) struct Permit {
    image: Image,
    path: PathBuf,
    key: String,
    checked: Mutex<(String, Window)>,
    #[cfg(test)]
    _root: Option<crate::test_support::TempDirGuard>,
}

impl Permit {
    fn open(mut image: Image, path: PathBuf, key: String) -> Result<Self, String> {
        let raw = read(&path)?;
        let (_, payload, window) = validate(&raw, Some(&key), &image, now()?)?;
        image.1 = Some(payload);
        Ok(Self {
            image,
            path,
            key,
            checked: Mutex::new((raw, window)),
            #[cfg(test)]
            _root: None,
        })
    }

    fn refresh(&self) -> Result<std::sync::MutexGuard<'_, (String, Window)>, String> {
        // Recheck the protected handle on every admission. Rotation may renew
        // evidence for the same payload. Deletion or a broken renewal blocks it.
        let mut prior = self.checked.lock().map_err(|_| REFUSED)?;
        let raw = read(&self.path)?;
        let at = now()?;
        if raw != prior.0 {
            let (_, _, next) = validate(&raw, Some(&self.key), &self.image, at)?;
            if next.checked < prior.1.checked {
                return Err(REFUSED.into());
            }
            *prior = (raw, next);
        }
        if !prior.1.valid(at) {
            return Err(REFUSED.into());
        }
        Ok(prior)
    }

    pub(super) fn current(&self) -> Result<&Image, String> {
        drop(self.refresh()?);
        Ok(&self.image)
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn inventory(&self) -> Result<Value, String> {
        let prior = self.refresh()?;
        Ok(inventory(&prior.0, &prior.1))
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn inventory(raw: &str, window: &Window) -> Value {
    use sha2::{Digest, Sha256};
    serde_json::json!({
        "approval_sha256":hex::encode(Sha256::digest(raw.as_bytes())),
        "checked_at":window.checked,
        "expires_at":window.until,
    })
}

#[cfg(any(windows, target_os = "linux"))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DockerObservation {
    image_id: String,
    worker_tools: String,
    docker_server: String,
    linux_kernel: String,
    architecture: String,
    cpus: i64,
    memory_bytes: i64,
    cgroup_version: u32,
    seccomp: String,
}

/// Compare offline observations only. An inventory can never create a Permit.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn match_observation(
    path: &Path,
    docker: &Value,
    proof: &Value,
    observed_at: u64,
) -> Result<(), String> {
    let key = crate::upd::trusted_public_key()?;
    let raw = read(path)?;
    check_observation(&raw, &key, docker, proof, observed_at, now()?)
}

#[cfg(any(windows, target_os = "linux"))]
fn check_observation(
    raw: &str,
    key: &str,
    docker: &Value,
    proof: &Value,
    observed_at: u64,
    at: u64,
) -> Result<(), String> {
    let docker: DockerObservation = serde_json::from_value(docker.clone()).map_err(|_| REFUSED)?;
    let image = Image::parse(docker.image_id)?;
    let (_, payload, window) = validate(raw, Some(key), &image, at)?;
    if observed_at > at
        || !window.valid(observed_at)
        || proof != &inventory(raw, &window)
        || docker.worker_tools != inspect::REVISION
        || docker.architecture != payload.arch
        || docker.architecture != "amd64"
        || docker.cgroup_version != 2
        || docker.seccomp != "builtin"
        || !super::engine::capacity(
            docker.cpus,
            docker.memory_bytes,
            &docker.linux_kernel,
            &docker.docker_server,
        )
    {
        return Err(REFUSED.into());
    }
    Ok(())
}

pub(super) fn configured(image: Option<Image>) -> Result<Option<Permit>, String> {
    match (image, std::env::var_os(SETTING)) {
        (None, None) => Ok(None),
        (Some(pin), Some(file)) => {
            Permit::open(pin, PathBuf::from(file), crate::upd::trusted_public_key()?).map(Some)
        }
        _ => Err(REFUSED.into()),
    }
}

#[cfg(test)]
pub(super) mod tests;
