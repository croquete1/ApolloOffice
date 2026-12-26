use super::config::Network;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use socket2::Socket;
use std::os::unix::fs::MetadataExt;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;

// iproute2 decodes the kernel's link kind. A tunnel-shaped name, route,
// point-to-point flag or RFC 1918 address alone is not evidence of WireGuard.
async fn details(net: &Network, kind: &str) -> Result<Value> {
    let program = ["/usr/sbin/ip", "/usr/bin/ip", "/sbin/ip", "/bin/ip"]
        .into_iter()
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.uid() == 0 && m.mode() & 0o022 == 0)
        })
        .context("trusted iproute2 unavailable")?;
    let mut child = tokio::process::Command::new(program)
        .current_dir("/")
        .env_clear()
        .args(["-j", "-d", kind, "show", "dev", &net.interface])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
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
    let records = crate::codex_usage::unique_json(&output)?;
    let [record] = records
        .as_array()
        .context("missing interface data")?
        .as_slice()
    else {
        anyhow::bail!("expected exactly one interface");
    };
    Ok(record.clone())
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
                && record["flags"]
                    .as_array()
                    .is_some_and(|flags| flags.iter().any(|f| f == "UP")
                        && !flags.iter().any(|f| f == "LOOPBACK")),
            "VPN interface unavailable"
        );
    }
    ensure!(
        link["linkinfo"]["info_kind"] == "wireguard"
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
        validate(net, &link, &addr)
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
    let Ok(name) = std::ffi::CString::new(net.interface.as_str()) else {
        return false;
    };
    // SAFETY: name is NUL terminated and remains live throughout the call.
    let actual = unsafe { libc::if_nametoindex(name.as_ptr()) };
    actual != 0 && actual == index
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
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
