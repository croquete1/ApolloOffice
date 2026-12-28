//! The choice of key store is explicit. Errors never select another store.
use super::{B, LOST, UNAVAILABLE};
use base64::Engine;
use rand::RngCore;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

pub(super) type Key = Zeroizing<[u8; 32]>;
type Secret = Zeroizing<String>;

pub(super) fn decode(text: &str) -> Result<Key, String> {
    let value = text.strip_suffix('\n').unwrap_or(text);
    if value.len() != 44 {
        return Err(LOST.into());
    }
    let mut key = Key::default();
    let len = B
        .decode_slice(value, key.as_mut())
        .map_err(|_| LOST.to_string())?;
    if len != 32 || *key == [0; 32] {
        return Err(LOST.into());
    }
    Ok(key)
}

fn load(
    read: impl Fn() -> Result<Option<Secret>, String>,
    create: impl FnOnce(&str) -> Result<(), String>,
    allow_new: bool,
) -> Result<Key, String> {
    match read()? {
        Some(text) => return decode(&text),
        None if !allow_new => return Err(LOST.into()),
        None => {}
    }
    let mut key = Key::default();
    rand::rngs::OsRng
        .try_fill_bytes(&mut *key)
        .map_err(|_| UNAVAILABLE.to_string())?;
    let encoded = Secret::new(B.encode(key.as_slice()));
    create(&encoded)?;
    let check = read()?.ok_or(UNAVAILABLE)?;
    if check != encoded {
        return Err(UNAVAILABLE.into());
    }
    decode(&check)
}

fn from_file(path: &Path, allow_new: bool) -> Result<Key, String> {
    load(
        || match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Ok(meta) if meta.is_file() => crate::service_file::private_text(path, 44, 45)
                .map(Secret::new)
                .map(Some)
                .map_err(|_| UNAVAILABLE.into()),
            _ => Err(UNAVAILABLE.into()),
        },
        |key| {
            crate::service_file::Temporary::write(path, key)
                .and_then(|temp| temp.persist())
                .map_err(|_| UNAVAILABLE.into())
        },
        allow_new,
    )
}

#[cfg(windows)]
fn keyring(dd: &Path, instance: Option<&str>, allow_new: bool) -> Result<Key, String> {
    use crate::windows_secret::{Entry, Purpose};
    use sha2::{Digest, Sha256};
    let entry = match instance {
        Some(id) => Entry::new(Purpose::Vault, id),
        None => Entry::legacy(&hex::encode(
            &Sha256::digest(dd.display().to_string().as_bytes())[..8],
        )),
    }
    .map_err(|_| UNAVAILABLE)?;
    load(
        || entry.read().map_err(|_| UNAVAILABLE.into()),
        |s| entry.create(s).map_err(|_| UNAVAILABLE.into()),
        allow_new,
    )
}

