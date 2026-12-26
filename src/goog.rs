use crate::app::Ax;
use crate::db::now;
use crate::session::{self, Session};
use base64::Engine;
use rusqlite::{Error, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use zeroize::Zeroizing;

mod exchange;
use exchange::Identity;

// This fork must use an explicitly configured OAuth client. Client IDs are
// public, but embedding an upstream client ID or secret would bind users to
// credentials they cannot rotate in their own Google Cloud project.
fn cfg() -> (String, String) {
    let value = |name| {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    };
    (
        value("APOLLO_OFFICE_GOOGLE_ID"),
        value("APOLLO_OFFICE_GOOGLE_SECRET"),
    )
}

pub fn available() -> bool {
    let (id, secret) = cfg();
    !id.is_empty() && !secret.is_empty()
}

fn ue(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn redir(a: &Ax) -> String {
    format!("http://127.0.0.1:{}/auth/google/cb", a.port)
}

pub fn linked(a: &Ax) -> Value {
    a.db.kg("google")
}

const GOOGLE_OAUTH_STATE_TTL_MS: i64 = 10 * 60 * 1_000;
const MAX_PENDING_GOOGLE_OAUTH_STATES: usize = 128;

pub(crate) struct Challenge {
    pub(crate) url: String,
    pub(crate) browser: String,
}

enum Intent {
    Login(String),
    Link(Session),
}

pub(crate) struct Pending {
    verifier: Option<Zeroizing<String>>,
    browser_hash: [u8; 32],
    intent: Intent,
    expires: i64,
}

pub(crate) enum Outcome {
    Linked,
    SignedIn(String),
}

fn store_pending_state(
    pending: &mut HashMap<String, Pending>,
    state: String,
    request: Pending,
    at: i64,
) {
    pending.retain(|_, entry| entry.expires > at);
    if pending.len() >= MAX_PENDING_GOOGLE_OAUTH_STATES {
        if let Some(oldest) = pending
            .iter()
            .min_by_key(|(_, entry)| entry.expires)
            .map(|(key, _)| key.clone())
        {
            pending.remove(&oldest);
        }
    }
    pending.insert(state, request);
}

// The callback must return through the browser that started this request.
// A link also remains bound to its original, still-active local session.
pub(crate) fn start(a: &Ax, session: Option<Session>) -> Option<Challenge> {
    let (id, secret) = cfg();
    if id.is_empty() || secret.is_empty() {
        return None;
    }
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let state = hex::encode(rand::random::<[u8; 16]>());
    let browser = hex::encode(rand::random::<[u8; 32]>());
    let verifier = Zeroizing::new(b64.encode(rand::random::<[u8; 32]>()));
    let challenge = b64.encode(Sha256::digest(verifier.as_bytes()));
    let mut pending = a.oa.lock().unwrap();
    let intent = match session {
        Some(s) => {
            if a.db.try_kg_strict("google").ok()?.is_some()
                || !s.local_active(&a.db.0.lock().unwrap())
            {
                return None;
            }
            Intent::Link(s)
        }
        None => {
            let previous = a.db.try_kg_strict("google").ok()??;
            Intent::Login(
                previous["sub"]
                    .as_str()
                    .filter(|v| !v.is_empty())?
                    .to_owned(),
            )
        }
    };
    let at = now();
    store_pending_state(
        &mut pending,
        state.clone(),
        Pending {
            verifier: Some(verifier),
            intent,
            browser_hash: Sha256::digest(browser.as_bytes()).into(),
            expires: at.saturating_add(GOOGLE_OAUTH_STATE_TTL_MS),
        },
        at,
    );
    let url = format!("https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&state={state}&code_challenge={challenge}&code_challenge_method=S256&prompt=select_account", ue(&id), ue(&redir(a)), ue("openid email"));
    Some(Challenge { url, browser })
}

fn begin(a: &Ax, state: &str, browser: &str) -> Option<Zeroizing<String>> {
    if !session::valid_code(state) || browser.len() != 64 {
        return None;
    }
    let mut pending = a.oa.lock().unwrap();
    let entry = pending.get_mut(state)?;
    let hash: [u8; 32] = Sha256::digest(browser.as_bytes()).into();
    if entry.expires <= now() || entry.browser_hash != hash {
        return None;
    }
    if let Intent::Link(s) = &entry.intent {
        if !s.local_active(&a.db.0.lock().unwrap()) {
            return None;
        }
    }
    // Consume the verifier once. Keep the reservation until completion so
    // logout or unlink can cancel even a request already at the provider.
    entry.verifier.take()
}

pub(crate) async fn back(a: &Ax, code: &str, state: &str, browser: &str) -> Option<Outcome> {
    let verifier = begin(a, state, browser)?;
    let identity = exchange::identify(a, code, &verifier).await;
    finish(a, state, identity)
}

fn finish(a: &Ax, state: &str, identity: Option<Identity>) -> Option<Outcome> {
    let mut pending = a.oa.lock().unwrap();
    let request = pending.remove(state)?;
    let id = identity?;
    if request.expires <= now() || request.verifier.is_some() {
        return None;
    }
    match request.intent {
        Intent::Link(owner) => {
            link(a, &owner, &id.sub, &id.email).ok()?;
            pending.clear();
            Some(Outcome::Linked)
        }
        Intent::Login(sub) if sub == id.sub => session(&a.db, &sub).ok()?.map(Outcome::SignedIn),
        _ => None,
    }
}

fn link(a: &Ax, owner: &Session, sub: &str, em: &str) -> rusqlite::Result<()> {
    let mut c = a.db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let data = json!({"sub": sub, "email": em, "t": now()}).to_string();
    if !owner.local_active(&tx)
        || tx.execute(
            "insert into kv(k,v) values('google',?) on conflict(k) do nothing",
            [&data],
        )? != 1
    {
        return Err(Error::InvalidQuery);
    }
    let raw: Option<String> = tx
        .query_row("select v from kv where k='google'", [], |r| r.get(0))
        .optional()?;
    if raw.as_ref() != Some(&data) || !owner.local_active(&tx) {
        return Err(Error::InvalidQuery);
    }
    tx.commit()?;
    crate::app::chg();
    Ok(())
}

pub(crate) fn unlink(a: &Ax, owner: &Session) -> rusqlite::Result<()> {
    let mut pending = a.oa.lock().unwrap();
    let mut c = a.db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !owner.local_active(&tx)
        || tx.execute("delete from kv where k='google'", [])? != 1
        || !owner.local_active(&tx)
    {
        return Err(Error::InvalidQuery);
    }
    // Legacy sessions carry no authentication provenance. End all of them.
    session::revoke_tx(&tx, true)?;
    if tx.query_row(
        "select exists(select 1 from kv where k='google')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(Error::InvalidQuery);
    }
    tx.commit()?;
    pending.clear();
    crate::app::chg();
    Ok(())
}

pub(crate) fn logout(a: &Ax) -> rusqlite::Result<()> {
    let mut pending = a.oa.lock().unwrap();
    session::revoke_all(&a.db)?;
    pending.clear();
    Ok(())
}

// Check the linked identity inside the session transaction, including all
// persisted bytes after the session write, so triggers cannot swap it.
fn session(db: &crate::db::Db, sub: &str) -> rusqlite::Result<Option<String>> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let saved = || {
        tx.query_row("select v from kv where k='google'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()
    };
    let Some(raw) = saved()? else { return Ok(None) };
    let current = crate::codex_usage::unique_json(&raw).map_err(|_| Error::InvalidQuery)?;
    if sub.is_empty() || current["sub"].as_str() != Some(sub) {
        return Ok(None);
    }
    let cookie = session::Audience::Local.issue_session(&tx)?;
    if saved()?.as_ref() != Some(&raw) {
        return Err(Error::InvalidQuery);
    }
    tx.commit()?;
    Ok(Some(cookie))
}

#[cfg(test)]
mod t {
    use super::*;
    use crate::{app::App, db::Db, session::Audience};
    const STATE: &str = "0123456789abcdef0123456789abcdef";
    const BROWSER: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

    fn app() -> Ax {
        std::sync::Arc::new(App::new(
            Db::mem(),
            std::env::temp_dir(),
            8181,
            std::env::temp_dir(),
        ))
    }

    fn signed_in(a: &Ax) -> Session {
        let code = Audience::Local.issue_code(&a.db).unwrap();
        let token = Audience::Local.redeem(&a.db, &code).unwrap().unwrap();
        Audience::Local.authenticate(&a.db, &token).unwrap()
    }

    fn request(intent: Intent, expires: i64) -> Pending {
        Pending {
            intent,
            expires,
            verifier: Some(Zeroizing::new("verifier".into())),
            browser_hash: Sha256::digest(BROWSER.as_bytes()).into(),
        }
    }

    fn identity() -> Identity {
        Identity {
            sub: "chosen".into(),
            email: "chosen@example.invalid".into(),
        }
    }

    fn admit(a: &Ax, intent: Intent) {
        let at = now();
        store_pending_state(
            &mut a.oa.lock().unwrap(),
            STATE.to_string(),
            request(intent, at + 60_000),
            at,
        );
        assert!(begin(a, STATE, &"0".repeat(64)).is_none());
        assert_eq!(begin(a, STATE, BROWSER).unwrap().as_str(), "verifier");
        assert!(begin(a, STATE, BROWSER).is_none());
    }

    #[test]
    fn google_link_requires_the_identity_on_disk() {
        for fault in [
            "create trigger veto before insert on kv when new.k='google' begin select raise(ignore); end",
            "create trigger veto after insert on kv when new.k='google' begin update kv set v='{}' where k='google'; end",
            "create trigger veto after insert on kv when new.k='google' begin delete from ses; end"
        ]{
            let a=app();
            let original=signed_in(&a);
            a.db.0.lock().unwrap().execute_batch(fault).unwrap();
            assert!(super::link(&a,&original,"chosen","chosen@example.invalid").is_err());
            assert!(original.active(&a.db));
            assert_eq!(a.db.n("select count(*) from kv where k='google'",crate::pa![]),0);
            a.db.0.lock().unwrap().execute_batch("drop trigger veto").unwrap();
            super::link(&a,&original,"chosen","chosen@example.invalid").unwrap();
            assert_eq!(linked(&a)["sub"],"chosen");
            assert!(super::link(&a,&original,"another","other@example.invalid").is_err());
            assert_eq!(linked(&a)["sub"],"chosen");
        }
    }

    #[test]
    fn stale_browser_login_or_link_is_never_committed() {
        let a = app();
        for change in ["logout", "expiry", "session", "provider"] {
            admit(&a, Intent::Link(signed_in(&a)));
            let id = match change {
                "logout" => {
                    logout(&a).unwrap();
                    Some(identity())
                }
                "expiry" => {
                    a.oa.lock().unwrap().get_mut(STATE).unwrap().expires = now();
                    Some(identity())
                }
                "session" => {
                    session::revoke_all(&a.db).unwrap();
                    Some(identity())
                }
                _ => None,
            };
            assert!(finish(&a, STATE, id).is_none());
            assert!(finish(&a, STATE, Some(identity())).is_none());
            assert!(linked(&a).is_null());
        }
        admit(&a, Intent::Link(signed_in(&a)));
        assert!(matches!(
            finish(&a, STATE, Some(identity())),
            Some(Outcome::Linked)
        ));
        admit(&a, Intent::Login("chosen".into()));
        logout(&a).unwrap();
        assert!(finish(&a, STATE, Some(identity())).is_none());
        assert_eq!(a.db.n("select count(*) from ses", crate::pa![]), 0);
        admit(&a, Intent::Login("chosen".into()));
        let Some(Outcome::SignedIn(cookie)) = finish(&a, STATE, Some(identity())) else {
            panic!("authorized account rejected")
        };
        let active = Audience::Local.authenticate(&a.db, &cookie).unwrap();
        admit(&a, Intent::Login("chosen".into()));
        a.db.0.lock().unwrap().execute_batch("create trigger veto before delete on kv when old.k='google' begin select raise(ignore); end").unwrap();
        assert!(unlink(&a, &active).is_err());
        assert!(active.active(&a.db));
        assert_eq!(linked(&a)["sub"], "chosen");
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger veto")
            .unwrap();
        unlink(&a, &active).unwrap();
        assert!(linked(&a).is_null());
        assert!(!active.active(&a.db));
        assert!(finish(&a, STATE, Some(identity())).is_none());
    }

    #[test]
    fn pending_google_oauth_states_are_bounded_and_evict_the_oldest() {
        use std::collections::HashMap;

        let mut pending = HashMap::new();
        for index in 0..super::MAX_PENDING_GOOGLE_OAUTH_STATES {
            let state = format!("state-{index}");
            super::store_pending_state(
                &mut pending,
                state,
                request(
                    Intent::Login("subject".into()),
                    index as i64 + GOOGLE_OAUTH_STATE_TTL_MS,
                ),
                index as i64,
            );
        }
        assert_eq!(pending.len(), super::MAX_PENDING_GOOGLE_OAUTH_STATES);

        super::store_pending_state(
            &mut pending,
            "new-state".into(),
            request(
                Intent::Link(signed_in(&app())),
                1000 + GOOGLE_OAUTH_STATE_TTL_MS,
            ),
            1_000,
        );

        assert_eq!(pending.len(), super::MAX_PENDING_GOOGLE_OAUTH_STATES);
        assert!(!pending.contains_key("state-0"));
        assert!(pending.contains_key("state-1"));
        assert!(pending.contains_key("new-state"));
    }

    #[test]
    fn pending_google_oauth_states_remove_expired_entries_before_eviction() {
        use std::collections::HashMap;

        let mut pending = HashMap::new();
        for index in 0..(super::MAX_PENDING_GOOGLE_OAUTH_STATES - 1) {
            pending.insert(
                format!("live-{index}"),
                request(Intent::Login("subject".into()), 1_001 + index as i64),
            );
        }
        pending.insert(
            "expired-at-boundary".into(),
            request(Intent::Login("subject".into()), 1_000),
        );

        super::store_pending_state(
            &mut pending,
            "new-state".into(),
            request(
                Intent::Link(signed_in(&app())),
                1000 + GOOGLE_OAUTH_STATE_TTL_MS,
            ),
            1_000,
        );

        assert_eq!(pending.len(), super::MAX_PENDING_GOOGLE_OAUTH_STATES);
        assert!(!pending.contains_key("expired-at-boundary"));
        assert!(pending.contains_key("live-0"));
        assert!(pending.contains_key("new-state"));
    }

    #[test]
    fn google_session_rechecks_identity_and_rolls_back_on_storage_failure() {
        let db = crate::db::Db::mem();
        db.ks("google", &serde_json::json!({"sub":"current"}));
        assert!(super::session(&db, "previous").unwrap().is_none());
        db.run("insert into ses(id,exp) values('expired',0)", crate::pa![]);
        db.0.lock().unwrap().execute_batch(
            "create trigger fail_session before insert on ses begin select raise(abort,'injected'); end;",
        ).unwrap();
        assert!(super::session(&db, "current").is_err());
        assert_eq!(db.n("select count(*) from ses", crate::pa![]), 1);
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger fail_session")
            .unwrap();
        assert!(super::session(&db, "current").unwrap().is_some());
        assert_eq!(db.n("select count(*) from ses", crate::pa![]), 1);
        db.kd("google");
        assert!(super::session(&db, "current").unwrap().is_none());
    }

    #[test]
    fn enc() {
        assert_eq!(super::ue("openid email"), "openid%20email");
        assert_eq!(
            super::ue("http://127.0.0.1:1/a"),
            "http%3A%2F%2F127.0.0.1%3A1%2Fa"
        );
    }
}
