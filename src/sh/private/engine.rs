//! Address only the local daemon and keep the immutable ID across inspection,
//! start and exec. Never replace or delete an unrecognized object.
use super::{inspect, App, Ho, Image, Plan, MEMORY, REFUSED, SCOPE, UNAVAILABLE};
use crate::sh::{protected_executable, run_with_spawn_priority, Rq};
use serde_json::Value;

pub(super) fn endpoint() -> String {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: geteuid has no arguments or preconditions.
        let uid = unsafe { libc::geteuid() };
        let rootless = format!("unix:///run/user/{uid}/docker.sock");
        if uid != 0 && std::env::var("DOCKER_HOST").as_ref() == Ok(&rootless) {
            return rootless;
        }
    }
    if cfg!(windows) {
        "npipe:////./pipe/docker_engine"
    } else {
        "unix:///var/run/docker.sock"
    }
    .to_owned()
}

pub(in crate::sh) fn remove_overrides() -> Vec<String> {
    std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .filter(|k| {
            let upper = k.to_ascii_uppercase();
            upper.starts_with("DOCKER_")
                || upper.ends_with("_PROXY")
                || upper.starts_with("BUILDKIT_")
        })
        .collect()
}

fn docker_executable() -> Result<String, String> {
    let explicit = std::env::var_os("APOLLO_OFFICE_DOCKER");
    let path = if let Some(value) = explicit {
        let path = std::path::PathBuf::from(value);
        if !protected_executable(&path) {
            return Err(UNAVAILABLE.into());
        }
        path
    } else {
        let paths = std::env::var_os("PATH").ok_or(UNAVAILABLE)?;
        let name = if cfg!(windows) {
            "docker.exe"
        } else {
            "docker"
        };
        std::env::split_paths(&paths)
            .map(|p| p.join(name))
            .find(|p| protected_executable(p))
            .ok_or(UNAVAILABLE)?
    };
    path.into_os_string()
        .into_string()
        .map_err(|_| REFUSED.into())
}

