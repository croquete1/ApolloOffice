use super::config::Network;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use socket2::Socket;
use std::ffi::{CStr, CString};
use std::net::Ipv4Addr;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// iproute2 decodes the kernel's link kind. A tunnel-shaped name, route,
// point-to-point flag or RFC 1918 address alone is not evidence of WireGuard.
async fn ip(args: &[&str], batch: Option<&str>) -> Result<String> {
    let program = ["/usr/sbin/ip", "/usr/bin/ip", "/sbin/ip", "/bin/ip"]
        .into_iter()
        .map(Path::new)
        .find(|path| {
            crate::sh::protected_executable(path)
                && path.ancestors().all(|p| {
                    p.symlink_metadata()
                        .is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0)
                })
        })
        .context("trusted iproute2 unavailable")?;
    let mut child = tokio::process::Command::new(program)
        .current_dir("/")
        .env_clear()
        .args(args)
        .stdin(if batch.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    if let Some(commands) = batch {
        let mut input = child.stdin.take().context("missing route input")?;
        input.write_all(commands.as_bytes()).await?;
        input.shutdown().await?;
    }
    const LIMIT: u64 = 64 * 1024;
    let mut output = String::new();
    child
        .stdout
        .take()
        .context("missing interface data")?
        .take(LIMIT + 1)
        .read_to_string(&mut output)
        .await?;
    ensure!(
        output.len() as u64 <= LIMIT && child.wait().await?.success(),
        "interface inspection failed"
    );
    Ok(output)
}

fn one_record(output: &str) -> Result<Value> {
    let mut records = crate::codex_usage::unique_json(output)?;
    let records = records.as_array_mut().context("missing network data")?;
    ensure!(records.len() == 1, "expected exactly one network record");
    records.pop().context("missing network record")
}

async fn details(net: &Network, kind: &str) -> Result<Value> {
    one_record(&ip(&["-j", "-d", kind, "show", "dev", &net.interface], None).await?)
}

fn routes(net: &Network) -> Result<String> {
    use std::fmt::Write;
    // The source address, peers and port are typed numbers. Never interpolate
    // a name or raw configuration into the iproute2 batch language.
    ensure!(!net.peers.is_empty(), "missing VPN peers");
    let mut commands = String::new();
    for peer in &net.peers {
        writeln!(
            commands,
            "route get {peer} from {} ipproto tcp sport {}",
            net.listener.ip(),
            net.listener.port()
        )?;
    }
    Ok(commands)
}

fn validate_routes(net: &Network, output: &str) -> Result<()> {
    let source = net.listener.ip().to_string();
    let mut lines = output.lines();
    for peer in &net.peers {
        let route = one_record(lines.next().context("missing VPN route")?)?;
        ensure!(
            route["dst"] == peer.to_string()
                && route["from"] == source
                && route["dev"] == net.interface
                && route.get("type").is_none_or(|kind| kind == "unicast")
                && route["flags"].as_array().is_some_and(Vec::is_empty),
            "VPN peer is not routed through the tunnel"
        );
    }
    ensure!(lines.next().is_none(), "unexpected VPN routes");
    Ok(())
}

fn validate(net: &Network, link: &Value, addr: &Value) -> Result<u32> {
    let ifindex = link["ifindex"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v != 0)
        .context("invalid interface index")?;
    for record in [link, addr] {
        ensure!(
            record["ifname"].as_str() == Some(&net.interface)
                && record["ifindex"].as_u64() == Some(u64::from(ifindex))
                && record["flags"].as_array().is_some_and(|flags| flags
                    .iter()
                    .all(Value::is_string)
                    && flags.iter().filter(|f| f.as_str() == Some("UP")).count() == 1
                    && !flags.iter().any(|f| f == "LOOPBACK" || f == "DOWN")),
            "VPN interface unavailable"
        );
    }
    ensure!(
        link["linkinfo"]["info_kind"] == "wireguard"
            && link["flags"]
                .as_array()
                .is_some_and(|flags| flags.iter().any(|f| f == "POINTOPOINT"))
            && matches!(link["operstate"].as_str(), Some("UP" | "UNKNOWN")),
        "expected an active WireGuard interface"
    );
    let ip = net.listener.ip().to_string();
    let mut entries = addr["addr_info"]
        .as_array()
        .context("missing interface addresses")?
        .iter()
        .filter(|entry| entry["local"].as_str() == Some(&ip));
    let entry = entries.next().context("VPN address is not assigned")?;
    ensure!(
        entries.next().is_none()
            && entry["family"] == "inet"
            && entry["scope"] == "global"
            && ["tentative", "dadfailed", "deprecated"]
                .iter()
                .all(|k| entry.get(k).is_none_or(|v| v == false)),
        "unusable VPN address"
    );
    Ok(ifindex)
}

