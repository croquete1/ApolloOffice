//! Only per-approval Docker workers may see private repository data.
use super::{App, Ho};
use crate::{db::Job, repository::Grant};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(crate) mod approval;
mod engine;
mod inspect;
pub(super) use engine::{command, remove_overrides};

pub(crate) const WORK: &str = "/home/nonroot/work";
const HOME: &str = "/home/nonroot";
const USER: &str = "65532:65532";
const TMP: &str = "rw,noexec,nosuid,nodev,size=256m";
const CACHE: &str = "/home/nonroot/npm-downloads";
const IMAGE_SETTING: &str = "APOLLO_OFFICE_WORKER_IMAGE_ID";
const SCOPE: &str = "io.apollo-office.private-scope";
const REFUSED: &str = "Private worker identity or isolation could not be verified";
const UNAVAILABLE: &str = "Private Docker worker unavailable";
const MEMORY: i64 = 4096 * 1024 * 1024;
const MAX_PIDS: i64 = 512;

pub(crate) fn toolchain_preflight() -> String {
    let source = include_str!("private/toolchain.py");
    #[cfg(test)]
    let delayed = tests::stalled_toolchain(source);
    #[cfg(test)]
    let source = delayed.as_deref().unwrap_or(source);
    format!(
        "command -v git >/dev/null 2>&1 || exit 1\n/usr/bin/python3 -I -S -c {}",
        super::q(source)
    )
}

fn identifier(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        && s.bytes().any(|b| b != b'0')
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Payload {
    arch: String,
    layers: Value,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Image(String, Option<Payload>);

impl Image {
    fn parse(value: String) -> Result<Self, String> {
        value
            .strip_prefix("sha256:")
            .filter(|hex| identifier(hex))
            .ok_or(REFUSED)?;
        Ok(Self(value, None))
    }
    pub(crate) fn configured(private: bool) -> Result<Option<Self>, String> {
        match std::env::var(IMAGE_SETTING) {
            Err(std::env::VarError::NotPresent) => Ok(None),
            Ok(value) if private => Self::parse(value).map(Some),
            _ => Err(REFUSED.into()),
        }
    }
}

pub(crate) fn approved(a: &App) -> Result<&Image, String> {
    a.private_image.as_ref().ok_or(REFUSED)?.current()
}

pub(crate) fn eligible(a: &App, h: &Ho) -> bool {
    a.coordinator.is_none() || (h.dk && h.ssh.is_empty() && approved(a).is_ok())
}

fn local_endpoint() -> bool {
    std::env::var_os("DOCKER_HOST").is_none_or(|v| v == std::ffi::OsStr::new(&engine::endpoint()))
}

fn pinned<'a>(a: &'a App, h: &Ho) -> Result<&'a Image, String> {
    if !h.dk || !h.on || !h.ssh.is_empty() || a.coordinator.is_none() {
        return Err(REFUSED.into());
    }
    if !local_endpoint() {
        return Err(REFUSED.into());
    }
    approved(a)
}

pub(crate) async fn check_host(a: &App, h: &Ho) -> Result<i64, String> {
    let image = pinned(a, h)?;
    let capacity = engine::verified(image).await?.cpus;
    pinned(a, h)?;
    Ok(super::cap_docker_cpu(capacity, Some(capacity), h.cpu))
}

pub(crate) async fn startup(
    private: bool,
    pending: bool,
) -> Result<Option<approval::Permit>, String> {
    let mut image = Image::configured(private)?;
    // Verify a pending upgrade against Docker before opening SQLite. The
    // approved platform and layers must also equal those the engine returned.
    if let (true, Some(pin)) = (pending, &mut image) {
        pin.1 = Some(engine::observed(pin).await?.1);
    }
    approval::configured(image)
}

/// Read-only compatibility check. This cannot authorize a worker.
pub(crate) async fn verify_image(image: &Image) -> Result<Value, String> {
    let info = engine::verified(image).await?;
    Ok(engine_report(info, Some(image)))
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) async fn inspect_approved_engine() -> Result<(Value, approval::Permit), String> {
    if std::env::var_os("APOLLO_SIGNING_KEY_FILE").is_some() {
        return Err(REFUSED.into());
    }
    // Load the service policy first. The ordinary compatibility command
    // deliberately accepts a bare image ID, without signed layer evidence.
    let permit = startup(true, false).await?.ok_or(REFUSED)?;
    let engine = verify_image(permit.current()?).await?;
    Ok((engine, permit))
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) async fn inspect_engine() -> Result<Value, String> {
    if let Some(image) = Image::configured(true)? {
        return verify_image(&image).await;
    }
    Ok(engine_report(engine::local_info().await?, None))
}

