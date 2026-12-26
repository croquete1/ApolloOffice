//! Evidence kept with the installation and its backup. Hashes in a recovery
//! receipt protect against corruption, but cannot authenticate an executable.
use super::{asset, channel, distribution, read_bounded_update, storage, MAX_UPDATE_BYTES};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{io, path::Path};

const CURRENT: &str = "installed-release.json";
const NEXT: &str = "next-release.json";

#[derive(PartialEq)]
pub(super) struct Proof(Value);

fn invalid() -> io::Error {
    io::Error::other("signed release evidence absent or invalid")
}

fn private() -> bool {
    std::env::var_os("APOLLO_OFFICE_PRIVATE_INSTALLATION").is_some()
}

fn exists(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

impl Proof {
    pub(super) fn from_state(state: &Value) -> Self {
        Self(json!({"manifest_body":state["manifest_body"],"manifest_sig":state["manifest_sig"]}))
    }

    fn from_dir(dir: &Path, name: &str) -> io::Result<Self> {
        storage::directory(dir)?;
        let bytes = read_bounded_update(storage::open(&dir.join(name))?, 192 * 1024)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
        let data = crate::codex_usage::unique_json(text).map_err(|_| invalid())?;
        if data.as_object().map(|m| m.len()) != Some(2) {
            return Err(invalid());
        }
        Ok(Self(data))
    }

    fn verify(&self, file: &Path) -> io::Result<Value> {
        if std::env::var_os("APOLLO_SIGNING_KEY_FILE").is_some() {
            return Err(io::Error::other(
                "keep the signing key off the application host",
            ));
        }
        let key = channel::key().map_err(|_| invalid())?;
        let (m, _) = super::signed_manifest(&self.0, &key).map_err(|_| invalid())?;
        distribution::paired(&m, true).map_err(|_| invalid())?;
        let bytes = read_bounded_update(storage::open(file)?, MAX_UPDATE_BYTES)?;
        distribution::verify_asset(&m, asset(), &bytes, true).map_err(|_| invalid())?;
        Ok(m)
    }

    fn write(&self, dir: &Path, name: &str) -> io::Result<()> {
        storage::replace(&dir.join(name), self.0.to_string().as_bytes())?;
        if Self::from_dir(dir, name)? != *self {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn activate(&self, dd: &Path) -> io::Result<()> {
        self.write(dd, CURRENT)
    }
}

pub(super) fn required(dd: &Path) -> io::Result<bool> {
    Ok(private() || exists(&dd.join(CURRENT))?)
}

fn authenticated(dir: &Path, name: &str, file: &Path, current: bool) -> io::Result<Proof> {
    storage::installed(file)?;
    let proof = Proof::from_dir(dir, name)?;
    let m = proof.verify(file)?;
    if current && m["v"] != crate::app::V {
        return Err(invalid());
    }
    Ok(proof)
}

pub(super) fn candidate(
    dd: &Path,
    me: &Path,
    pending: &super::PendingInstall,
    current: bool,
) -> io::Result<Option<Proof>> {
    let dir = dd.join(&pending.recovery);
    if required(dd)? || exists(&dir.join(CURRENT))? || exists(&dir.join(NEXT))? {
        authenticated(&dir, NEXT, me, current).map(Some)
    } else {
        Ok(None)
    }
}

pub(crate) fn boot(dd: &Path, me: &Path, pending: bool) -> io::Result<()> {
    if pending {
        let marker = super::read_pending_install(dd)?.ok_or_else(invalid)?;
        candidate(dd, me, &marker, true)?;
    } else if required(dd)? {
        authenticated(dd, CURRENT, me, true)?;
    }
    Ok(())
}

pub(super) fn restored(dd: &Path, me: &Path) -> io::Result<()> {
    if required(dd)? {
        authenticated(dd, CURRENT, me, false)?;
    }
    Ok(())
}

pub(super) fn installed(dd: &Path, me: &Path) -> io::Result<Proof> {
    authenticated(dd, CURRENT, me, true)
}

pub(super) fn backup(
    dd: &Path,
    dir: &Path,
    next: Option<&Proof>,
    staged: &Path,
    previous: &Path,
) -> io::Result<()> {
    if let Some(next) = next {
        let prior = installed(dd, previous)?;
        prior.write(dir, CURRENT)?;
        next.verify(staged)?;
        next.write(dir, NEXT)?;
    } else if required(dd)? {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn previous(dir: &Path, required: bool) -> io::Result<Option<Proof>> {
    if required || private() || exists(&dir.join(CURRENT))? || exists(&dir.join(NEXT))? {
        return authenticated(dir, CURRENT, &super::recovery_executable(dir), false).map(Some);
    }
    Ok(None)
}

pub(crate) fn register(
    dd: &Path,
    me: &Path,
    dir: &Path,
    version: &str,
    commit: &str,
) -> io::Result<()> {
    if version != crate::app::V {
        return Err(invalid());
    }
    storage::installed(me)?;
    let expected = distribution::manifest(dir, version, commit, true).map_err(|_| invalid())?;
    let body = distribution::read(dir, distribution::INDEX, 128 * 1024).map_err(|_| invalid())?;
    let sig = distribution::read(dir, distribution::SIGNATURE, 4096).map_err(|_| invalid())?;
    let proof = Proof(
        json!({"manifest_body":STANDARD.encode(body),"manifest_sig":std::str::from_utf8(&sig).map_err(|_|invalid())?}),
    );
    if proof.verify(me)? != expected {
        return Err(invalid());
    }
    let current = dd.join(CURRENT);
    if exists(&current)? {
        if installed(dd, me)? != proof {
            return Err(io::Error::other("another release is already registered"));
        }
    } else {
        proof.activate(dd)?;
    }
    boot(dd, me, false)
}
