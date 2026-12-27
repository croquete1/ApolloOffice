//! Offline consistency check only. Unsigned reports are not credentials and
//! cannot be passed to any startup or worker authorization API.
use super::{label, older_windows_build, REVIEW};
use crate::coordination::identifier;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const FORMAT: &str = "apollo-office.host-inventory/v4";
const MAX_REPORT: u64 = 16 * 1024;

#[derive(Clone)]
pub(crate) struct Challenge(String);

impl std::str::FromStr for Challenge {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if !identifier(value, 64) {
            return Err("expected a nonzero 64-character lowercase hex value");
        }
        Ok(Self(value.to_owned()))
    }
}

impl Challenge {
    fn digest(&self) -> String {
        hex::encode(Sha256::digest(self.0.as_bytes()))
    }

    fn installation(&self, instance: &str) -> String {
        hex::encode(
            Sha256::new()
                .chain_update(b"apollo-office.installation/v1\0")
                .chain_update(self.0.as_bytes())
                .chain_update(instance.as_bytes())
                .finalize(),
        )
    }
}

pub(super) fn attach(report: &mut Value, challenge: &Challenge, instance: &str) -> Result<()> {
    ensure!(identifier(instance, 32), "private installation required");
    let observed_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    report["format"] = FORMAT.into();
    report["observation"] = json!({
        "observed_at": observed_at,
        "challenge_sha256": challenge.digest(),
        "installation_sha256": challenge.installation(instance),
    });
    Ok(())
}

#[derive(clap::Args)]
pub(crate) struct Inputs {
    #[command(flatten)]
    release: crate::ReleaseArgs,
    /// Fresh comparison value used by both stopped installations.
    #[arg(long)]
    pair_challenge: Challenge,
    #[arg(long)]
    windows_inventory: PathBuf,
    #[arg(long)]
    linux_inventory: PathBuf,
    #[arg(long)]
    windows_approval: PathBuf,
    #[arg(long)]
    linux_approval: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    observed_at: u64,
    challenge_sha256: String,
    installation_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    format: String,
    scope: String,
    native_x64: bool,
    system: Value,
    wireguard: Value,
    docker: Value,
    installed_release: Value,
    sqlite_runtime: crate::db::security::runtime::Observation,
    worker_approval: Value,
    vpn_identity: Value,
    observation: Observation,
    production_authorized: bool,
    review_required: Vec<String>,
}

fn check_system(system: &Value, family: &str) -> Result<()> {
    let field = |key: &str| label(system[key].as_str().context("missing OS label")?);
    let arch = field("architecture")?;
    let kernel = field("running_kernel")?;
    ensure!(
        matches!(arch.as_str(), "amd64" | "x86_64") && kernel.as_bytes()[0].is_ascii_digit(),
        "native x64 operating system required"
    );
    let mut expected = json!({
        "family":family, "architecture":arch, "running_kernel":kernel,
        "distribution":field("distribution")?, "version":field("version")?, "privileged":false,
    });
    if family == "windows" {
        let registration = field("registered_build")?;
        let (build, revision) = registration
            .split_once('.')
            .context("missing build revision")?;
        let (build, revision) = (build.parse::<u32>()?, revision.parse::<u32>()?);
        let client = system["client"].as_bool().context("missing Windows type")?;
        ensure!(
            arch == "amd64"
                && build > 0
                && revision > 0
                && registration == format!("{build}.{revision}")
                && kernel == format!("10.0.{build}")
                && !(client && older_windows_build(build, revision)),
            "inconsistent or outdated Windows build"
        );
        expected["registered_build"] = registration.into();
        expected["update_reference"] = Value::Null;
        expected["client"] = client.into();
    }
    ensure!(
        system == &expected,
        "unexpected system inventory or privileged account"
    );
    Ok(())
}

impl Report {
    fn parse(raw: &str, family: &str, challenge: &Challenge) -> Result<Self> {
        let value = crate::codex_usage::unique_json(raw)
            .map_err(|_| anyhow::anyhow!("invalid inventory"))?;
        let report: Self = serde_json::from_value(value)
            .map_err(|_| anyhow::anyhow!("invalid inventory schema"))?;
        let peers = report.wireguard["configured_peers"]
            .as_u64()
            .context("missing peer count")?;
        ensure!(
            report.format == FORMAT
                && report.scope == "inventory_only"
                && report.native_x64
                && !report.production_authorized
                && report.review_required == REVIEW
                && report.observation.challenge_sha256 == challenge.digest()
                && identifier(&report.observation.installation_sha256, 64)
                && report.wireguard == crate::vpn::tunnel_report(peers.try_into()?)?
                && report.vpn_identity == crate::vpn::identity_report(),
            "incomplete or inconsistent inventory"
        );
        check_system(&report.system, family)?;
        Ok(report)
    }

    fn check_worker(&self, path: &Path) -> Result<()> {
        crate::sh::private::approval::match_observation(
            path,
            &self.docker,
            &self.worker_approval,
            self.observation.observed_at,
        )
        .map_err(anyhow::Error::msg)
    }
}

fn read(path: &Path) -> Result<String> {
    crate::service_file::private_text(path, 1, MAX_REPORT)
        .map_err(|_| anyhow::anyhow!("private inventory unavailable"))
}

fn parse_pair(windows: &str, linux: &str, challenge: &Challenge) -> Result<(Report, Report)> {
    let win = Report::parse(windows, "windows", challenge).context("Windows inventory refused")?;
    let lin = Report::parse(linux, "linux", challenge).context("Linux inventory refused")?;
    let local = crate::db::security::runtime::inspect()
        .map_err(|_| anyhow::anyhow!("comparison runtime unavailable"))?;
    ensure!(
        win.sqlite_runtime == local && lin.sqlite_runtime == local,
        "inconsistent SQLite inventory"
    );
    ensure!(
        win.observation.installation_sha256 != lin.observation.installation_sha256,
        "identical private installation identifiers"
    );
    Ok((win, lin))
}

pub(crate) fn compare(args: Inputs) -> Result<Value> {
    ensure!(
        std::env::var_os("APOLLO_SIGNING_KEY_FILE").is_none(),
        "remove signing key settings"
    );
    let windows = read(&args.windows_inventory)?;
    let linux = read(&args.linux_inventory)?;
    let (win, lin) = parse_pair(&windows, &linux, &args.pair_challenge)?;
    let workers = || -> Result<()> {
        win.check_worker(&args.windows_approval)
            .context("Windows worker evidence refused")?;
        lin.check_worker(&args.linux_approval)
            .context("Linux worker evidence refused")
    };
    workers()?;
    let release = &args.release;
    let manifest = crate::upd::match_installations(
        &release.directory,
        &release.version,
        &release.source_commit,
        &win.installed_release,
        &lin.installed_release,
    )
    .map_err(anyhow::Error::msg)?;
    ensure!(
        read(&args.windows_inventory)? == windows && read(&args.linux_inventory)? == linux,
        "inventories changed during comparison"
    );
    workers()?;
    Ok(json!({
        "format":"apollo-office.installation-comparison/v1",
        "scope":"offline_comparison_only",
        "manifest_sha256":manifest,
        "windows_inventory_sha256":hex::encode(Sha256::digest(windows.as_bytes())),
        "linux_inventory_sha256":hex::encode(Sha256::digest(linux.as_bytes())),
        "observations_authenticated":false,
        "production_authorized":false,
        "review_required":REVIEW,
    }))
}

#[cfg(test)]
mod tests;
