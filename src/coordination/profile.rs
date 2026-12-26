use super::{identifier, Coordinator, LIMIT};
use crate::github_http::{Error, GitHub, Result};

#[cfg(windows)]
fn credential(instance: &str) -> Result<String> {
    // A generic credential under the service account, outside the data directory.
    let target = format!("ApolloOffice/coordination/{instance}");
    keyring::Entry::new_with_target(&target, "ApolloOffice", instance)
        .and_then(|entry| entry.get_password())
        .map_err(|_| Error::Unavailable)
}

#[cfg(unix)]
fn credential(_instance: &str) -> Result<String> {
    let path =
        std::env::var_os("APOLLO_OFFICE_COORDINATION_TOKEN_FILE").ok_or(Error::Unavailable)?;
    read_secret(std::path::Path::new(&path))
}

#[cfg(unix)]
fn read_secret(path: &std::path::Path) -> Result<String> {
    use std::{
        fs::OpenOptions,
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    if !path.is_absolute() || path.canonicalize().as_deref().ok() != Some(path) {
        return Err(Error::Invalid);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| Error::Unavailable)?;
    let meta = file.metadata().map_err(|_| Error::Unavailable)?;
    // SAFETY: geteuid has no arguments and cannot fail.
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.nlink() != 1
        || !matches!(meta.mode() & 0o7777, 0o400 | 0o600)
        || !(20..=512).contains(&meta.len())
    {
        return Err(Error::Invalid);
    }
    let mut secret = String::new();
    file.take(513)
        .read_to_string(&mut secret)
        .map_err(|_| Error::Unavailable)?;
    if secret.len() as u64 != meta.len() {
        return Err(Error::Invalid);
    }
    Ok(secret)
}

#[cfg(not(any(windows, unix)))]
fn credential(_: &str) -> Result<String> {
    Err(Error::Unavailable)
}

pub(super) async fn load() -> Result<Option<Coordinator>> {
    let path = std::env::var_os("APOLLO_OFFICE_COORDINATION_TOKEN_FILE");
    let instance = match std::env::var("APOLLO_OFFICE_PRIVATE_INSTALLATION") {
        Err(std::env::VarError::NotPresent) if path.is_none() => return Ok(None),
        Ok(id) if identifier(&id, 32) => id,
        _ => return Err(Error::Invalid),
    };
    if (cfg!(windows) && path.is_some())
        || std::env::var_os("APOLLO_OFFICE_INBOUND_REPORTS").is_some_and(|s| s != "0")
        || std::env::var_os("APOLLO_OFFICE_ACTIONS_POLL").is_some_and(|s| s != "1")
    {
        return Err(Error::Invalid);
    }
    let secret = credential(&instance)?;
    let secret = secret.trim_end_matches(['\r', '\n']);
    if !secret.starts_with("github_pat_") {
        return Err(Error::Invalid);
    }
    let ordinary = crate::sh::gh(&["auth", "token", "--hostname", "github.com"], 30)
        .await
        .map_err(|_| Error::Unavailable)?;
    if ordinary.trim().is_empty() || ordinary.trim() == secret {
        return Err(Error::Revoked);
    }
    let api = GitHub::new(secret, LIMIT)?;
    Ok(Some(Coordinator {
        instance,
        api: super::Backend::GitHub(api),
    }))
}

#[cfg(all(test, unix))]
#[test]
fn secret_file_requires_an_owner_only_regular_file() {
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
    };
    let dir =
        std::env::temp_dir().join(format!("apollo-credential-{:032x}", rand::random::<u128>()));
    fs::create_dir(&dir).unwrap();
    let _clean = crate::test_support::TempDirGuard::new(dir.clone());
    let file = dir.join("credential");
    fs::write(&file, "x".repeat(32)).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(read_secret(&file), Err(Error::Invalid));
    fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(read_secret(&file).is_ok());
    symlink(&file, dir.join("sym")).unwrap();
    assert!(read_secret(&dir.join("sym")).is_err());
    fs::hard_link(&file, dir.join("other")).unwrap();
    assert!(read_secret(&file).is_err());
}
