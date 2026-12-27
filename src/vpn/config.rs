use crate::{db::Db, session::Audience};
use anyhow::{bail, ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;

const ADDR: &str = "APOLLO_OFFICE_VPN_ADDR";
const INTERFACE: &str = "APOLLO_OFFICE_VPN_INTERFACE";
const PEERS: &str = "APOLLO_OFFICE_VPN_PEERS";
const CERT: &str = "APOLLO_OFFICE_VPN_CERT_FILE";
const CA: &str = "APOLLO_OFFICE_VPN_CA_FILE";
const KEY: &str = "APOLLO_OFFICE_VPN_KEY_FILE";
pub(crate) const SETTINGS: &[&str] = &[ADDR, INTERFACE, PEERS, CERT, CA, KEY];

fn private(ip: Ipv4Addr) -> bool {
    // Explicit RFC 1918 addresses, with shared VPN space also permitted.
    let [a, b, ..] = ip.octets();
    ip.is_private() || (a == 100 && (64..=127).contains(&b))
}

pub(super) const MAX_PEERS: usize = 16;

#[derive(Clone, PartialEq)]
pub(super) struct Network {
    pub(super) listener: SocketAddrV4,
    pub(super) interface: String,
    pub(super) peers: BTreeSet<Ipv4Addr>,
    pub(super) instance: String,
}

pub(super) struct Config {
    pub(super) network: Network,
    pub(super) cert: PathBuf,
    pub(super) ca: PathBuf,
    #[cfg(unix)]
    pub(super) key: PathBuf,
}

impl Network {
    fn parse(instance: &str, addr: &str, name: &str, peers: &str) -> Result<Self> {
        let listener: SocketAddrV4 = addr.parse().context("invalid VPN address")?;
        ensure!(
            private(*listener.ip()) && listener.port() >= 1024 && listener.to_string() == addr,
            "expected a private VPN IPv4 address and explicit non-privileged port"
        );
        ensure!(
            !name.is_empty()
                && name.len() <= if cfg!(target_os = "linux") { 15 } else { 64 }
                && name.as_bytes()[0].is_ascii_alphanumeric()
                && !name.ends_with(' ')
                && name.bytes().all(|b| b.is_ascii_alphanumeric()
                    || matches!(b, b'-' | b'_' | b'.')
                    || (cfg!(windows) && b == b' ')),
            "invalid VPN interface"
        );
        let mut allowed = BTreeSet::new();
        for value in peers.split(',') {
            let peer: Ipv4Addr = value.parse().context("invalid VPN peer")?;
            ensure!(
                private(peer)
                    && peer != *listener.ip()
                    && peer.to_string() == value
                    && allowed.len() < MAX_PEERS
                    && allowed.insert(peer),
                "invalid, duplicate or excessive VPN peers"
            );
        }
        Ok(Self {
            listener,
            interface: name.into(),
            peers: allowed,
            instance: instance.into(),
        })
    }

    pub(super) fn audience(&self, peer: Ipv4Addr) -> Result<Audience> {
        ensure!(self.peers.contains(&peer), "VPN peer is not authorized");
        Ok(Audience::Vpn {
            instance: self.instance.clone(),
            listener: self.listener,
            peer,
        })
    }
}

impl Config {
    pub(super) fn load() -> Result<Option<Self>> {
        let mut values = BTreeMap::new();
        for (k, v) in std::env::vars_os() {
            let name = k.to_string_lossy();
            let upper = name.to_ascii_uppercase();
            if upper.starts_with("APOLLO_OFFICE_VPN_") {
                ensure!(
                    SETTINGS.contains(&upper.as_str())
                        && (cfg!(windows) || upper == name)
                        && values.insert(upper, v).is_none(),
                    "unknown VPN setting"
                );
            }
        }
        if values.is_empty() {
            return Ok(None);
        }
        let id = std::env::var("APOLLO_OFFICE_PRIVATE_INSTALLATION")
            .context("VPN requires a private installation")?;
        Self::from_settings(&id, values).map(Some)
    }

    fn from_settings(id: &str, mut values: BTreeMap<String, OsString>) -> Result<Self> {
        ensure!(
            crate::coordination::identifier(id, 32),
            "invalid private installation identifier"
        );
        let mut text = |name: &str| {
            values
                .remove(name)
                .and_then(|v| v.into_string().ok())
                .context("incomplete VPN settings")
        };
        let network = Network::parse(id, &text(ADDR)?, &text(INTERFACE)?, &text(PEERS)?)?;
        let mut path = |name: &str| -> Result<PathBuf> {
            let path = PathBuf::from(
                values
                    .remove(name)
                    .context("missing VPN certificate or key setting")?,
            );
            ensure!(
                path.is_absolute(),
                "VPN certificate and key paths must be absolute"
            );
            Ok(path)
        };
        let cert = path(CERT)?;
        let ca = path(CA)?;
        ensure!(cert != ca, "configure a separate VPN trust root");
        #[cfg(unix)]
        let key = path(KEY)?;
        #[cfg(unix)]
        ensure!(
            key != ca && key != cert,
            "VPN private key must be stored separately"
        );
        if !values.is_empty() {
            bail!("unexpected VPN setting for this platform");
        }
        Ok(Self {
            network,
            cert,
            ca,
            #[cfg(unix)]
            key,
        })
    }
}

pub(crate) fn login(db: &Db, peer: Ipv4Addr) -> Result<(SocketAddrV4, String)> {
    let config = Config::load()?.context("VPN is disabled")?;
    let code = config.network.audience(peer)?.issue_code(db)?;
    Ok((config.network.listener, code))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_private_endpoints_and_unique_peers() {
        let addr = "10.88.0.1:8443";
        let peer = "10.88.0.2";
        for bad in [
            "0.0.0.0:8443",
            "127.0.0.1:8443",
            "10.88.0.1:0",
            "10.88.0.1:443",
            "10.88.0.1:08443",
            "10.88.0.1",
            "169.254.2.1:8443",
            "100.128.0.1:8443",
            "[::1]:8443",
            "example.com:8443",
        ] {
            assert!(Network::parse("i", bad, "wg0", peer).is_err(), "{bad}");
        }
        for bad in [
            "",
            "10.88.0.1",
            "10.88.0.2/32",
            "10.88.0.2,10.88.0.2",
            "10.88.0.2,",
            "10.88.0.2,1.1.1.1",
            "*",
            "127.0.0.1",
        ] {
            assert!(Network::parse("i", addr, "wg0", bad).is_err(), "{bad}");
        }
        for bad in ["", "--json", "wg0;id", "wg/0", "*", "eth0\n", "../wg0"] {
            assert!(Network::parse("i", addr, bad, peer).is_err());
        }
        assert!(
            Config::from_settings("0123456789abcdef0123456789abcdef", BTreeMap::new()).is_err()
        );
        let net = Network::parse("i", addr, "wg0", "10.88.0.2,100.84.2.15").unwrap();
        assert!(net.audience("10.88.0.3".parse().unwrap()).is_err());
        assert!(net.audience(peer.parse().unwrap()).is_ok());
    }
}