pub(in crate::sh) fn command(args: &[String]) -> Result<(String, Vec<String>), String> {
    // Docker otherwise copies proxy credentials from the CLI config to the container.
    let config = std::env::temp_dir().join(format!(
        "ao-docker-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    let mut argv = vec![
        format!("--host={}", endpoint()),
        format!("--config={}", config.display()),
    ];
    argv.extend_from_slice(args);
    Ok((docker_executable()?, argv))
}

async fn run(args: &[String]) -> Result<String, String> {
    let (program, argv) = command(args)?;
    let r = run_with_spawn_priority(
        &program,
        &argv,
        Rq {
            t: 30,
            keep: true,
            private_helper: true,
            strip_provider_secrets: true,
            strip_worker_secrets: true,
            rm: remove_overrides(),
            ..Default::default()
        },
        false,
        true,
    )
    .await
    .0;
    if r.c != 0 || !r.e.is_empty() {
        return Err(UNAVAILABLE.into());
    }
    let line =
        r.o.strip_suffix("\r\n")
            .or_else(|| r.o.strip_suffix('\n'))
            .unwrap_or(&r.o);
    if line.contains(['\r', '\n', '\0']) || line.trim() != line {
        return Err(REFUSED.into());
    }
    Ok(line.into())
}

pub(super) async fn docker(args: &[&str]) -> Result<String, String> {
    run(&args.iter().map(|arg| (*arg).into()).collect::<Vec<_>>()).await
}

pub(super) async fn object(kind: &str, key: &str) -> Result<Value, String> {
    let raw = docker(&[kind, "inspect", "--format", "{{json .}}", key]).await?;
    crate::codex_usage::unique_json(&raw).map_err(|_| REFUSED.into())
}

pub(super) struct Engine {
    pub(super) cpus: i64,
    pub(super) memory: i64,
    pub(super) architecture: &'static str,
    pub(super) kernel: String,
    pub(super) version: String,
}

fn version_label(value: &str) -> bool {
    value.len() <= 128
        && value.starts_with(|c: char| c.is_ascii_digit())
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-+_".contains(&c))
}

pub(super) fn capacity(cpus: i64, memory: i64, kernel: &str, version: &str) -> bool {
    (1..=4096).contains(&cpus)
        && memory >= MEMORY + 3 * 1024 * 1024 * 1024
        && version_label(kernel)
        && version_label(version)
}

pub(super) fn host_info(raw: &str) -> Result<Engine, String> {
    let (os, arch, cpus, memory, cgroup, security, kernel, version): (
        String,
        String,
        i64,
        i64,
        String,
        Vec<String>,
        String,
        String,
    ) = serde_json::from_str(raw).map_err(|_| REFUSED)?;
    let architecture = match arch.as_str() {
        "x86_64" | "amd64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        _ => return Err(REFUSED.into()),
    };
    let mut seccomp = security.iter().filter(|s| s.starts_with("name=seccomp"));
    if os != "linux"
        || cgroup != "2"
        || !capacity(cpus, memory, &kernel, &version)
        || seccomp.next().map(String::as_str) != Some("name=seccomp,profile=builtin")
        || seccomp.next().is_some()
    {
        return Err(REFUSED.into());
    }
    Ok(Engine {
        cpus,
        memory,
        architecture,
        kernel,
        version,
    })
}

// Do not request the complete daemon info object. It can contain private
// registry settings, proxy credentials and identifying labels.
const INFO: &str = concat!(
    "[{{json .OSType}},{{json .Architecture}},{{json .NCPU}},{{json .MemTotal}},",
    "{{json .CgroupVersion}},{{json .SecurityOptions}},{{json .KernelVersion}},",
    "{{json .ServerVersion}}]",
);

pub(super) async fn local_info() -> Result<Engine, String> {
    if !super::local_endpoint() {
        return Err(REFUSED.into());
    }
    host_info(&docker(&["info", "--format", INFO]).await?)
}

pub(super) async fn observed(pin: &Image) -> Result<(Engine, super::Payload), String> {
    let engine = local_info().await?;
    let image = object("image", &pin.0).await?;
    inspect::image(&image, pin, engine.architecture)?;
    let payload = super::Payload {
        arch: engine.architecture.into(),
        layers: image["RootFS"]["Layers"].clone(),
    };
    Ok((engine, payload))
}

pub(super) async fn verified(pin: &Image) -> Result<Engine, String> {
    observed(pin).await.map(|(engine, _)| engine)
}

pub(super) async fn lookup(plan: &Plan) -> Result<Option<String>, String> {
    let id = docker(&[
        "ps",
        "-aq",
        "--no-trunc",
        "--filter",
        &format!("name=^/{}$", plan.name),
    ])
    .await?;
    if id.is_empty() {
        return Ok(None);
    }
    if !super::identifier(&id) {
        return Err(REFUSED.into());
    }
    Ok(Some(id))
}

async fn exclusive_volume(plan: &Plan, id: &str) -> Result<(), String> {
    let name = &plan.volume;
    let filter = format!("volume={name}");
    let query = ["ps", "-aq", "--no-trunc", "--filter", &filter];
    let (volume, users) = tokio::try_join!(object("volume", name), docker(&query))?;
    inspect::volume(&volume, plan)?;
    if users != id {
        return Err(REFUSED.into());
    }
    Ok(())
}

async fn state(plan: &Plan, id: &str) -> Result<inspect::State, String> {
    let (data, ()) = tokio::try_join!(object("container", id), exclusive_volume(plan, id))?;
    inspect::container(&data, plan, id)
}

async fn create(a: &App, h: &Ho, plan: &Plan) -> Result<String, String> {
    plan.current(a, h)?;
    let name = docker(&[
        "volume",
        "create",
        "--driver",
        "local",
        "--label",
        &format!("{SCOPE}={}", plan.scope),
        &plan.volume,
    ])
    .await?;
    if name != plan.volume {
        return Err(REFUSED.into());
    }
    exclusive_volume(plan, "").await?;
    plan.current(a, h)?;
    let id = run(&plan.creation()).await?;
    if !super::identifier(&id) {
        return Err(REFUSED.into());
    }
    Ok(id)
}

// Docker discards OomKillDisable on cgroup v2. Check the kernel's effective
// limits and confinement in the same container before admitting a script.
async fn effective(plan: &Plan, id: &str) -> Result<(), String> {
    let probe = format!(
        r#"test "$(id -u):$(id -g)" = '{user}'
test "$(< /sys/fs/cgroup/memory.max)" = '{memory}'
test "$(< /sys/fs/cgroup/memory.swap.max)" = 0
test "$(< /sys/fs/cgroup/pids.max)" = '{pids}'
test "$(< /sys/fs/cgroup/cpu.max)" = '{quota} 100000'
grep -Eq '^CapEff:[[:space:]]+0+$' /proc/self/status
grep -Eq '^CapBnd:[[:space:]]+0+$' /proc/self/status
grep -Eq '^NoNewPrivs:[[:space:]]+1$' /proc/self/status
grep -Eq '^Seccomp:[[:space:]]+2$' /proc/self/status
test ! -e /var/run/docker.sock
test "$(ls -1 /sys/class/net)" = lo
grep -Eq ' / ro(,| )' /proc/self/mountinfo
printf verified"#,
        user = super::USER,
        memory = MEMORY,
        pids = super::MAX_PIDS,
        quota = plan.cpu * 100_000
    );
    if docker(&[
        "exec",
        "--workdir",
        "/",
        id,
        "bash",
        "--noprofile",
        "--norc",
        "-ec",
        &probe,
    ])
    .await?
        != "verified"
    {
        return Err(REFUSED.into());
    }
    Ok(())
}

pub(super) async fn existing(plan: &Plan) -> Result<Option<String>, String> {
    if let Some(id) = lookup(plan).await? {
        if state(plan, &id).await? == inspect::State::Running {
            effective(plan, &id).await?;
            return Ok(Some(id));
        }
    }
    Ok(None)
}

pub(super) async fn prepare(a: &App, h: &Ho, plan: &Plan) -> Result<String, String> {
    if !h.ssh.is_empty() || !h.dk || !h.on || verified(&plan.image).await?.cpus < plan.cpu {
        return Err(UNAVAILABLE.into());
    }
    let id = match lookup(plan).await? {
        Some(id) => id,
        None => create(a, h, plan).await?,
    };
    if state(plan, &id).await? == inspect::State::Stopped {
        plan.current(a, h)?;
        if docker(&["start", &id]).await? != id
            || state(plan, &id).await? != inspect::State::Running
        {
            return Err(REFUSED.into());
        }
    }
    effective(plan, &id).await?;
    Ok(id)
}
