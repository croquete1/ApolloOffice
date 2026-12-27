//! Host inventory, before any service initialization. No secrets or machine names.
use anyhow::{ensure, Result};
use serde::Serialize;

#[cfg(target_os = "linux")]
mod linux;
pub(crate) mod pair;
#[cfg(windows)]
mod windows;

const REVIEW: [&str; 6] = [
    "os_support_and_running_patches",
    "service_account",
    "worker_evidence",
    "firewall_and_remote_vpn",
    "peer_coordination",
    "signed_install_and_recovery",
];

fn older_windows_build(build: u32, revision: u32) -> bool {
    matches!(build, 26100 | 26200 | 26300) && revision < 10253
}

#[derive(PartialEq, Serialize)]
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
    #[serde(skip)]
    client: bool,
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
    /// Check the embedded SQLite using an isolated in-memory database.
    #[arg(long)]
    sqlite_runtime: bool,
    /// Require a signed approval and compare it with the local Docker image.
    #[arg(long)]
    approved_worker: bool,
    /// Verify the installed release, then check the VPN key, TLS chain and IP without listening.
    #[arg(long)]
    vpn_identity: bool,
    /// Collect all local checks for one Windows/Linux comparison (64 lowercase hex digits).
    #[arg(long)]
    pair_challenge: Option<pair::Challenge>,
}

pub(crate) async fn inspect(
    checks: Checks,
    data: Option<std::path::PathBuf>,
) -> Result<serde_json::Value> {
    #[cfg(target_os = "linux")]
    use linux::current;
    #[cfg(windows)]
    use windows::current;
    let read_system =
        || current().map_err(|_| anyhow::anyhow!("could not verify local OS inventory"));
    let system = read_system()?;
    let paired = checks.pair_challenge.is_some();
    let vpn_identity = checks.vpn_identity || paired;
    let approved_worker = checks.approved_worker || paired;
    let native_x64 =
        matches!(system.architecture.as_str(), "x86_64" | "amd64") && cfg!(target_arch = "x86_64");
    let signed = checks.installed_release || vpn_identity;
    let extended = signed || approved_worker;
    let directory = signed.then(|| crate::app::ddir(data));
    let installed = || {
        directory
            .as_deref()
            .map(crate::upd::inspect_installed)
            .transpose()
            .map_err(|_| anyhow::anyhow!("installed release verification failed"))
    };
    let release = installed()?;
    let sqlite = (paired || checks.sqlite_runtime)
        .then(crate::db::security::runtime::inspect)
        .transpose()
        .map_err(|_| anyhow::anyhow!("embedded SQLite verification failed"))?;
    let inspect_vpn = || async {
        let credential_check = release.as_ref().filter(|_| vpn_identity);
        crate::vpn::inspect(checks.vpn || paired, credential_check)
            .await
            .map_err(|_| anyhow::anyhow!("private tunnel verification failed"))
    };
    let vpn = inspect_vpn().await?;
    let (engine, approval) = if approved_worker {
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
    if paired {
        ensure!(
            inspect_vpn().await? == vpn,
            "private tunnel observation changed"
        );
        ensure!(read_system()? == system, "local OS inventory changed");
    }
    if approved_worker
        || checks.docker
        || checks.vpn
        || vpn_identity
        || (signed && sqlite.is_some())
    {
        ensure!(installed()? == release, "installed release changed");
    }
    let mut report = serde_json::json!({
        "format":"apollo-office.host-inventory/v1",
        "scope":"inventory_only",
        "system":system,
        "native_x64":native_x64,
        "docker":engine,
        "wireguard":vpn.as_ref().map(|v| v.tunnel()).transpose()?.flatten(),
        "production_authorized":false,
        "review_required":REVIEW,
    });
    if let Some(runtime) = sqlite {
        report["sqlite_runtime"] = serde_json::to_value(runtime)?;
    }
    if extended {
        report["format"] = "apollo-office.host-inventory/v2".into();
        report["installed_release"] = serde_json::to_value(release)?;
        report["worker_approval"] = approval
            .map(|permit| permit.inventory())
            .transpose()
            .map_err(|_| anyhow::anyhow!("signed Docker worker approval unavailable"))?
            .unwrap_or_default();
        report["vpn_identity"] = vpn.as_ref().and_then(|v| v.identity()).unwrap_or_default();
    }
    if let Some(challenge) = checks.pair_challenge {
        let observation = vpn
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("private tunnel required"))?;
        #[cfg(windows)]
        {
            report["system"]["client"] = system.client.into();
        }
        pair::attach(&mut report, &challenge, observation.instance())?;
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
