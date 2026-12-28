//! Credentials for the dashboard. The tunnel and the local HTTP server have
//! distinct audiences even when both are reached from the same browser.
use crate::db::{now, Db};
use rusqlite::{
    params, Connection, Error, OptionalExtension, Result, Transaction, TransactionBehavior,
};
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, SocketAddrV4};

const MINUTE: i64 = 60_000;
pub(crate) const LOCAL_SECONDS: i64 = 30 * 86_400;
pub(crate) const VPN_SECONDS: i64 = 3_600;

#[derive(Clone)]
pub(crate) enum Audience {
    Local,
    Vpn {
        instance: String,
        listener: SocketAddrV4,
        peer: Ipv4Addr,
    },
}

pub(crate) struct Session {
    id: String,
    expires: i64,
    audience: Audience,
}

fn require(condition: bool) -> Result<()> {
    condition.then_some(()).ok_or(Error::InvalidQuery)
}

pub(crate) fn tunnel_online(signal: &tokio::sync::watch::Receiver<bool>) -> bool {
    *signal.borrow() && signal.has_changed().is_ok()
}

impl Session {
    pub(crate) fn dashboard_active(
        &self,
        c: &Connection,
        tunnel: Option<&tokio::sync::watch::Receiver<bool>>,
    ) -> bool {
        let online = match self.audience {
            Audience::Local => tunnel.is_none(),
            Audience::Vpn { .. } => tunnel.is_some_and(tunnel_online),
        };
        online && self.active_in(c)
    }

    pub(crate) fn active(&self, db: &Db) -> bool {
        self.active_in(&db.0.lock().unwrap())
    }

    pub(crate) fn local_active(&self, c: &Connection) -> bool {
        matches!(self.audience, Audience::Local) && self.active_in(c)
    }

    fn active_in(&self, c: &Connection) -> bool {
        let at = now();
        self.expires > at
            && self.expires <= at + self.audience.seconds() * 1000
            && self.audience.check(c).is_ok()
            && c.query_row(
                "select exists(select 1 from ses where id=? and exp=? and typeof(exp)='integer')",
                params![self.id, self.expires],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false)
    }
}

impl Audience {
    fn check(&self, c: &Connection) -> Result<()> {
        if let Self::Vpn { instance, .. } = self {
            require(c.query_row(
                "select exists(select 1 from private_installation where slot=1 and instance=?)",
                [instance],
                |r| r.get(0),
            )?)?;
        }
        Ok(())
    }

    fn digest(&self, purpose: &str, raw: &str) -> String {
        let tag = match self {
            Self::Local => "local".to_owned(),
            Self::Vpn {
                instance,
                listener,
                peer,
            } => format!("vpn/{instance}/{listener}/{peer}"),
        };
        let mut h = Sha256::new();
        h.update(b"apollo-office/dashboard/v1\0");
        h.update(purpose.as_bytes());
        h.update([0]);
        h.update(tag.as_bytes());
        h.update([0]);
        h.update(raw.as_bytes());
        let area = match self {
            Self::Local => "local",
            Self::Vpn { .. } => "vpn",
        };
        format!("ao:v1:{area}:{}", hex::encode(h.finalize()))
    }

    fn seconds(&self) -> i64 {
        match self {
            Self::Local => LOCAL_SECONDS,
            Self::Vpn { .. } => VPN_SECONDS,
        }
    }

    fn link_lifetime(&self) -> i64 {
        match self {
            Self::Local => 10 * MINUTE,
            Self::Vpn { .. } => 5 * MINUTE,
        }
    }

