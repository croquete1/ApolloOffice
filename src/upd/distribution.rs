//! The private distribution contains exactly one Linux and one Windows x64
//! executable. The signing key is never read from the distribution.
use super::{native, storage, MAX_UPDATE_BYTES};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) const WINDOWS: &str = "apollo-office-windows-x64.exe";
pub(super) const LINUX: &str = "apollo-office-linux-x64";
const ASSETS: [&str; 2] = [LINUX, WINDOWS];
pub(super) const INDEX: &str = "latest.json";
pub(super) const SIGNATURE: &str = "latest.json.sig";
const FORMAT: &str = "apollo-office.private/v1";
const REPOSITORY: &str = "croquete1/ApolloOffice";

pub(super) fn validate_identity(version: &str, commit: &str) -> Result<(), String> {
    let parsed = semver::Version::parse(version).map_err(|_| "invalid private release version")?;
    if !parsed.pre.is_empty()
        || !parsed.build.is_empty()
        || version.len() > 20
        || version.split('.').any(|v| v.len() > 6)
        || commit.len() != 40
        || commit.bytes().all(|b| b == b'0')
        || !commit
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("invalid private release identity".into());
    }
    Ok(())
}

pub(super) fn paired(manifest: &Value, required: bool) -> Result<bool, String> {
    if !required
        && ["format", "repository", "sizes"]
            .iter()
            .all(|k| manifest.get(k).is_none())
        && !ASSETS
            .iter()
            .all(|asset| manifest["files"].get(asset).is_some())
    {
        return Ok(false);
    }
    if manifest.as_object().map(|m| m.len()) != Some(6)
        || manifest["format"] != FORMAT
        || manifest["repository"] != REPOSITORY
        || ["files", "sizes"]
            .iter()
            .any(|key| manifest[key].as_object().map(|m| m.len()) != Some(2))
    {
        return Err("invalid private release manifest".into());
    }
    validate_identity(
        manifest["v"].as_str().unwrap_or_default(),
        manifest["source_commit"].as_str().unwrap_or_default(),
    )?;
    for name in ASSETS {
        if !manifest["files"][name]
            .as_str()
            .is_some_and(super::valid_sha256)
            || !manifest["sizes"][name]
                .as_u64()
                .is_some_and(super::valid_staged_size)
        {
            return Err("invalid private release inventory".into());
        }
    }
    Ok(true)
}

pub(super) fn verify_asset(
    m: &Value,
    name: &str,
    bytes: &[u8],
    private: bool,
) -> Result<(), String> {
    if !super::valid_staged_size(bytes.len() as u64)
        || m["files"][name] != hex::encode(Sha256::digest(bytes))
    {
        return Err("release does not match the signed checksum".into());
    }
    if paired(m, private)? {
        if m["sizes"][name].as_u64() != Some(bytes.len() as u64) {
            return Err("release size mismatch".into());
        }
        native::validate(
            bytes,
            name,
            m["v"].as_str().unwrap_or_default(),
            m["source_commit"].as_str().unwrap_or_default(),
        )?;
    }
    Ok(())
}

pub(super) fn partner(name: &str) -> Result<&'static str, String> {
    match name {
        WINDOWS => Ok(LINUX),
        LINUX => Ok(WINDOWS),
        _ => Err("unsupported private release target".into()),
    }
}

pub(super) fn directory(dir: &Path) -> Result<(), String> {
    if !dir.is_absolute() || dir.file_name().is_none() {
        return Err("an absolute local release directory is required".into());
    }
    #[cfg(windows)]
    if !matches!(dir.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)))
    {
        return Err("a local release volume is required".into());
    }
    for path in dir.ancestors() {
        if path.components().next_back() == Some(std::path::Component::ParentDir) {
            return Err("invalid release directory".into());
        }
        storage::directory(path).map_err(|_| "unsafe or missing release directory")?;
    }
    Ok(())
}

pub(super) fn inventory(dir: &Path, signed: bool) -> Result<(), String> {
    directory(dir)?;
    let mut expected = ASSETS.to_vec();
    if signed {
        expected.extend([INDEX, SIGNATURE]);
    }
    let invalid = "unexpected release directory contents";
    for entry in std::fs::read_dir(dir).map_err(|_| invalid)? {
        let entry = entry.map_err(|_| invalid)?;
        let name = entry.file_name();
        let idx = expected.iter().position(|f| **f == name).ok_or(invalid)?;
        storage::open(&entry.path()).map_err(|_| invalid)?;
        expected.swap_remove(idx);
    }
    if !expected.is_empty() {
        return Err(invalid.into());
    }
    Ok(())
}

