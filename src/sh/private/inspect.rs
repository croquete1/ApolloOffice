//! Validate the effective Docker objects, including inherited image defaults.
use super::{Image, Plan, HOME, MAX_PIDS, MEMORY, REFUSED, SCOPE, TMP, USER};
use serde_json::{json, Value};

pub(super) const PATH: &str =
    "PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const TOOLS: &str = "io.apollo-office.worker-tools";
pub(super) const REVISION: &str = "2026.12.26.2";
const ENV: &[&str] = &[
    PATH,
    "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt",
    "RUSTUP_HOME=/usr/local/rustup",
    "CARGO_TERM_COLOR=never",
    "CARGO_INCREMENTAL=0",
    "PIP_BREAK_SYSTEM_PACKAGES=1",
];

fn exact_env(v: &Value, add: &[&str]) -> bool {
    let Some(list) = v.as_array() else {
        return false;
    };
    list.len() == ENV.len() + add.len()
        && ENV
            .iter()
            .chain(add)
            .all(|pair| list.iter().any(|entry| entry == pair))
}

fn empty(v: &Value) -> bool {
    match v {
        Value::Array(values) => values.is_empty(),
        Value::Object(entries) => entries.is_empty(),
        Value::Null => true,
        _ => false,
    }
}

fn require(ok: bool) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(REFUSED.into())
    }
}

pub(super) fn image(v: &Value, pin: &Image, arch: &str) -> Result<(), String> {
    let c = &v["Config"];
    require(
        v["Id"] == pin.0
            && v["Os"] == "linux"
            && matches!(arch, "amd64" | "arm64")
            && v["Architecture"] == arch
            && empty(&c["Entrypoint"])
            && empty(&c["Volumes"])
            && empty(&c["OnBuild"])
            && empty(&c["ExposedPorts"])
            && c["Labels"].get(SCOPE).is_none()
            && c["Labels"][TOOLS] == REVISION
            && exact_env(
                &c["Env"],
                &[
                    "CARGO_HOME=/usr/local/cargo",
                    "FNM_DIR=/opt/apollo-fnm",
                    "APOLLO_OFFICE_FNM=1",
                ],
            ),
    )
}

pub(super) fn volume(v: &Value, plan: &Plan) -> Result<(), String> {
    require(
        v["Name"] == plan.volume
            && v["Driver"] == "local"
            && v["Scope"] == "local"
            && v["Labels"] == json!({(SCOPE):plan.scope})
            && v.get("Options").is_some_and(empty),
    )
}

fn no_network(v: &Value) -> bool {
    let nets = &v["NetworkSettings"]["Networks"];
    let net = &nets["none"];
    nets.as_object().is_some_and(|map| map.len() == 1)
        && [
            "IPAddress",
            "Gateway",
            "GlobalIPv6Address",
            "IPv6Gateway",
            "MacAddress",
        ]
        .iter()
        .all(|k| net[k] == "")
        && ["Links", "Aliases", "DriverOpts", "IPAMConfig"]
            .iter()
            .all(|k| empty(&net[k]))
        && empty(&v["NetworkSettings"]["Ports"])
}

fn restricted(h: &Value, plan: &Plan) -> bool {
    let forbidden = [
        "PortBindings",
        "CapAdd",
        "Binds",
        "VolumesFrom",
        "Links",
        "Devices",
        "DeviceRequests",
        "DeviceCgroupRules",
        "GroupAdd",
        "ExtraHosts",
        "Dns",
        "DnsOptions",
        "DnsSearch",
        "Sysctls",
        "StorageOpt",
    ];
    let confined = [
        "/proc/bus",
        "/proc/fs",
        "/proc/irq",
        "/proc/sys",
        "/proc/sysrq-trigger",
    ];
    let masked = [
        "/proc/kcore",
        "/proc/keys",
        "/proc/timer_list",
        "/sys/firmware",
    ];
    forbidden.iter().all(|field| empty(&h[field]))
        && [
            ("ReadonlyPaths", confined.as_slice()),
            ("MaskedPaths", masked.as_slice()),
        ]
        .iter()
        .all(|(field, paths)| {
            h[field].as_array().is_some_and(|list| {
                paths
                    .iter()
                    .all(|path| list.iter().any(|item| item == path))
            })
        })
        && ["PidMode", "UTSMode", "UsernsMode", "CgroupParent"]
            .iter()
            .all(|k| h[k] == "")
        && ["Privileged", "PublishAllPorts", "AutoRemove"]
            .iter()
            .all(|k| h[k] == false)
        && matches!(
            h.get("OomKillDisable"),
            Some(Value::Bool(false) | Value::Null)
        )
        && h["Init"] == true
        && h["ReadonlyRootfs"] == true
        && h["NetworkMode"] == "none"
        && h["IpcMode"] == "private"
        && h["CgroupnsMode"] == "private"
        && h["Runtime"] == "runc"
        && h["RestartPolicy"] == json!({"Name":"no","MaximumRetryCount":0})
        && h["LogConfig"]["Type"] == "none"
        && h["SecurityOpt"] == json!(["no-new-privileges"])
        && h["CapDrop"] == json!(["ALL"])
        && h["Memory"] == MEMORY
        && h["MemorySwap"] == MEMORY
        && h["PidsLimit"] == MAX_PIDS
        && h["CpuShares"] == 128
        && h["NanoCpus"] == plan.cpu * 1_000_000_000
        && h["Tmpfs"] == json!({"/tmp":TMP})
        && h["Mounts"] == json!([{"Type":"volume","Source":plan.volume,"Target":HOME}])
}

fn mounted(v: &Value, plan: &Plan) -> bool {
    let Some([m]) = v["Mounts"].as_array().map(Vec::as_slice) else {
        return false;
    };
    m["Type"] == "volume"
        && m["Driver"] == "local"
        && m["Name"] == plan.volume
        && m["Destination"] == HOME
        && m["RW"] == true
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum State {
    Running,
    Stopped,
}

pub(super) fn container(v: &Value, plan: &Plan, id: &str) -> Result<State, String> {
    let c = &v["Config"];
    let s = &v["State"];
    require(
        super::identifier(id)
            && v["Id"] == id
            && v["Name"] == format!("/{}", plan.name)
            && v["Image"] == plan.image.0
            && c["Image"] == plan.image.0
            && c["Labels"][SCOPE] == plan.scope
            && c["Labels"][TOOLS] == REVISION
            && c["User"] == USER
            && c["WorkingDir"] == HOME
            && empty(&c["Volumes"])
            && empty(&c["Entrypoint"])
            && empty(&c["ExposedPorts"])
            && c["Cmd"] == json!(["sleep", "infinity"])
            && c["Healthcheck"] == json!({"Test":["NONE"]})
            && exact_env(&c["Env"], &Plan::settings())
            && restricted(&v["HostConfig"], plan)
            && mounted(v, plan)
            && no_network(v),
    )?;
    require(
        ["Paused", "Restarting", "OOMKilled", "Dead"]
            .iter()
            .all(|k| s[k] == false)
            && s["Error"] == "",
    )?;
    match (
        s["Status"].as_str(),
        s["Running"].as_bool(),
        s["Pid"].as_i64(),
    ) {
        (Some("running"), Some(true), Some(1..)) => Ok(State::Running),
        (Some("created" | "exited"), Some(false), Some(0)) => Ok(State::Stopped),
        _ => Err(REFUSED.into()),
    }
}