#[cfg(target_os = "macos")]
fn keyring(dd: &Path, instance: Option<&str>, allow_new: bool) -> Result<Key, String> {
    use sha2::{Digest, Sha256};
    let entry = match instance {
        Some(id) => {
            keyring::Entry::new_with_target(&format!("ApolloOffice/vault/{id}"), "ApolloOffice", id)
        }
        None => {
            let legacy = hex::encode(&Sha256::digest(dd.display().to_string().as_bytes())[..8]);
            keyring::Entry::new("ApolloOffice", &legacy)
        }
    }
    .map_err(|_| UNAVAILABLE)?;
    load(
        || match entry.get_password() {
            Ok(value) => Ok(Some(Secret::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(UNAVAILABLE.into()),
        },
        |value| entry.set_password(value).map_err(|_| UNAVAILABLE.into()),
        allow_new,
    )
}

#[derive(PartialEq, Debug)]
enum Store {
    #[cfg(any(windows, target_os = "macos"))]
    Native,
    File(PathBuf),
    #[cfg(unix)]
    Provisioned(Option<PathBuf>),
}

fn store(
    dd: &Path,
    private: bool,
    setting: Option<&std::ffi::OsStr>,
    external: Option<PathBuf>,
    reset: bool,
) -> Result<Store, String> {
    let file = dd.join("vault.key");
    if reset || setting.is_some_and(|v| v != "file") || (private && setting.is_some()) {
        return Err(UNAVAILABLE.into());
    }
    if private || external.is_some() {
        if setting.is_some()
            || !matches!(file.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
        {
            return Err(UNAVAILABLE.into());
        }
        #[cfg(unix)]
        {
            if let Some(path) = &external {
                if !path.is_absolute()
                    || path.starts_with(dd)
                    || path.canonicalize().map_err(|_| UNAVAILABLE)? != *path
                {
                    return Err(UNAVAILABLE.into());
                }
            }
            return Ok(Store::Provisioned(external));
        }
        #[cfg(windows)]
        {
            if external.is_some() {
                return Err(UNAVAILABLE.into());
            }
            return Ok(Store::Native);
        }
    }
    #[cfg(any(windows, target_os = "macos"))]
    if setting.is_none() {
        if !matches!(file.symlink_metadata(), Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
            return Err(UNAVAILABLE.into());
        }
        return Ok(Store::Native);
    }
    Ok(Store::File(file))
}

fn configured(dd: &Path, private: bool) -> Result<Store, String> {
    store(
        dd,
        private,
        std::env::var_os("APOLLO_OFFICE_VAULT").as_deref(),
        std::env::var_os("APOLLO_OFFICE_VAULT_KEY_FILE").map(PathBuf::from),
        std::env::var_os("APOLLO_OFFICE_VAULT_RESET").is_some(),
    )
}

pub(crate) fn prepare(dd: &Path, private: bool) -> Result<(), String> {
    let choice = configured(dd, private)?;
    #[cfg(unix)]
    if let Store::Provisioned(Some(path)) = &choice {
        from_file(path, false)?;
    }
    #[cfg(windows)]
    let _ = choice;
    Ok(())
}

pub(super) fn key(dd: &Path, instance: Option<&str>, allow_new: bool) -> Result<Key, String> {
    match configured(dd, instance.is_some())? {
        #[cfg(any(windows, target_os = "macos"))]
        Store::Native => keyring(dd, instance, allow_new),
        Store::File(path) => from_file(&path, allow_new),
        #[cfg(unix)]
        Store::Provisioned(Some(path)) => from_file(&path, false),
        #[cfg(unix)]
        Store::Provisioned(None) => {
            Err("configure a private vault key file before storing API credentials".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::fs;

    #[test]
    fn unavailable_or_inconsistent_store_cannot_authorize_creation_or_fallback() {
        let written = Cell::new(0);
        let write = |_: &str| {
            written.set(written.get() + 1);
            Ok(())
        };
        for error in [
            Ok(None),
            Err(UNAVAILABLE.to_string()),
            Ok(Some(Secret::new("broken".into()))),
        ] {
            assert!(load(|| error.clone(), write, false).is_err());
        }
        assert!(load(|| Err(UNAVAILABLE.to_string()), write, true).is_err());
        assert!(load(|| Ok(Some(Secret::new(B.encode([0; 32])))), write, true).is_err());
        assert_eq!(written.get(), 0);
        assert!(load(|| Ok(None), |_| Err(UNAVAILABLE.to_string()), true).is_err());
        assert!(load(|| Ok(None), write, true).is_err());
        assert_eq!(written.get(), 1);

        let saved = RefCell::new(None);
        let read = || Ok(saved.borrow().clone());
        assert!(load(
            read,
            |_| {
                saved.replace(Some(Secret::new(B.encode([5; 32]))));
                Ok(())
            },
            true
        )
        .is_err());
        saved.replace(None);
        let key = load(
            read,
            |s| {
                saved.replace(Some(Secret::new(s.to_owned())));
                Ok(())
            },
            true,
        )
        .unwrap();
        assert_eq!(
            load(read, |_| panic!("overwrote a key"), false).unwrap(),
            key
        );
    }

    fn service() -> (PathBuf, crate::test_support::TempDirGuard) {
        let dir = std::env::temp_dir().join(format!("ao-keys-{:032x}", rand::random::<u128>()));
        crate::prepare_data_dir(&dir).unwrap();
        let guard = crate::test_support::TempDirGuard::new(dir.clone());
        (dir, guard)
    }

    #[test]
    fn invalid_or_aliased_key_is_never_replaced() {
        let (dir, _guard) = service();
        let path = dir.join("vault.key");
        assert!(from_file(&path, false).is_err());
        assert!(!path.exists());
        fs::create_dir(&path).unwrap();
        assert!(from_file(&path, true).is_err());
        fs::remove_dir(&path).unwrap();
        let original = from_file(&path, true).unwrap();
        assert_eq!(from_file(&path, false).unwrap(), original);
        let alias = dir.join("alias");
        fs::hard_link(&path, &alias).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert!(from_file(&path, true).is_err());
        assert_eq!(fs::read(&alias).unwrap(), bytes);
        fs::remove_file(alias).unwrap();
        fs::write(&path, "broken").unwrap();
        assert!(from_file(&path, true).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"broken");
    }

    #[test]
    fn explicit_stores_shadowing_and_reset_are_fail_closed() {
        let (dir, _guard) = service();
        let name = std::ffi::OsStr::new("file");
        let file = dir.join("vault.key");
        assert!(store(&dir, true, Some(name), None, false).is_err());
        assert!(store(&dir, false, None, None, true).is_err());
        assert!(store(
            &dir,
            false,
            Some(std::ffi::OsStr::new("unknown")),
            None,
            false
        )
        .is_err());
        assert_eq!(
            store(&dir, false, Some(name), None, false).unwrap(),
            Store::File(file.clone())
        );
        assert!(store(&dir, true, None, None, false).is_ok());
        fs::write(&file, b"broken").unwrap();
        assert!(store(&dir, true, None, None, false).is_err());
        #[cfg(windows)]
        assert!(store(&dir, false, None, None, false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn external_store_requires_private_independent_regular_key() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let (dir, _guard) = service();
        let (outside, _external_guard) = service();
        let file = outside.join("master");
        let text = B.encode([33; 32]);
        let key = from_file(&file, true).unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o7777,
            0o600
        );
        assert_eq!(from_file(&file, false).unwrap(), key);
        let choice = |path: &Path| store(&dir, true, None, Some(path.to_owned()), false);
        assert_eq!(
            choice(&file).unwrap(),
            Store::Provisioned(Some(file.clone()))
        );
        let inner = dir.join("master");
        fs::write(&inner, &text).unwrap();
        assert!(choice(&inner).is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(from_file(&file, true).is_err());
        fs::write(&file, format!("{text}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(*from_file(&file, false).unwrap(), [33; 32]);
        let alias = outside.join("alias");
        symlink(&file, &alias).unwrap();
        assert!(choice(&alias).is_err());
        assert!(from_file(&alias, true).is_err());
        symlink(outside.join("absent"), dir.join("vault.key")).unwrap();
        assert!(choice(&file).is_err());
        assert!(from_file(&dir.join("vault.key"), true).is_err());
        assert!(!outside.join("absent").exists());
    }
}