pub(super) fn read(dir: &Path, name: &str, limit: usize) -> Result<Vec<u8>, String> {
    if !matches!(name, WINDOWS | LINUX | INDEX | SIGNATURE) {
        return Err("unexpected release asset".into());
    }
    directory(dir)?;
    let file = storage::open(&dir.join(name)).map_err(|_| "cannot open release asset")?;
    super::read_bounded_update(file, limit).map_err(|_| "cannot read release asset".into())
}

pub(super) fn manifest(
    dir: &Path,
    version: &str,
    commit: &str,
    verify: bool,
) -> Result<Value, String> {
    Ok(checked(dir, version, commit, verify)?.0)
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn match_installations(
    dir: &Path,
    version: &str,
    commit: &str,
    windows: &Value,
    linux: &Value,
) -> Result<String, String> {
    let (manifest, digest) = checked(dir, version, commit, true)?;
    let digest = digest.ok_or("missing signed release digest")?;
    for (asset, record) in [(WINDOWS, windows), (LINUX, linux)] {
        let expected = json!({
            "version": version,
            "source_commit": commit,
            "asset": asset,
            "asset_sha256": manifest["files"][asset],
            "manifest_sha256": digest,
        });
        if record != &expected {
            return Err("installation does not match signed release".into());
        }
    }
    Ok(digest)
}

fn checked(
    dir: &Path,
    version: &str,
    commit: &str,
    verify: bool,
) -> Result<(Value, Option<String>), String> {
    validate_identity(version, commit)?;
    inventory(dir, verify)?;
    let mut expected = json!({"format":FORMAT,"repository":REPOSITORY,"source_commit":commit,
        "v":version,"files":{},"sizes":{}});
    let signed = if verify {
        let key = super::channel::key()?;
        let body = read(dir, INDEX, 128 * 1024)?;
        let sig = String::from_utf8(read(dir, SIGNATURE, 4 * 1024)?)
            .map_err(|_| "invalid signature encoding")?;
        let m = super::check_sig(&key, &body, &sig)?;
        paired(&m, true)?;
        if m["v"] != version || m["source_commit"] != commit {
            return Err("unexpected signed release identity".into());
        }
        Some((m, hex::encode(Sha256::digest(&body))))
    } else {
        None
    };
    for name in ASSETS {
        let bin = read(dir, name, MAX_UPDATE_BYTES)?;
        native::validate(&bin, name, version, commit)?;
        expected["files"][name] = json!(hex::encode(Sha256::digest(&bin)));
        expected["sizes"][name] = json!(bin.len());
    }
    if signed.as_ref().is_some_and(|(m, _)| m != &expected) {
        return Err("signed release files do not match".into());
    }
    inventory(dir, verify)?;
    Ok((expected, signed.map(|(_, digest)| digest)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pair() -> Value {
        let mut m = json!({"format":FORMAT,"repository":REPOSITORY,"v":"0.10.17",
            "source_commit":"b".repeat(40),"files":{},"sizes":{}});
        for name in ASSETS {
            m["files"][name] = json!("a".repeat(64));
            m["sizes"][name] = json!(123);
        }
        m
    }
    #[test]
    fn private_manifest_requires_exact_pair_no_downgrade_and_canonical_identity() {
        let m = pair();
        assert_eq!(paired(&m, true), Ok(true));
        assert_eq!(paired(&m, false), Ok(true));
        for key in [
            "format",
            "repository",
            "v",
            "source_commit",
            "files",
            "sizes",
        ] {
            let mut broken = m.clone();
            broken.as_object_mut().unwrap().remove(key);
            assert!(paired(&broken, false).is_err());
        }
        for (key, value) in [
            ("format", json!("v0")),
            ("repository", json!("other/ApolloOffice")),
            ("v", json!("v0.10.17")),
            ("v", json!("0.10.17+other")),
            ("v", json!("0.10.17-rc1")),
            ("v", json!("0.10.000017")),
            ("v", json!("0.10.1000000")),
            ("extra", json!(false)),
            ("source_commit", json!("0".repeat(40))),
            ("source_commit", json!("B".repeat(40))),
        ] {
            let mut broken = m.clone();
            broken[key] = value;
            assert!(paired(&broken, true).is_err());
        }
        for name in ASSETS {
            for value in [
                json!(false),
                json!("123"),
                json!(0),
                json!(MAX_UPDATE_BYTES + 1),
                json!(123.0),
            ] {
                let mut broken = m.clone();
                broken["sizes"][name] = value;
                assert!(paired(&broken, true).is_err());
            }
            for field in ["sizes", "files"] {
                let mut broken = m.clone();
                let val = broken[field].as_object_mut().unwrap().remove(name).unwrap();
                broken[field]["extra"] = val;
                assert!(paired(&broken, true).is_err());
            }
        }
        let legacy = json!({"v":m["v"],"files":{(LINUX):m["files"][LINUX]}});
        assert_eq!(paired(&legacy, false), Ok(false));
        assert!(paired(&legacy, true).is_err());
    }
}