    // Legacy values are accepted only on loopback. A stored digest contains
    // colons and therefore cannot be submitted as a legacy bearer credential.
    fn legacy<'a>(&self, raw: &'a str) -> Option<&'a str> {
        matches!(self, Self::Local).then_some(raw)
    }

    pub(crate) fn authenticate(&self, db: &Db, raw: &str) -> Option<Session> {
        if raw.is_empty()
            || raw.len() > 128
            || !raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || (!matches!(self, Self::Local) && !hex_code(raw, 64))
        {
            return None;
        }
        let c = db.0.lock().unwrap();
        self.check(&c).ok()?;
        let key = self.digest("session", raw);
        let mut st = c
            .prepare_cached("select id, exp from ses where id in (?1,?2)")
            .ok()?;
        let mut rows = st.query(params![key, self.legacy(raw)]).ok()?;
        let row = rows.next().ok()??;
        let id: String = row.get(0).ok()?;
        let expires: i64 = row.get(1).ok()?;
        let at = now();
        if rows.next().ok()?.is_some() || expires <= at || expires > at + self.seconds() * 1000 {
            return None;
        }
        Some(Session {
            id,
            expires,
            audience: self.clone(),
        })
    }

    pub(crate) fn issue_code(&self, db: &Db) -> Result<String> {
        let code = hex::encode(rand::random::<[u8; 16]>());
        let hash = self.digest("link", &code);
        let mut c = db.0.lock().unwrap();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.check(&tx)?;
        let at = now();
        let exp = at + self.link_lifetime();
        tx.execute("delete from lnk where exp<=?", [at])?;
        require(tx.execute("insert into lnk(c,exp) values(?,?)", params![hash, exp])? == 1)?;
        require(tx.query_row(
            "select exists(select 1 from lnk where c=? and exp=? and typeof(exp)='integer')",
            params![hash, exp],
            |row| row.get(0),
        )?)?;
        self.check(&tx)?;
        tx.commit()?;
        Ok(code)
    }

    pub(crate) fn issue_session(&self, tx: &Transaction<'_>) -> Result<String> {
        self.check(tx)?;
        let raw = hex::encode(rand::random::<[u8; 32]>());
        let id = self.digest("session", &raw);
        let at = now();
        let exp = at + self.seconds() * 1000;
        tx.execute("delete from ses where exp<=?", [at])?;
        require(tx.execute("insert into ses(id,exp) values(?,?)", params![id, exp])? == 1)?;
        require(tx.query_row(
            "select exists(select 1 from ses where id=? and exp=? and typeof(exp)='integer')",
            params![id, exp],
            |row| row.get(0),
        )?)?;
        self.check(tx)?;
        Ok(raw)
    }

    pub(crate) fn redeem(&self, db: &Db, raw: &str) -> Result<Option<String>> {
        if !valid_code(raw) {
            return Ok(None);
        }
        let mut c = db.0.lock().unwrap();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.check(&tx)?;
        let hash = self.digest("link", raw);
        let legacy = self.legacy(raw);
        let at = now();
        let eligible: Option<(String, i64)> = tx
            .query_row(
                "select c,exp from lnk where c in (?1,?2)",
                params![hash, legacy],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((id, expires)) = eligible else {
            return Ok(None);
        };
        if expires <= at || expires > at + self.link_lifetime() {
            return Ok(None);
        }
        require(tx.execute("delete from lnk where c=? and exp=?", params![id, expires])? == 1)?;
        let session = self.issue_session(&tx)?;
        // A trigger on the session write can restore a consumed link.
        require(!tx.query_row(
            "select exists(select 1 from lnk where c in (?1,?2))",
            params![hash, legacy],
            |row| row.get::<_, bool>(0),
        )?)?;
        tx.commit()?;
        Ok(Some(session))
    }
}

pub(crate) fn valid_code(raw: &str) -> bool {
    hex_code(raw, 32)
}

