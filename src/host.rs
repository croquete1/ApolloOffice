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

#[derive(clap::Args)]
pub(crate) struct Checks {
    /// Check local Docker and the worker image ID if configured.
    #[arg(long)]
    docker: bool,
    /// Check the WireGuard interface without opening a listener.
    #[arg(long)]
    vpn: bool,
    /// Verify the signed receipt and executable of a stopped installation.
    #[arg(long)]
    installed_release: bool,
    /// Require a signed approval and compare it with the local Docker image.
    #[arg(long)]
    approved_worker: bool,
    /// Verify the installed release, then check the VPN key, TLS chain and IP without listening.
    #[arg(long)]
    vpn_identity: bool,
}

pub(crate) async fn inspect(
    checks: Checks,
    data: Option<std::path::PathBuf>,
) -> Result<serde_json::Value> {
    #[cfg(target_os = "linux")]
    let system = linux::current();
    #[cfg(windows)]
    let system = windows::current();
    let system = system.map_err(|_| anyhow::anyhow!("could not verify local OS inventory"))?;
    let native_x64 =
        matches!(system.architecture.as_str(), "x86_64" | "amd64") && cfg!(target_arch = "x86_64");
    let signed = checks.installed_release || checks.vpn_identity;
    let extended = signed || checks.approved_worker;
    let directory = signed.then(|| crate::app::ddir(data));
    let installed = || {
        directory
            .as_deref()
            .map(crate::upd::inspect_installed)
            .transpose()
            .map_err(|_| anyhow::anyhow!("installed release verification failed"))
    };
    let release = installed()?;
    let (tunnel, identity) = if checks.vpn || checks.vpn_identity {
        let credential_check = release.as_ref().filter(|_| checks.vpn_identity);
        crate::vpn::inspect(checks.vpn, credential_check)
            .await
            .map_err(|_| anyhow::anyhow!("private tunnel verification failed"))?
    } else {
        (None, None)
    };
    let (engine, approval) = if checks.approved_worker {
        let (info, proof) = crate::sh::private::inspect_approved_engine()
            .await
            .map_err(|_| anyhow::anyhow!("signed Docker worker verification failed"))?;
        (Some(info), Some(proof))
    } else if checks.docker {
        let info = crate::sh::private::inspect_engine()
            .await
            .map_err(|_| anyhow::anyhow!("local Docker verification failed"))?;
        (Some(info), None)
    } else {
        (None, None)
    };
    if checks.approved_worker || checks.docker || checks.vpn || checks.vpn_identity {
        ensure!(installed()? == release, "installed release changed");
    }
    let mut report = serde_json::json!({
        "format":"apollo-office.host-inventory/v1",
        "scope":"inventory_only",
        "system":system,
        "native_x64":native_x64,
        "docker":engine,
        "wireguard":tunnel,
        "production_authorized":false,
        "review_required":["os_support_and_running_patches","service_account","worker_evidence",
            "firewall_and_remote_vpn","peer_coordination","signed_install_and_recovery"]
    });
    if extended {
        report["format"] = "apollo-office.host-inventory/v2".into();
        report["installed_release"] = serde_json::to_value(release)?;
        report["worker_approval"] = approval
            .map(|permit| permit.inventory())
            .transpose()
            .map_err(|_| anyhow::anyhow!("signed Docker worker approval unavailable"))?
            .unwrap_or_default();
        report["vpn_identity"] = identity.unwrap_or_default();
    }
    Ok(report)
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