fn engine_report(info: engine::Engine, image: Option<&Image>) -> Value {
    json!({
        "image_id": image.map(|pin| &pin.0),
        "worker_tools": image.map(|_| inspect::REVISION),
        "docker_server": info.version,
        "linux_kernel": info.kernel,
        "architecture": info.architecture,
        "cpus": info.cpus,
        "memory_bytes": info.memory,
        "cgroup_version": 2,
        "seccomp": "builtin",
    })
}

/// Dashboard connectivity probe. Job admission still requires check_host.
pub(crate) async fn local_engine() -> bool {
    local_endpoint()
        && engine::docker(&["info", "--format", "{{.OSType}}"])
            .await
            .is_ok_and(|value| value == "linux")
}

pub(crate) struct Request<'a> {
    pub(super) repo: &'a str,
    expected: Option<(i64, &'a str)>,
}

impl<'a> Request<'a> {
    pub(crate) fn job(j: &'a Job) -> Self {
        Self {
            repo: &j.repo,
            expected: j.d["private_worker"].as_str().map(|s| (j.id, s)),
        }
    }
}

impl<'a> From<&'a crate::app::Rn> for Request<'a> {
    fn from(r: &'a crate::app::Rn) -> Self {
        Self {
            repo: &r.repo,
            expected: r.worker.as_ref().map(|(id, scope)| (*id, scope.as_str())),
        }
    }
}

#[cfg(test)]
impl<'a> From<&'a str> for Request<'a> {
    fn from(repo: &'a str) -> Self {
        Self {
            repo,
            expected: None,
        }
    }
}

struct Plan {
    scope: String,
    name: String,
    volume: String,
    image: Image,
    grant: Grant,
    job: Option<i64>,
    cpu: i64,
}

impl Plan {
    fn new(a: &App, h: &Ho, repo: &str, job: Option<i64>) -> Result<Self, String> {
        Self::read(a, &a.db.0.lock().unwrap(), h, repo, job)
    }

    fn read(
        a: &App,
        c: &rusqlite::Connection,
        h: &Ho,
        repo: &str,
        job: Option<i64>,
    ) -> Result<Self, String> {
        let image = pinned(a, h)?.clone();
        let installation = a.coordinator.as_ref().ok_or(REFUSED)?.instance();
        let grant = crate::repository::snapshot(c, repo, job)
            .map_err(|_| REFUSED)?
            .ok_or(REFUSED)?;
        let trust: String = c
            .query_row("select trust from rp where full=?", [repo], |row| {
                row.get(0)
            })
            .map_err(|_| REFUSED)?;
        if !grant.private()
            || h.skips(repo)
            || !super::accepts(h, &trust)
            || super::configured_host(c, &h.id)
                .map_err(|_| REFUSED)?
                .as_ref()
                != Some(h)
        {
            return Err(REFUSED.into());
        }
        let raw: String = c
            .query_row(
                "select v from kv where k=?",
                [format!("cpu:{}", h.id)],
                |row| row.get(0),
            )
            .map_err(|_| UNAVAILABLE)?;
        let cpu = serde_json::from_str::<i64>(&raw)
            .ok()
            .filter(|n| (1..=4096).contains(n) && (h.cpu == 0 || *n <= h.cpu))
            .ok_or(UNAVAILABLE)?;
        let key = json!([
            "private-worker-v1",
            installation,
            grant.evidence(),
            h.id,
            engine::endpoint(),
            image.0,
            cpu
        ]);
        let scope = hex::encode(Sha256::digest(key.to_string().as_bytes()));
        let name = format!("ao-private-{scope}");
        let volume = format!("{name}-data");
        Ok(Self {
            scope,
            name,
            volume,
            image,
            grant,
            cpu,
            job,
        })
    }