pub(super) async fn inspect(net: &Network) -> Result<u32> {
    tokio::time::timeout(Duration::from_secs(3), async {
        let link = details(net, "link").await?;
        let addr = details(net, "address").await?;
        let index = validate(net, &link, &addr)?;
        let output = ip(&["-j", "-4", "-batch", "-"], Some(&routes(net)?)).await?;
        validate_routes(net, &output)?;
        ensure!(current(net, index), "VPN address or interface changed");
        Ok(index)
    })
    .await?
}

pub(super) fn restrict(socket: &Socket, net: &Network) -> Result<()> {
    socket.bind_device(Some(net.interface.as_bytes()))?;
    ensure!(
        socket.device()?.as_deref() == Some(net.interface.as_bytes()),
        "VPN socket lost interface binding"
    );
    Ok(())
}

pub(super) fn current(net: &Network, index: u32) -> bool {
    let Ok(name) = CString::new(net.interface.as_str()) else {
        return false;
    };
    has_address(name.as_c_str(), *net.listener.ip(), index)
}

struct Addresses(*mut libc::ifaddrs);

impl Drop for Addresses {
    fn drop(&mut self) {
        // SAFETY: this is the original, non-null head returned by a successful
        // getifaddrs call. No pointers into the list escape has_address.
        unsafe { libc::freeifaddrs(self.0) };
    }
}

