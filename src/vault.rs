use crate::app::App;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use serde_json::json;
use storage::Key;

mod storage;
pub(crate) use storage::prepare;

const B: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const LOST: &str = "The stored credential could not be authenticated. Restore the vault or re-enter this provider's key.";
const UNAVAILABLE: &str = "credential vault is unavailable";
const LIMIT: usize = 8192;

pub(crate) fn accepts(provider: &str, text: &str) -> bool {
    crate::prov::pv(provider).is_some_and(|p| p.key || provider == "cc")
        && text.len() <= LIMIT
        && text.bytes().all(|b| b.is_ascii_graphic())
}

fn binding(a: &App, n: &str) -> String {
    let id = a
        .coordinator
        .as_ref()
        .map(|c| c.instance())
        .unwrap_or("local");
    domain(id, n)
}

fn domain(id: &str, n: &str) -> String {
    format!("ApolloOffice/v2/{id}/{n}")
}

// A restored or replaced master key must authenticate existing records
// before any new credential can be committed with it.
fn consistent(db: &crate::db::Db, id: &str, key: &[u8; 32]) -> Result<(), String> {
    let c = db.0.lock().unwrap();
    let mut statement = c
        .prepare("select k,v from kv where k like 'sec:%'")
        .map_err(|_| UNAVAILABLE)?;
    let mut rows = statement.query([]).map_err(|_| UNAVAILABLE)?;
    while let Some(row) = rows.next().map_err(|_| UNAVAILABLE)? {
        let name = row
            .get_ref(0)
            .ok()
            .and_then(|v| v.as_str().ok())
            .and_then(|s| s.strip_prefix("sec:"))
            .filter(|s| accepts(s, ""))
            .ok_or(LOST)?;
        let raw = row
            .get_ref(1)
            .ok()
            .and_then(|v| v.as_str().ok())
            .filter(|s| s.len() <= 2 * LIMIT)
            .ok_or(LOST)?;
        let stored = serde_json::from_str::<String>(raw).map_err(|_| LOST)?;
        // Earlier unbound values are never decrypted or sent to a provider.
        if let Some(record) = stored.strip_prefix("v2:") {
            let bytes = B.decode(record).map_err(|_| LOST)?;
            let secret = zeroize::Zeroizing::new(dec(key, &domain(id, name), &bytes).ok_or(LOST)?);
            if secret.is_empty() || !accepts(name, &secret) {
                return Err(LOST.into());
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn valid_secret(db: &crate::db::Db, id: &str, secret: &str) -> bool {
    storage::decode(secret).is_ok_and(|key| consistent(db, id, &key).is_ok())
}

fn enc(k: &[u8; 32], aad: &str, p: &str) -> Result<Vec<u8>, String> {
    let c = Aes256Gcm::new(k.into());
    let nonce: [u8; 12] = rand::random();
    let mut out = nonce.to_vec();
    out.extend(
        c.encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: p.as_bytes(),
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| UNAVAILABLE)?,
    );
    Ok(out)
}

fn dec(k: &[u8; 32], aad: &str, b: &[u8]) -> Option<String> {
    if !(29..=LIMIT + 28).contains(&b.len()) {
        return None;
    }
    let c = Aes256Gcm::new(k.into());
    let p = c
        .decrypt(
            Nonce::from_slice(&b[..12]),
            Payload {
                msg: &b[12..],
                aad: aad.as_bytes(),
            },
        )
        .ok()?;
    String::from_utf8(p).ok()
}

fn vk(a: &App, create: bool) -> Result<Key, String> {
    let mut cached = a.vk.lock().unwrap();
    let instance = a.coordinator.as_ref().map(|c| c.instance());
    if let Some(key) = cached.as_ref() {
        if instance.is_some() && storage::key(&a.dd, instance, false)? != *key {
            return Err(LOST.into());
        }
        return Ok(key.clone());
    }
    let has =
        a.db.try_n("select count(*) from kv where k like 'sec:%'", crate::pa![])
            .map(|count| count > 0)
            .map_err(|error| {
                eprintln!("vault credential inventory failed: {error}");
                UNAVAILABLE.to_string()
            })?;
    let key = storage::key(&a.dd, instance, create && !has)?;
    *cached = Some(key.clone());
    Ok(key)
}

pub fn get(a: &App, n: &str) -> Result<String, String> {
    if !accepts(n, "") {
        return Err(UNAVAILABLE.into());
    }
    let v = a.db.try_kg(&format!("sec:{n}")).map_err(|error| {
        eprintln!("vault credential read failed: {error}");
        UNAVAILABLE.to_string()
    })?;
    let Some(v) = v else { return Ok(String::new()) };
    // Legacy values authenticate no provider. Re-entry is required rather
    // than silently trusting the row name to choose a network destination.
    let text = v
        .as_str()
        .and_then(|s| s.strip_prefix("v2:"))
        .filter(|s| s.len() <= (LIMIT + 28).div_ceil(3) * 4)
        .ok_or(LOST)?;
    let bytes = B.decode(text).map_err(|_| LOST)?;
    dec(&*vk(a, false)?, &binding(a, n), &bytes)
        .filter(|s| !s.is_empty() && accepts(n, s))
        .ok_or_else(|| LOST.into())
}

pub fn put(a: &App, n: &str, v: &str) -> Result<(), String> {
    if !accepts(n, v) {
        return Err("invalid provider credential".into());
    }
    let key = format!("sec:{n}");
    if v.is_empty() {
        return a.db.try_kd(&key).map_err(|error| {
            eprintln!("vault credential removal failed: {error}");
            "provider credential could not be removed".to_string()
        });
    }
    let master = vk(a, true)?;
    consistent(
        &a.db,
        a.coordinator
            .as_ref()
            .map(|c| c.instance())
            .unwrap_or("local"),
        &master,
    )?;
    let bytes = enc(&master, &binding(a, n), v)?;
    a.db.try_ks(&key, &json!(format!("v2:{}", B.encode(bytes))))
        .map_err(|error| {
            eprintln!("vault credential save failed: {error}");
            "provider credential could not be saved".to_string()
        })
}

pub fn has(a: &App, n: &str) -> bool {
    accepts(n, "")
        && a.db
            .kg(&format!("sec:{n}"))
            .as_str()
            .is_some_and(|s| s.starts_with("v2:"))
}

#[cfg(test)]
mod t {
    use crate::app::App;
    use crate::db::Db;

    fn app() -> App {
        let app = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        *app.vk.lock().unwrap() = Some(super::Key::new([7; 32]));
        app
    }

    struct TestDirectory(std::path::PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("apollo-vault-{}", rand::random::<u64>()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn provider_swap_is_rejected_and_invalid_keys_are_never_stored() {
        let app = app();
        super::put(&app, "anthropic", "one-provider").unwrap();
        app.db
            .try_ks("sec:groq", &app.db.kg("sec:anthropic"))
            .unwrap();
        assert!(super::get(&app, "groq").is_err());
        assert_eq!(super::get(&app, "anthropic").unwrap(), "one-provider");
        for (provider, key) in [("unknown", "value"), ("groq", "x\ny"), ("groq", "x\0y")] {
            assert!(super::put(&app, provider, key).is_err());
        }
    }

    #[test]
    fn legacy_entry_must_be_reentered_and_invalid_updates_preserve_the_replacement() {
        use aes_gcm::aead::{Aead, KeyInit};
        use aes_gcm::{Aes256Gcm, Nonce};
        use base64::Engine;
        let a = app();
        let mut raw = vec![0; 12];
        let cipher = Aes256Gcm::new_from_slice(&[7; 32]).unwrap();
        raw.extend(
            cipher
                .encrypt(Nonce::from_slice(&[0; 12]), b"legacy".as_ref())
                .unwrap(),
        );
        let legacy = serde_json::json!(super::B.encode(raw));
        a.db.try_ks("sec:anthropic", &legacy).unwrap();
        assert!(super::get(&a, "anthropic").is_err());
        assert_eq!(a.db.kg("sec:anthropic"), legacy);
        assert!(!super::has(&a, "anthropic"));
        super::put(&a, "anthropic", "reentered").unwrap();
        assert!(super::has(&a, "anthropic"));
        for value in ["bad\rvalue", " x", "   ", &"x".repeat(super::LIMIT + 1)] {
            assert!(super::put(&a, "anthropic", value).is_err());
            assert_eq!(super::get(&a, "anthropic").unwrap(), "reentered");
        }
        let envelope = a.db.kg("sec:anthropic");
        let bytes = super::B
            .decode(envelope.as_str().unwrap().strip_prefix("v2:").unwrap())
            .unwrap();
        assert!(super::dec(&[7; 32], "ApolloOffice/v2/another/anthropic", &bytes).is_none());
    }

    #[test]
    fn replacing_the_master_cannot_split_records_between_keys() {
        let a = app();
        super::put(&a, "anthropic", "one").unwrap();
        let exact = a.db.kg("sec:anthropic");
        *a.vk.lock().unwrap() = Some(super::Key::new([8; 32]));
        assert!(super::put(&a, "anthropic", "replacement").is_err());
        assert!(super::put(&a, "groq", "other").is_err());
        assert_eq!(exact, a.db.kg("sec:anthropic"));
        assert!(!super::has(&a, "groq"));
        *a.vk.lock().unwrap() = Some(super::Key::new([7; 32]));
        super::put(&a, "groq", "other").unwrap();
        assert_eq!(super::get(&a, "groq").unwrap(), "other");
        assert_eq!(super::get(&a, "anthropic").unwrap(), "one");
    }

    #[test]
    fn rt() {
        let k = [7u8; 32];
        let e = super::enc(&k, "test-provider", "sk-secret").unwrap();
        assert_eq!(super::dec(&k, "test-provider", &e).unwrap(), "sk-secret");
        assert!(super::dec(&[8u8; 32], "test-provider", &e).is_none());
    }

    #[test]
    fn ignored_secret_insert_returns_error_without_creating_secret() {
        let app = app();
        app.db
            .0
            .lock()
            .unwrap()
            .execute_batch(
                "create trigger ignore_secret_insert before insert on kv
                 when new.k='sec:anthropic'
                 begin select raise(ignore); end;",
            )
            .unwrap();

        assert_eq!(
            super::put(&app, "anthropic", "new-secret").unwrap_err(),
            "provider credential could not be saved"
        );
        assert!(app.db.kg("sec:anthropic").is_null());
    }

    #[test]
    fn ignored_secret_update_returns_error_and_preserves_previous_secret() {
        let app = app();
        super::put(&app, "anthropic", "old-secret").unwrap();
        let previous = app.db.kg("sec:anthropic");
        app.db
            .0
            .lock()
            .unwrap()
            .execute_batch(
                "create trigger ignore_secret_update before update on kv
                 when old.k='sec:anthropic'
                 begin select raise(ignore); end;",
            )
            .unwrap();

        assert_eq!(
            super::put(&app, "anthropic", "new-secret").unwrap_err(),
            "provider credential could not be saved"
        );
        assert_eq!(app.db.kg("sec:anthropic"), previous);
        assert_eq!(super::get(&app, "anthropic").unwrap(), "old-secret");
    }

    #[test]
    fn ignored_secret_delete_returns_error_and_preserves_previous_secret() {
        let app = app();
        super::put(&app, "anthropic", "old-secret").unwrap();
        let previous = app.db.kg("sec:anthropic");
        app.db
            .0
            .lock()
            .unwrap()
            .execute_batch(
                "create trigger ignore_secret_delete before delete on kv
                 when old.k='sec:anthropic'
                 begin select raise(ignore); end;",
            )
            .unwrap();

        assert_eq!(
            super::put(&app, "anthropic", "").unwrap_err(),
            "provider credential could not be removed"
        );
        assert_eq!(app.db.kg("sec:anthropic"), previous);
        assert_eq!(super::get(&app, "anthropic").unwrap(), "old-secret");
    }

    #[test]
    fn database_inventory_failure_does_not_create_a_new_vault_key() {
        let directory = TestDirectory::new();
        let app = App::new(Db::mem(), directory.0.clone(), 1, "x".into());
        app.db
            .0
            .lock()
            .unwrap()
            .execute_batch("drop table kv")
            .unwrap();

        assert_eq!(
            super::vk(&app, true).unwrap_err(),
            "credential vault is unavailable"
        );
        assert!(app.vk.lock().unwrap().is_none());
        assert!(!directory.0.join("vault.key").exists());
    }
    #[test]
    fn malformed_vault_record_is_not_missing_credential() {
        let app = app();
        app.db.run(
            "insert into kv(k,v) values(?,?)",
            crate::pa!["sec:anthropic".to_string(), "not-json".to_string()],
        );

        assert_eq!(
            super::get(&app, "anthropic").unwrap_err(),
            "credential vault is unavailable"
        );
    }
    #[test]
    fn secret_put_and_delete_are_readable_and_idempotent() {
        let app = app();
        super::put(&app, "anthropic", "sk-secret").unwrap();
        assert_eq!(super::get(&app, "anthropic").unwrap(), "sk-secret");
        super::put(&app, "anthropic", "").unwrap();
        assert_eq!(super::get(&app, "anthropic").unwrap(), "");
        super::put(&app, "anthropic", "").unwrap();
    }
    #[test]
    fn database_read_failure_is_not_missing_credential() {
        let app = app();
        app.db
            .0
            .lock()
            .unwrap()
            .execute_batch("drop table kv")
            .unwrap();

        assert_eq!(
            super::get(&app, "anthropic").unwrap_err(),
            "credential vault is unavailable"
        );
    }
}