    fn current(&self, a: &App, h: &Ho) -> Result<(), String> {
        let c = a.db.0.lock().unwrap();
        let reread = Self::read(a, &c, h, &self.grant.full, self.job)?;
        if reread.grant != self.grant || reread.scope != self.scope {
            return Err(REFUSED.into());
        }
        if let Some(id) = self.job {
            let raw:String=c.query_row("select d from jobs where id=? and repo=? and st in ('ready','repro','fix','ci','review','gate','hunt','submit')",rusqlite::params![id,self.grant.full],|r|r.get(0)).map_err(|_|REFUSED)?;
            let receipt = crate::codex_usage::unique_json(&raw).map_err(|_| REFUSED)?;
            if receipt["h"] != h.id
                || receipt["private_worker"] != self.scope
                || crate::pipe::cancellation_requested_on(&c, id).map_err(|_| REFUSED)?
            {
                return Err(REFUSED.into());
            }
        }
        Ok(())
    }
    fn settings() -> [&'static str; 8] {
        [
            "HOME=/home/nonroot",
            "CARGO_HOME=/home/nonroot/.cargo",
            "FNM_DIR=/home/nonroot/.fnm",
            "APOLLO_OFFICE_FNM=0",
            "pnpm_config_pm_on_fail=error",
            "pnpm_config_offline=true",
            "TMPDIR=/home/nonroot/tmp",
            "GIT_CONFIG_NOSYSTEM=1",
        ]
    }

    fn creation(&self) -> Vec<String> {
        let mut args = vec![
            "create".into(),
            "--pull=never".into(),
            "--init".into(),
            "--name".into(),
            self.name.clone(),
            "--user".into(),
            USER.into(),
            "--label".into(),
            format!("{SCOPE}={}", self.scope),
            "--cap-drop=ALL".into(),
            "--security-opt=no-new-privileges".into(),
            "--read-only".into(),
            "--network=none".into(),
            "--ipc=private".into(),
            "--cgroupns=private".into(),
            format!("--pids-limit={MAX_PIDS}"),
            "--no-healthcheck".into(),
            "--restart=no".into(),
            "--log-driver=none".into(),
            format!("--cpus={}", self.cpu),
            "--cpu-shares=128".into(),
            format!("--memory={MEMORY}"),
            format!("--memory-swap={MEMORY}"),
            "--tmpfs".into(),
            format!("/tmp:{TMP}"),
            "--mount".into(),
            format!("type=volume,source={},target={HOME}", self.volume),
            "--workdir".into(),
            HOME.into(),
        ];
        for entry in Self::settings() {
            args.push(format!("--env={entry}"));
        }
        args.extend([self.image.0.clone(), "sleep".into(), "infinity".into()]);
        args
    }
}

pub(crate) fn checkpoint(
    a: &App,
    c: &rusqlite::Connection,
    j: &Job,
    next: &Value,
) -> rusqlite::Result<bool> {
    let Some(h) = super::configured_host(c, &j.h())? else {
        return Ok(false);
    };
    let plan =
        Plan::read(a, c, &h, &j.repo, Some(j.id)).map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok(next["private_worker"] == plan.scope
        && next["h"] == h.id
        && !crate::pipe::cancellation_requested_on(c, j.id)?)
}

pub(crate) fn reserve(a: &App, j: &Job, grant: &Grant) -> Result<String, String> {
    let h = super::try_ho(a, &j.h())
        .map_err(|_| REFUSED)?
        .ok_or(REFUSED)?;
    let plan = Plan::new(a, &h, &j.repo, Some(j.id))?;
    if plan.grant != *grant {
        return Err(REFUSED.into());
    }
    Ok(plan.scope)
}

pub(crate) fn binding(a: &App, j: &Job) -> Result<String, String> {
    let h = super::try_ho(a, &j.h())
        .map_err(|_| REFUSED)?
        .ok_or(REFUSED)?;
    let plan = Plan::new(a, &h, &j.repo, Some(j.id))?;
    plan.current(a, &h)?;
    Ok(plan.scope)
}

pub(crate) fn verify_job(a: &App, j: &Job) -> Result<(), String> {
    // A private retry keeps its volume pinned through Vet. Only validate
    // that reservation here. Plan::current still forbids worker I/O in Vet.
    if j.st == "vet" && j.d.get("private_worker").is_some() {
        let c = a.db.0.lock().unwrap();
        let raw: String = c
            .query_row(
                "select d from jobs where id=?1 and repo=?2 and st='vet' and kind='fix'",
                rusqlite::params![j.id, j.repo],
                |row| row.get(0),
            )
            .map_err(|_| REFUSED)?;
        return (j.d.get("private_source").is_none()
            && j.d.get("private_grant").is_none()
            && crate::codex_usage::unique_json(&raw).ok().as_ref() == Some(&j.d)
            && checkpoint(a, &c, j, &j.d).map_err(|_| REFUSED)?)
        .then_some(())
        .ok_or_else(|| REFUSED.into());
    }
    if (j.d.get("private_worker").is_some()
        || j.d.get("private_source").is_some()
        || j.d.get("private_grant").is_some())
        && j.d["private_worker"] != binding(a, j)?
    {
        return Err(REFUSED.into());
    }
    Ok(())
}