fn has_address(name: &CStr, ip: Ipv4Addr, index: u32) -> bool {
    let mut ptr = std::ptr::null_mut();
    // SAFETY: ptr is a writable output slot. Only traverse a successful list.
    if index == 0 || unsafe { libc::getifaddrs(&mut ptr) } != 0 || ptr.is_null() {
        return false;
    }
    let _list = Addresses(ptr);
    let mut found = false;
    while !ptr.is_null() {
        // SAFETY: all nodes are owned by _list and retained until function exit.
        let entry = unsafe { &*ptr };
        ptr = entry.ifa_next;
        let addr = entry.ifa_addr;
        // SAFETY: Linux supplies a sockaddr when ifa_addr is non-null.
        if addr.is_null() || unsafe { (*addr).sa_family } != libc::AF_INET as libc::sa_family_t {
            continue;
        }
        // SAFETY: AF_INET selects the IPv4 representation.
        let addr = unsafe { &*addr.cast::<libc::sockaddr_in>() };
        if addr.sin_addr.s_addr.to_ne_bytes() != ip.octets() {
            continue;
        }
        // SAFETY: non-null ifa_name points to the node's NUL-terminated name.
        if found
            || entry.ifa_name.is_null()
            || unsafe { CStr::from_ptr(entry.ifa_name) } != name
            || entry.ifa_flags & (libc::IFF_UP | libc::IFF_POINTOPOINT | libc::IFF_LOOPBACK) as u32
                != (libc::IFF_UP | libc::IFF_POINTOPOINT) as u32
        {
            return false;
        }
        found = true;
    }
    // SAFETY: name is NUL terminated and remains live throughout the call.
    found && unsafe { libc::if_nametoindex(name.as_ptr()) } == index
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn peers() -> Network {
        Network {
            listener: "10.10.0.1:8443".parse().unwrap(),
            interface: "wg0".into(),
            peers: ["10.10.0.2", "10.10.0.3"]
                .map(|p| p.parse().unwrap())
                .into(),
            instance: "test".into(),
        }
    }

    #[tokio::test]
    async fn kernel_route_batch_must_identify_local_responses_as_unusable() {
        let mut net = peers();
        net.interface = "lo".into();
        net.listener = "127.0.0.1:8443".parse().unwrap();
        net.peers = ["127.0.0.1", "127.0.0.2"]
            .map(|p| p.parse().unwrap())
            .into();
        let link = details(&net, "link").await.unwrap();
        let addr = details(&net, "address").await.unwrap();
        assert_eq!(link["ifname"], "lo");
        assert_eq!(addr["ifname"], "lo");
        assert!(validate(&net, &link, &addr).is_err());
        let output = ip(&["-j", "-4", "-batch", "-"], Some(&routes(&net).unwrap()))
            .await
            .unwrap();
        let replies: Vec<_> = output
            .lines()
            .map(|line| one_record(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 2);
        for (route, peer) in replies.iter().zip(&net.peers) {
            assert_eq!(route["type"], "local");
            assert_eq!(route["dev"], "lo");
            assert_eq!(route["dst"], peer.to_string());
            assert_eq!(route["from"], "127.0.0.1");
        }
        assert!(validate_routes(&net, &output).is_err());
    }

    #[test]
    fn every_peer_requires_an_exact_direct_route_on_the_tunnel() {
        let net = peers();
        assert_eq!(
            routes(&net).unwrap(),
            concat!(
                "route get 10.10.0.2 from 10.10.0.1 ipproto tcp sport 8443\n",
                "route get 10.10.0.3 from 10.10.0.1 ipproto tcp sport 8443\n"
            )
        );
        let first = r#"[{"dev":"wg0","dst":"10.10.0.2","from":"10.10.0.1","flags":[]}]"#;
        let second =
            r#"[{"dev":"wg0","dst":"10.10.0.3","from":"10.10.0.1","flags":[],"type":"unicast"}]"#;
        let valid = format!("{first}\n{second}\n");
        validate_routes(&net, &valid).unwrap();
        for bad in [
            first.to_owned(),
            format!("{first}\n{first}"),
            format!("{second}\n{first}"),
            format!("{valid}{second}"),
            format!("{first}\n[]"),
            format!("{first}\n{{"),
            valid.replace("10.10.0.1", "10.10.0.9"),
            valid.replace("10.10.0.3", "10.10.0.9"),
            valid.replace("wg0", "eth0"),
            valid.replace("unicast", "local"),
            valid.replace("[]", r#"["linkdown"]"#),
            valid.replace(r#""dev":"wg0""#, r#""dev":"eth0","dev":"wg0""#),
        ] {
            assert!(validate_routes(&net, &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_matching_index_does_not_authorize_an_unassigned_address() {
        let net = Network {
            listener: "10.10.0.1:8443".parse().unwrap(),
            interface: "lo".into(),
            peers: Default::default(),
            instance: "test".into(),
        };
        // SAFETY: valid NUL-terminated static interface name.
        let index = unsafe { libc::if_nametoindex(c"lo".as_ptr()) };
        assert_ne!(index, 0);
        assert!(!current(&net, index));
    }

    #[test]
    fn address_and_kernel_link_must_belong_to_one_live_wireguard_device() {
        let mut net = Network {
            listener: "10.10.0.1:8443".parse().unwrap(),
            interface: "wg0".into(),
            peers: Default::default(),
            instance: "test".into(),
        };
        let link = json!({"ifindex":23,"ifname":"wg0","linkinfo":{"info_kind":"wireguard"},"flags":["UP","POINTOPOINT"],"operstate":"UNKNOWN"});
        let addr = json!({"ifindex":23,"ifname":"wg0","flags":["UP"],"addr_info":[{"family":"inet","scope":"global","local":"10.10.0.1"}]});
        assert_eq!(validate(&net, &link, &addr).unwrap(), 23);
        for flags in [
            json!(["UP"]),
            json!(["UP", "POINTOPOINT", "DOWN"]),
            json!(["UP", "POINTOPOINT", null]),
            json!(["UP", "UP", "POINTOPOINT"]),
            json!(["UP", "POINTOPOINT", "LOOPBACK"]),
        ] {
            let mut bad = link.clone();
            bad["flags"] = flags;
            assert!(validate(&net, &bad, &addr).is_err());
        }
        let mut ordinary = link.clone();
        ordinary["linkinfo"]["info_kind"] = json!("ether");
        assert!(validate(&net, &ordinary, &addr).is_err());
        let mut stale = addr.clone();
        stale["ifindex"] = json!(24);
        assert!(validate(&net, &link, &stale).is_err());
        net.listener = "10.10.0.2:8443".parse().unwrap();
        assert!(validate(&net, &link, &addr).is_err());
    }
}