fn hex_code(raw: &str, n: usize) -> bool {
    raw.len() == n
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub(crate) fn revoke_tx(tx: &Transaction<'_>, all: bool) -> Result<()> {
    // All credentials on initial private enrollment or manual sign-out,
    // just the tunnel credentials on normal restarts and tunnel loss.
    tx.execute("delete from lnk where ? or c glob 'ao:v1:vpn:*'", [all])?;
    tx.execute("delete from ses where ? or id glob 'ao:v1:vpn:*'", [all])?;
    require(!tx.query_row(
        "select exists(select 1 from ses where ?1 or id glob 'ao:v1:vpn:*')
                        or exists(select 1 from lnk where ?1 or c glob 'ao:v1:vpn:*')",
        [all],
        |row| row.get::<_, bool>(0),
    )?)
}
fn revoke(db: &Db, all: bool) -> Result<()> {
    let mut c = db.0.lock().unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    revoke_tx(&tx, all)?;
    tx.commit()
}
pub(crate) fn revoke_all(db: &Db) -> Result<()> {
    revoke(db, true)
}
pub(crate) fn revoke_vpn(db: &Db) -> Result<()> {
    revoke(db, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    const INSTANCE: &str = "0123456789abcdef0123456789abcdef";

    fn vpn(end: u8) -> Audience {
        Audience::Vpn {
            instance: INSTANCE.into(),
            listener: "10.65.0.1:8443".parse().unwrap(),
            peer: Ipv4Addr::new(10, 65, 0, end),
        }
    }

    fn bound() -> Db {
        let d = Db::mem();
        assert_eq!(
            d.run(
                "insert into private_installation values(1,?)",
                crate::pa![INSTANCE]
            ),
            1
        );
        d
    }

    #[test]
    fn one_time_codes_and_cookies_require_original_surface_peer_and_instance() {
        let db = bound();
        let vpn = vpn(2);
        let other = self::vpn(3);
        let local = Audience::Local;
        let code = vpn.issue_code(&db).unwrap();
        assert_eq!(
            db.n(
                "select count(*) from lnk where c=?",
                crate::pa![code.clone()]
            ),
            0
        );
        for wrong in [&other, &local] {
            assert!(wrong.redeem(&db, &code).unwrap().is_none());
        }
        let raw = vpn.redeem(&db, &code).unwrap().unwrap();
        assert!(vpn.redeem(&db, &code).unwrap().is_none());
        let hash = vpn.digest("session", &raw);
        assert_eq!(
            db.n(
                "select count(*) from ses where id=?",
                crate::pa![raw.clone()]
            ),
            0
        );
        for invalid in [&other, &local] {
            assert!(invalid.authenticate(&db, &raw).is_none());
            assert!(invalid.authenticate(&db, &hash).is_none());
        }
        let session = vpn.authenticate(&db, &raw).unwrap();
        assert!(session.active(&db));
        let local_code = local.issue_code(&db).unwrap();
        assert!(vpn.redeem(&db, &local_code).unwrap().is_none());
        let local_cookie = local.redeem(&db, &local_code).unwrap().unwrap();
        assert!(vpn.authenticate(&db, &local_cookie).is_none());
        assert!(local.authenticate(&db, &local_cookie).unwrap().active(&db));
        db.run("delete from private_installation", crate::pa![]);
        assert!(!session.active(&db));
        assert!(vpn.authenticate(&db, &raw).is_none());
        assert!(vpn.issue_code(&db).is_err());
    }

    #[test]
    fn login_and_revocation_require_exact_receipts() {
        let db = bound();
        let vpn = vpn(2);
        for trigger in [
            "create trigger fault before insert on lnk begin select raise(ignore); end",
            "create trigger fault after insert on lnk begin update lnk set exp='forever'; end",
        ] {
            db.0.lock().unwrap().execute_batch(trigger).unwrap();
            assert!(vpn.issue_code(&db).is_err());
            assert_eq!(db.n("select count(*) from lnk", crate::pa![]), 0);
            db.0.lock()
                .unwrap()
                .execute_batch("drop trigger fault")
                .unwrap();
        }
        let code = vpn.issue_code(&db).unwrap();
        for trigger in [
            "create trigger fault before insert on ses begin select raise(ignore); end",
            "create trigger fault after insert on ses begin update ses set exp=0; end",
            "create trigger fault after delete on lnk begin insert into lnk values(old.c,old.exp); end",
            "create trigger fault after insert on ses begin delete from private_installation; end",
        ]{
            db.0.lock().unwrap().execute_batch(trigger).unwrap();
            assert!(vpn.redeem(&db,&code).is_err());
            assert_eq!(db.n("select count(*) from lnk",crate::pa![]),1);
            assert_eq!(db.n("select count(*) from ses",crate::pa![]),0);
            db.0.lock().unwrap().execute_batch("drop trigger fault").unwrap();
        }
        let cookie = vpn.redeem(&db, &code).unwrap().unwrap();
        let session = vpn.authenticate(&db, &cookie).unwrap();
        let link = Audience::Local.issue_code(&db).unwrap();
        db.0.lock()
            .unwrap()
            .execute_batch(
                "create trigger fault before delete on ses begin select raise(ignore); end",
            )
            .unwrap();
        assert!(revoke_all(&db).is_err());
        assert!(session.active(&db));
        assert_eq!(db.n("select count(*) from lnk", crate::pa![]), 1);
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger fault")
            .unwrap();
        revoke_all(&db).unwrap();
        assert!(!session.active(&db));
        assert!(Audience::Local.redeem(&db, &link).unwrap().is_none());
    }

    #[test]
    fn legacy_loopback_links_remain_single_use_and_reject_malformed_expiry() {
        let db = Db::mem();
        let code = "a".repeat(32);
        let legacy = "b".repeat(64);
        db.run(
            "insert into lnk values(?,?)",
            crate::pa![code.clone(), now() + 60_000],
        );
        db.run(
            "insert into ses values(?,?)",
            crate::pa![legacy.clone(), now() + 60_000],
        );
        let local = Audience::Local;
        assert!(local.redeem(&db, &code).unwrap().is_some());
        assert!(local.redeem(&db, &code).unwrap().is_none());
        let session = local.authenticate(&db, &legacy).unwrap();
        for v in [i64::MAX.to_string(), "infinite".into(), "0".into()] {
            db.run("update ses set exp=?", crate::pa![v]);
            assert!(!session.active(&db));
            assert!(local.authenticate(&db, &legacy).is_none());
        }
    }
}
