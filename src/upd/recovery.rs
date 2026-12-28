//! Bind an update to the exact snapshot it created. This checksum is local
//! continuity evidence. Release authentication remains independent.

use super::{
    asset, proof, read_bounded_update, recovery_executable, recovery_hash, storage, valid_sha256,
};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::path::Path;

const LEGACY: u64 = 1;
const BOUND: u64 = 2;
pub(super) const PREFIX: &str = "update-backup-v2-";
const MAX_RECEIPT_BYTES: usize = 16 * 1024;

#[derive(serde::Serialize, PartialEq)]
pub(super) struct Receipt {
    format: u64,
    asset: &'static str,
    pub(super) schema: i64,
    pub(super) database_sha256: String,
    pub(super) executable_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_release_sha256: Option<String>,
}

#[derive(PartialEq)]
struct Verified {
    pair: Receipt,
    bytes: Vec<u8>,
    previous: Option<proof::Proof>,
}

// The snapshot and the live database must agree on more than page layout.
// quick_check skips index consistency and integrity_check omits foreign keys.
pub(super) fn verified_schema(tx: &rusqlite::Transaction<'_>) -> io::Result<i64> {
    let integrity = tx.query_one("pragma main.integrity_check(1)", [], |row| {
        row.get::<_, String>(0)
    });
    if !matches!(integrity.as_deref(), Ok("ok")) {
        return Err(io::Error::other("database integrity check failed"));
    }
    let references = tx
        .prepare("pragma main.foreign_key_check")
        .and_then(|mut check| {
            // An unknown PRAGMA can silently return no rows.
            if check.column_count() != 4 {
                return Err(rusqlite::Error::InvalidQuery);
            }
            check.exists([])
        });
    if !matches!(references, Ok(false)) {
        return Err(io::Error::other("database relationship check failed"));
    }
    tx.query_one("pragma main.user_version", [], |row| row.get(0))
        .map_err(|_| io::Error::other("database schema unavailable"))
}

pub(super) fn snapshot_schema(c: &mut rusqlite::Connection) -> io::Result<i64> {
    let tx = c.transaction().map_err(io::Error::other)?;
    let schema = verified_schema(&tx)?;
    tx.commit().map_err(io::Error::other)?;
    Ok(schema)
}

fn inspect(dir: &Path, format: u64, previous: Option<&proof::Proof>) -> io::Result<Receipt> {
    storage::directory(dir)?;
    let database = dir.join("office.db");
    let executable = recovery_executable(dir);
    // A logical snapshot is self-contained; never accept external journals.
    for suffix in ["office.db-wal", "office.db-shm", "office.db-journal"] {
        match std::fs::symlink_metadata(dir.join(suffix)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
            Ok(_) => return Err(io::Error::other("recovery database has sidecars")),
        }
    }
    let db_hash = recovery_hash(&database)?;
    let executable_hash = recovery_hash(&executable)?;
    let mut c = crate::db::security::open(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let version = snapshot_schema(&mut c)?;
    Ok(Receipt {
        format,
        asset: asset(),
        schema: version,
        database_sha256: db_hash,
        executable_sha256: executable_hash,
        previous_release_sha256: if format == BOUND {
            previous.map(proof::Proof::fingerprint)
        } else {
            None
        },
    })
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn write(dir: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join("recovery.json"))?;
    file.write_all(bytes)?;
    file.sync_all()
}

pub(super) fn seal(
    dir: &Path,
    database_sha: &str,
    executable_sha: &str,
    previous: Option<&proof::Proof>,
) -> io::Result<String> {
    let pair = inspect(dir, BOUND, previous)?;
    if pair.database_sha256 != database_sha || pair.executable_sha256 != executable_sha {
        return Err(io::Error::other("recovery pair changed during preparation"));
    }
    let bytes = serde_json::to_vec(&pair).map_err(io::Error::other)?;
    let pin = digest(&bytes);
    write(dir, &bytes)?;
    verify(dir, Some(&pin), previous.is_some())?;
    Ok(pin)
}

fn read(dir: &Path, pin: Option<&str>, signed: bool) -> io::Result<Verified> {
    storage::directory(dir)?;
    let path = dir.join("recovery.json");
    if !std::fs::symlink_metadata(&path)?.file_type().is_file() {
        return Err(io::Error::other("invalid recovery receipt file"));
    }
    let bytes = read_bounded_update(storage::open(&path)?, MAX_RECEIPT_BYTES)?;
    let format = match pin {
        Some(sha) if valid_sha256(sha) && digest(&bytes) == sha => BOUND,
        Some(_) => return Err(io::Error::other("incorrect recovery receipt SHA-256")),
        None => LEGACY,
    };
    let raw = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
    let expected = crate::codex_usage::unique_json(raw).map_err(io::Error::other)?;
    if expected.get("format").and_then(serde_json::Value::as_u64) != Some(format)
        || (format == LEGACY
            && dir
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(PREFIX)))
    {
        return Err(io::Error::other(
            "recovery format mismatch or missing receipt SHA-256",
        ));
    }
    // A detached export has no service configuration or next-release proof.
    // Its pinned receipt must still require the original signed release.
    let required = signed || expected.get("previous_release_sha256").is_some();
    let previous = proof::previous(dir, required)?;
    let actual = inspect(dir, format, previous.as_ref())?;
    if expected != serde_json::to_value(&actual).map_err(io::Error::other)? {
        return Err(io::Error::other("recovery receipt mismatch"));
    }
    Ok(Verified {
        pair: actual,
        bytes,
        previous,
    })
}

pub(super) fn verify(
    dir: &Path,
    pin: Option<&str>,
    signed: bool,
) -> io::Result<(Receipt, Option<proof::Proof>)> {
    let verified = read(dir, pin, signed)?;
    Ok((verified.pair, verified.previous))
}

// Export only into a new directory. No live database, executable, or
// credentials are replaced; the operator can inspect the restored pair first.
pub fn export_recovery(source: &Path, destination: &Path, pin: Option<&str>) -> io::Result<()> {
    let expected = read(source, pin, false)?;
    super::create_recovery_dir(destination)?;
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
        io::copy(&mut input, &mut output)?;
        output.set_permissions(input.metadata()?.permissions())?;
        output.sync_all()?;
    }
    if expected.pair
        != inspect(
            destination,
            expected.pair.format,
            expected.previous.as_ref(),
        )?
    {
        return Err(io::Error::other("exported recovery pair mismatch"));
    }
    if let Some(signed) = &expected.previous {
        signed.activate(destination)?;
    }
    write(destination, &expected.bytes)?;
    if read(destination, pin, expected.previous.is_some())? != expected {
        return Err(io::Error::other("exported recovery receipt changed"));
    }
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