pub(super) async fn target(a: &App, h: &Ho, request: Request<'_>) -> Result<String, String> {
    let (id, scope) = request.expected.ok_or(REFUSED)?;
    let plan = Plan::new(a, h, request.repo, Some(id))?;
    if plan.scope != scope {
        return Err(REFUSED.into());
    }
    plan.current(a, h)?;
    let id = Box::pin(engine::prepare(a, h, &plan)).await?;
    plan.current(a, h)?;
    Ok(id)
}
const STORAGE: &str = r#"available=$(df -Pk /home/nonroot | awk 'NR==2 {print $4}') || exit 1
case "$available" in ''|*[!0-9]*) exit 1;; esac
if [ "$available" -lt 5242880 ]; then echo 'Private worker requires 5 GiB free' >&2; exit 1; fi
"#;

/// Apply after PRE in both shells, before priority helpers, timeout or Git.
/// A repository's persistent home can contain files left by previous jobs.
pub(super) fn command_header() -> String {
    format!(
        "{}export {} GIT_CONFIG_GLOBAL=/dev/null GIT_CEILING_DIRECTORIES={WORK}\n\
         export GIT_CONFIG_COUNT=4 GIT_CONFIG_KEY_0=core.hooksPath GIT_CONFIG_VALUE_0=/dev/null\n\
         export GIT_CONFIG_KEY_1=core.fsmonitor GIT_CONFIG_VALUE_1=false\n\
         export GIT_CONFIG_KEY_2=protocol.allow GIT_CONFIG_VALUE_2=never\n\
         export GIT_CONFIG_KEY_3=protocol.file.allow GIT_CONFIG_VALUE_3=always\n",
        super::PRE,
        inspect::PATH,
    )
}

pub(super) fn environment(isolate_npm: bool) -> String {
    let mut setup = format!(
        "umask 077\n{STORAGE}mkdir -p -- /home/nonroot/{{tmp,work,.cargo,.fnm}} || exit 1\n"
    );
    if isolate_npm {
        setup.push_str(&super::isolated_npm_cache_setup(CACHE));
    }
    setup
}

pub(super) async fn maintenance(a: &App, h: &Ho, limit_kib: u64) -> Result<super::Out, String> {
    pinned(a, h)?;
    let rows =
        a.db.try_all(
            "select full,trust from rp where on_=1 order by full",
            crate::pa![],
        )
        .map_err(|_| REFUSED)?;
    let mut plans = Vec::new();
    for row in rows {
        let repo = row["full"].as_str().ok_or(REFUSED)?;
        let trust = row["trust"]
            .as_str()
            .filter(|v| matches!(*v, "trusted" | "untrusted"))
            .ok_or(REFUSED)?;
        if !h.skips(repo) && super::accepts(h, trust) {
            plans.push(Plan::new(a, h, repo, None)?);
        }
    }
    let script=format!(
        "umask 077\n[ ! -L {CACHE} ] && [ ! -L {CACHE}/_cacache ] || exit 1\n{} || exit 1\n{}\n{STORAGE}",
        super::npm_orphan_cleanup_cmd_for("/tmp"),super::npm_cache_cleanup_cmd_for(CACHE,limit_kib));
    let mut result = super::Out::default();
    for plan in plans {
        let Some(id) = engine::existing(&plan).await? else {
            continue;
        };
        let (program, argv) = command(
            &[
                "exec", "-i", &id, "timeout", "-k", "5", "120s", "bash", "-s",
            ]
            .map(str::to_owned),
        )?;
        plan.current(a, h)?;
        let out = super::run_with_spawn_priority(
            &program,
            &argv,
            super::Rq {
                i: Some(script.clone()),
                t: 140,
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
        if out.c != 0 {
            return Err(UNAVAILABLE.into());
        }
        if out.o.lines().any(|line| line == "npm cache cleaned") {
            result.o = "npm cache cleaned".into();
        }
    }
    Ok(result)
}

#[cfg(test)]
pub(crate) mod tests;
