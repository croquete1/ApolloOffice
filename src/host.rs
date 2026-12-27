//! Host inventory, before any service initialization. No secrets or machine names.
use anyhow::{ensure, Result};
use serde::Serialize;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[derive(Serialize)]
struct System {
    family: &'static str,
    architecture: String,
    distribution: String,
    version: String,
    running_kernel: String,
    privileged: bool,
    #[cfg(windows)]
    registered_build: String,
    #[cfg(windows)]
    update_reference: Option<&'static str>,
}

fn label(value: &str) -> Result<String> {
    ensure!(
        !value.is_empty()
            && value.len() <= 128
            && value.as_bytes()[0].is_ascii_alphanumeric()
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-+_".contains(&c)),
        "invalid platform identifier"
    );
    Ok(value.into())
}

pub(crate) async fn inspect(docker: bool, vpn: bool) -> Result<serde_json::Value> {
    #[cfg(target_os = "linux")]
    let system = linux::current();
    #[cfg(windows)]
    let system = windows::current();
    let system = system.map_err(|_| anyhow::anyhow!("could not verify local OS inventory"))?;
    let native_x64 =
        matches!(system.architecture.as_str(), "x86_64" | "amd64") && cfg!(target_arch = "x86_64");
    let engine = if docker {
        Some(
            crate::sh::private::inspect_engine()
                .await
                .map_err(|_| anyhow::anyhow!("local Docker verification failed"))?,
        )
    } else {
        None
    };
    let tunnel = if vpn {
        Some(
            crate::vpn::inspect_network()
                .await
                .map_err(|_| anyhow::anyhow!("private tunnel verification failed"))?,
        )
    } else {
        None
    };
    Ok(serde_json::json!({
        "format":"apollo-office.host-inventory/v1",
        "scope":"inventory_only",
        "system":system,
        "native_x64":native_x64,
        "docker":engine,
        "wireguard":tunnel,
        "production_authorized":false,
        "review_required":["os_support_and_running_patches","service_account","worker_evidence",
            "firewall_and_remote_vpn","peer_coordination","signed_install_and_recovery"]
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_labels_cannot_include_paths_environment_or_control_data() {
        for value in [
            "",
            "/tmp/file",
            "x\nsecret",
            "-n",
            "a=1",
            "25 H2",
            "x:12",
            &"x".repeat(129),
        ] {
            assert!(label(value).is_err());
        }
        assert_eq!(
            label("6.18.58.1-microsoft-standard-WSL2").unwrap(),
            "6.18.58.1-microsoft-standard-WSL2"
        );
    }
}
