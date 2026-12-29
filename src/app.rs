use crate::db::{now, Db};
use crate::pa;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub const V: &str = env!("CARGO_PKG_VERSION");
pub const WS: &[&str] = &[
    "scout", "guard", "vet", "watcher", "hunter", "repro", "fixer", "ci", "reviewer", "submit",
];

#[derive(Clone, Serialize, Default)]
pub struct Wk {
    pub st: String,
    pub say: String,
    pub job: Option<i64>,
    pub md: String,
    pub hold: bool,
    pub t: i64,
    pub mood: String,
    pub cmds: Vec<(i64, String)>,
}

#[derive(Clone, Serialize, Default)]
pub struct Of {
    pub off: bool,
    pub pause: String,
    pub man: bool,
    pub rst: i64,
    pub rl: String,
    pub warn: bool,
    pub vn: usize,
    pub net: BTreeMap<String, bool>,
}

#[derive(Clone, Serialize)]
pub struct Fl {
    pub a: String,
    pub b: String,
    pub t: i64,
    pub k: String,
}

#[derive(Default)]
pub struct Lv {
    pub w: BTreeMap<String, Wk>,
    pub o: Of,
    pub fl: Vec<Fl>,
    pub ln: HashMap<i64, String>,
    pub cil: HashMap<i64, String>,
    pub hst: HashMap<String, Value>,
}

#[derive(Clone, Default)]
pub struct Rn {
    /// Captured by the controller when opening the model's worker session.
    pub worker: Option<(i64, String)>,
    /// Repository whose code runs here; selects its trust-tier container.
    /// Empty only in fixtures without a configured repository.
    pub repo: String,
    pub h: String,
    pub dir: String,
    pub w: String,
    pub md: String,
    /// Controller-driven staged TDD: the office owns git history, so the model
    /// must not create/amend commits or move refs from its shell.
    pub staged: bool,
}

pub struct App {
    pub db: Db,
    /// Last settings read successfully, and whether the latest read failed.
    settings_cache: Mutex<Option<Value>>,
    settings_unavailable: std::sync::atomic::AtomicBool,
    pub dd: PathBuf,
    pub port: u16,
    pub inbound_reports: bool,
    pub actions_poll: bool,
    pub(crate) coordinator: Option<crate::coordination::Coordinator>,
    pub(crate) provider_files: crate::routing::policy::Files,
    pub(crate) private_image: Option<crate::sh::private::approval::Permit>,
    pub me: PathBuf,
    pub lv: Mutex<Lv>,
    pub(crate) probes: Arc<Mutex<crate::net::ProbeBook>>,
    pub(crate) probe_failures: Mutex<std::collections::HashMap<String, u32>>,
    pub(crate) dashboard_stream: crate::web::DashboardStream,
    pub hc: reqwest::Client,
    pub act: Mutex<HashSet<String>>,
    // Serializes npm-cache maintenance with new work admission per host.
    pub cache_maintenance: Mutex<HashSet<String>>,
    // Blocks admission while an explicit machine setup is in flight.
    pub(crate) host_setup: Mutex<HashSet<String>>,
    // Retained setup gates need operator-visible recovery guidance.
    pub(crate) host_setup_uncertain: Mutex<HashSet<String>>,
    // Docker readiness is tied to the exact configuration that was ensured.
    pub(crate) host_ens: Mutex<HashMap<String, crate::sh::Ho>>,
    pub(crate) host_ing: Mutex<HashMap<String, crate::sh::Ho>>,
    // Hold Hunter admission when a failure counter could not be persisted.
    pub hunt_storage_holds: Mutex<HashSet<String>>,
    // A failed CI receipt write must not be mistaken for an absent hold.
    pub(crate) pending_ci_holds: Mutex<HashMap<(String, String), Value>>,
    pub lk: Mutex<HashSet<i64>>,
    pub lanes: Mutex<HashSet<String>>,
    pub sem: Mutex<HashMap<String, usize>>,
    pub runs: Mutex<HashMap<String, Rn>>,
    pub cache: Mutex<HashMap<String, (i64, usize, Value)>>,
    pub(crate) metadata_flights: crate::gh::MetadataFlights,
    pub(crate) head_observations: Mutex<HashMap<String, crate::gh::HeadObservation>>,
    pub(crate) head_observation_generation: std::sync::atomic::AtomicU64,
    // Keep a provider unavailable until its failed cooldown write is repaired.
    pending_provider_failures: Mutex<HashMap<String, (String, i64)>>,
    pub codex_usage: Mutex<Value>,
    codex_background: tokio::sync::Semaphore,
    pub vtk: Mutex<HashSet<i64>>,
    pub sw: tokio::sync::Notify,
    pub(crate) vet_wake: tokio::sync::Notify,
    pub(crate) approval_wake: tokio::sync::Notify,
    pub steward_wake: tokio::sync::Notify,
    pub(crate) steward_review_wake: tokio::sync::Notify,
    pub merge_in_progress: Mutex<HashSet<String>>,
    pub vk: Mutex<Option<zeroize::Zeroizing<[u8; 32]>>>,
    pub quit: tokio::sync::Notify,
    pub(crate) restart: Mutex<Option<crate::upd::InstallRequest>>,
    pub drain: std::sync::atomic::AtomicBool,
    // Serializes new work/merge admission with the update shutdown decision.
    pub update_transition: Mutex<()>,
    pub oa: Mutex<HashMap<String, crate::goog::Pending>>,
    /// Test-only queue of scripted FIXER phase responses, so the staged state
    /// machine can be driven without a real model. Each entry may carry `_files`
    /// (a path->content map written to the run dir) and `_delete` (paths removed)
    /// which are applied before the remaining JSON is returned as the model answer.
    #[cfg(test)]
    pub sim: Mutex<std::collections::VecDeque<Value>>,
}

pub type Ax = Arc<App>;

pub static CHG: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub fn chg() {
    CHG.notify_waiters();
}

// Separate queue events from high-frequency UI/telemetry changes. Wakes are
// advisory: the scheduler still rechecks all durable admission gates.
pub static SCHEDULE_WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub fn schedule_wake() {
    SCHEDULE_WAKE.notify_waiters();
}

#[derive(Debug)]
pub enum X {
    Drop(String),
    Back(String),
    Lim(String),
    Net(String),
    // A safe phase boundary can return its lane to the scheduler.
    Defer(String),
    Host(String, String),
    E(String),
}

impl std::fmt::Display for X {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            X::Drop(s)
            | X::Back(s)
            | X::Lim(s)
            | X::Net(s)
            | X::Defer(s)
            | X::E(s)
            | X::Host(_, s) => {
                write!(f, "{s}")
            }
        }
    }
}

pub type R<T> = Result<T, X>;

pub fn e<T>(s: impl Into<String>) -> R<T> {
    Err(X::E(s.into()))
}

pub fn drop<T>(s: impl Into<String>) -> R<T> {
    Err(X::Drop(s.into()))
}

pub fn netish(s: &str) -> bool {
    regex::Regex::new(r"(?i)could not resolve|timed out|connection (reset|refused|closed)|network is unreachable|ENOTFOUND|ECONN|EAI_AGAIN|kex_exchange|Broken pipe|ssh: connect|error connecting|Could not resolve host|TLS handshake").unwrap().is_match(s)
}

pub fn hostish(s: &str) -> bool {
    regex::Regex::new(r"(?i)container \S+ is (paused|not running|restarting)|no such container|cannot connect to the docker daemon|is the docker daemon running|machine \S+ is gone|connection closed by|kex_exchange|ssh: connect|permission denied \(publickey|host key verification failed|ssh_exchange_identification|connection timed out during banner").unwrap().is_match(s)
}

pub fn ddir(o: Option<PathBuf>) -> PathBuf {
    if let Some(p) = o.or_else(|| std::env::var_os("APOLLO_OFFICE_DATA").map(PathBuf::from)) {
        return p;
    }
    dd0()
}

pub fn dd0() -> PathBuf {
    if cfg!(windows) {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("ApolloOffice")
    } else if cfg!(target_os = "macos") {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("ApolloOffice")
    } else {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("apollo-office")
    }
}

pub fn dset() -> Value {
    json!({
        "md": {
            "scout": "claude-haiku-5-5", "guard": "claude-haiku-5-5", "vet": "claude-haiku-5-5", "watcher": "claude-haiku-5-5",
            "repro": "claude-haiku-5-5", "repro2": "claude-sonnet-5-5", "fixer": "claude-sonnet-5-5", "hunter": "claude-sonnet-5-5",
            "reviewer": "claude-haiku-5-5", "big": "claude-opus-5-5"
        },
        "big": true,
        "hunters": 2,
        "tokday": 0,
        "budday": 0,
        "codex_hunt_reserve_percent": 15,
        "codex_forecast_deferral": false,
        "resource_profile": "manual",
        "adaptive_routing": false,
        "adaptive_support_routing": false,
        "supervised_lessons": false,
        "ntfy": "",
        "discord": "",
        "updates": false,
        "prov": {}
    })
}

/// Field-level validation of persisted owner settings, matching what the
/// settings endpoint writes. Anything else is corruption: the office keeps the
/// last good settings and pauses instead of silently dropping, for example,
/// the owner's working hours. Daily token/budget limits keep their own strict
/// reader (`try_daily_budget_limits`) and are not duplicated here.
pub(crate) fn valid_settings(value: &Value) -> bool {
    let Some(settings) = value.as_object() else {
        return false;
    };
    let time = |v: Option<&Value>| {
        v.and_then(Value::as_str).is_some_and(|t| {
            t.split_once(':').is_some_and(|(h, m)| {
                h.len() == 2
                    && m.len() == 2
                    && h.parse::<u32>().is_ok_and(|h| h < 24)
                    && m.parse::<u32>().is_ok_and(|m| m < 60)
            })
        })
    };
    let booleans = [
        "big",
        "codex_forecast_deferral",
        "adaptive_routing",
        "adaptive_support_routing",
        "supervised_lessons",
        "updates",
    ];
    let wh_valid = settings.get("wh").is_none_or(|wh| {
        wh.as_object().is_some_and(|w| {
            w.get("on").is_none_or(Value::is_boolean)
                && (w.get("on") != Some(&json!(true)) || (time(w.get("from")) && time(w.get("to"))))
        })
    });
    let md_valid = settings.get("md").is_none_or(|md| {
        md.as_object()
            .is_some_and(|m| m.values().all(Value::is_string))
    });
    let non_negative_int = |k: &str| {
        settings
            .get(k)
            .is_none_or(|v| v.as_i64().is_some_and(|n| n >= 0))
    };
    let percent = settings.get("codex_hunt_reserve_percent").is_none_or(|v| {
        v.as_f64()
            .is_some_and(|p| p.is_finite() && (0.0..=100.0).contains(&p))
    });
    wh_valid
        && md_valid
        && booleans
            .iter()
            .all(|k| settings.get(*k).is_none_or(Value::is_boolean))
        && non_negative_int("hunters")
        && percent
        && settings.get("prov").is_none_or(Value::is_object)
}

pub(crate) fn valid_agent_hold_settings(value: &Value) -> bool {
    value.as_object().is_some_and(|settings| {
        WS.iter()
            .all(|worker| settings.get(*worker).map(Value::is_boolean).unwrap_or(true))
    })
}

fn load_agent_holds(db: &Db) -> (Value, bool) {
    let holds = match db.try_kg("hold") {
        Ok(Some(holds)) => holds,
        Ok(None) => json!({}),
        Err(error) => {
            eprintln!("agent holds could not be loaded: {error}");
            return (json!({}), false);
        }
    };
    let valid = valid_agent_hold_settings(&holds);
    if !valid {
        eprintln!("agent hold settings are invalid; holding all workers until repaired");
    }
    (holds, valid)
}

fn load_manual_pause(db: &Db) -> bool {
    match db.try_kg("man") {
        Ok(None) => false,
        Ok(Some(value)) => match value.as_bool() {
            Some(paused) => paused,
            None => {
                eprintln!("office pause setting is invalid; keeping the office paused");
                true
            }
        },
        Err(error) => {
            eprintln!("office pause could not be loaded: {error}");
            true
        }
    }
}

impl App {
    /// Constructs application state with a process-wide update/work admission gate.
    pub fn new(db: Db, dd: PathBuf, port: u16, me: PathBuf) -> App {
        let mut lv = Lv::default();
        let (ho, holds_valid) = load_agent_holds(&db);
        let provider_holds = load_provider_holds(&dd);
        for w in WS {
            lv.w.insert(
                w.to_string(),
                Wk {
                    st: "idle".into(),
                    hold: !holds_valid || ho[*w].as_bool().unwrap_or(false),
                    t: now(),
                    ..Default::default()
                },
            );
        }
        lv.o.man = load_manual_pause(&db);
        lv.o.rl = "allowed".into();
        App {
            db,
            dd,
            port,
            inbound_reports: false,
            actions_poll: false,
            coordinator: None,
            provider_files: crate::routing::policy::Files::configured(),
            private_image: None,
            me,
            lv: Mutex::new(lv),
            probes: Default::default(),
            probe_failures: Default::default(),
            dashboard_stream: crate::web::DashboardStream::default(),
            hc: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .user_agent(concat!("ApolloOffice/", env!("CARGO_PKG_VERSION")))
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .unwrap(),
            act: Mutex::new(HashSet::new()),
            cache_maintenance: Mutex::new(HashSet::new()),
            host_setup: Mutex::new(HashSet::new()),
            host_setup_uncertain: Mutex::new(HashSet::new()),
            host_ens: Mutex::new(HashMap::new()),
            host_ing: Mutex::new(HashMap::new()),
            hunt_storage_holds: Mutex::new(HashSet::new()),
            pending_ci_holds: Mutex::new(HashMap::new()),
            lk: Mutex::new(HashSet::new()),
            lanes: Mutex::new(HashSet::new()),
            sem: Mutex::new(HashMap::new()),
            runs: Mutex::new(HashMap::new()),
            cache: Mutex::new(HashMap::new()),
            metadata_flights: crate::gh::MetadataFlights::default(),
            head_observations: Mutex::new(HashMap::new()),
            head_observation_generation: std::sync::atomic::AtomicU64::new(0),
            pending_provider_failures: Mutex::new(provider_holds),
            codex_usage: Mutex::new(json!({"status":"loading"})),
            codex_background: tokio::sync::Semaphore::new(1),
            vtk: Mutex::new(HashSet::new()),
            sw: tokio::sync::Notify::new(),
            vet_wake: tokio::sync::Notify::new(),
            approval_wake: tokio::sync::Notify::new(),
            steward_wake: tokio::sync::Notify::new(),
            steward_review_wake: tokio::sync::Notify::new(),
            merge_in_progress: Mutex::new(HashSet::new()),
            vk: Mutex::new(None),
            quit: tokio::sync::Notify::new(),
            restart: Mutex::new(None),
            drain: std::sync::atomic::AtomicBool::new(false),
            update_transition: Mutex::new(()),
            oa: Mutex::new(HashMap::new()),
            #[cfg(test)]
            sim: Mutex::new(std::collections::VecDeque::new()),
            settings_cache: Mutex::new(None),
            settings_unavailable: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Effective settings. A failed read never silently falls back to the
    /// defaults (which would drop working hours, models and providers): the
    /// last settings read successfully are kept and `tick` pauses the office.
    pub fn set(&self) -> Value {
        // Absent settings are legitimate defaults; a stored non-object is
        // corruption and must not silently replace the owner's settings.
        let read = self
            .db
            .try_kg_strict("set")
            .and_then(|stored| match stored {
                None => Ok(Value::Null),
                Some(value) if valid_settings(&value) => Ok(value),
                Some(_) => Err(rusqlite::Error::InvalidQuery),
            });
        let s = match read {
            Ok(stored) => {
                self.settings_unavailable
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                stored
            }
            Err(error) => {
                if !self
                    .settings_unavailable
                    .swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    eprintln!("settings could not be read: {error}");
                }
                return self
                    .settings_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .unwrap_or_else(dset);
            }
        };
        let d = merge_settings(&s);
        *self
            .settings_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(d.clone());
        d
    }

    pub fn settings_unavailable(&self) -> bool {
        self.settings_unavailable
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

fn provider_hold_dir(dd: &std::path::Path) -> PathBuf {
    // Many unit tests share the system temp dir as data dir and run in
    // parallel; a hold written there by one test must not leak into another.
    // Tests that exercise restarts pass their own unique directory.
    #[cfg(test)]
    if dd == std::env::temp_dir() {
        return dd
            .join(format!("ao-test-holds-{}", std::process::id()))
            .join(
                format!("{:?}", std::thread::current().id())
                    .replace(|c: char| !c.is_ascii_alphanumeric(), ""),
            )
            .join("provider-hold");
    }
    dd.join("provider-hold")
}

fn provider_hold_path(dd: &std::path::Path, provider: &str) -> PathBuf {
    provider_hold_dir(dd).join(format!("{provider}.json"))
}

/// Test-only fault injection: abort the whole process at a named point of the
/// real writer, to prove a hold survives an abrupt interruption.
#[cfg(test)]
fn hold_abort_point(point: &str) {
    if std::env::var("APOLLO_TEST_HOLD_ABORT").as_deref() == Ok(point) {
        std::process::abort();
    }
}
#[cfg(not(test))]
fn hold_abort_point(_: &str) {}

fn write_provider_hold(
    dd: &std::path::Path,
    provider: &str,
    kind: &str,
    at: i64,
) -> std::io::Result<()> {
    use std::io::Write;
    let file = provider_hold_path(dd, provider);
    let parent = file.parent().unwrap_or(dd).to_path_buf();
    std::fs::create_dir_all(&parent)?;
    let tmp = file.with_extension("part");
    let mut handle = std::fs::File::create(&tmp)?;
    hold_abort_point("created");
    handle.write_all(json!({"kind":kind,"at":at}).to_string().as_bytes())?;
    hold_abort_point("written");
    handle.sync_all()?;
    std::mem::drop(handle);
    hold_abort_point("synced");
    std::fs::rename(&tmp, &file)?;
    hold_abort_point("renamed");
    #[cfg(unix)]
    std::fs::File::open(&parent)?.sync_all()?;
    Ok(())
}

/// Single place that retires a hold file once SQLite holds the cooldown.
fn clear_provider_hold(dd: &std::path::Path, provider: &str) {
    let file = provider_hold_path(dd, provider);
    for path in [file.with_extension("part"), file] {
        if let Err(error) = std::fs::remove_file(&path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!("provider hold file not removed for {provider}: {error}");
            }
        }
    }
}

/// Reloads provider holds whose SQLite persistence failed before a restart.
/// An unreadable hold file still blocks the provider (fail closed).
fn load_provider_holds(dd: &std::path::Path) -> HashMap<String, (String, i64)> {
    let mut holds = HashMap::new();
    for p in crate::prov::PV {
        let file = provider_hold_path(dd, p.id);
        // An interrupted write leaves only `.part`: it is still a hold.
        let read = |path: &std::path::Path| match std::fs::read_to_string(path) {
            Ok(raw) => Some(raw),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            // Present but unreadable (permissions, I/O): still a hold.
            Err(_) => Some(String::new()),
        };
        let Some(raw) = read(&file).or_else(|| read(&file.with_extension("part"))) else {
            continue;
        };
        let parsed: Option<(String, i64)> =
            serde_json::from_str::<Value>(&raw).ok().and_then(|v| {
                let kind = v["kind"]
                    .as_str()
                    .filter(|k| matches!(*k, "quota" | "network"))?;
                Some((kind.to_string(), v["at"].as_i64()?))
            });
        holds.insert(
            p.id.to_string(),
            parsed.unwrap_or_else(|| ("network".to_string(), now())),
        );
    }
    holds
}

fn merge_settings(s: &Value) -> Value {
    let mut d = dset();
    {
        if let Some(o) = s.as_object() {
            for (k, v) in o {
                if k == "md" {
                    if let Some(m) = v.as_object() {
                        for (a, b) in m {
                            if b.as_str().map(|x| !x.trim().is_empty()).unwrap_or(false) {
                                d["md"][a] = b.clone();
                            }
                        }
                    }
                } else {
                    d[k] = v.clone();
                }
            }
        }
    }
    d
}

impl App {
    pub fn md(&self, w: &str) -> String {
        if crate::routing::enabled(self) {
            if matches!(w, "fixer" | "repro") {
                if let Some(md) = self.set()["opencode_authors"].as_array().and_then(|rows| {
                    rows.iter()
                        .filter_map(|v| v.as_str())
                        .find(|md| crate::routing::is_opencode(md))
                }) {
                    return md.to_string();
                }
            }
            return crate::routing::FREE[0].into();
        }
        self.set()["md"][w]
            .as_str()
            .unwrap_or("claude-sonnet-5-5")
            .to_string()
    }

    pub fn say(&self, w: &str, m: &str, j: Option<i64>) {
        let s: String = m
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(240)
            .collect();
        {
            let mut l = self.lv.lock().unwrap();
            if let Some(x) = l.w.get_mut(w) {
                x.say = s.clone();
                x.t = now();
                if j.is_some() {
                    x.job = j;
                }
            }
        }
        self.db.run(
            "insert into ev(t,w,m,j) values(?,?,?,?)",
            pa![now(), w.to_string(), s, j],
        );
    }

    pub fn st(&self, w: &str, s: &str, j: Option<i64>, mood: &str) {
        let mut l = self.lv.lock().unwrap();
        if let Some(x) = l.w.get_mut(w) {
            x.st = s.into();
            x.job = j;
            x.mood = mood.into();
            x.t = now();
        }
        chg();
    }

    pub fn cmd(&self, w: &str, s: &str) {
        if let Some(x) = self.lv.lock().unwrap().w.get_mut(w) {
            x.cmds.push((now(), s.chars().take(160).collect()));
            let n = x.cmds.len();
            if n > 5 {
                x.cmds.drain(..n - 5);
            }
        }
        chg();
    }

    pub fn stmd(&self, w: &str, md: &str) {
        if let Some(x) = self.lv.lock().unwrap().w.get_mut(w) {
            x.md = md.into();
        }
        chg();
    }

    pub fn flow(&self, a: &str, b: &str, k: &str) {
        let mut l = self.lv.lock().unwrap();
        l.fl.push(Fl {
            a: a.into(),
            b: b.into(),
            t: now(),
            k: k.into(),
        });
        while l.fl.len() > 40 {
            l.fl.remove(0);
        }
        chg();
    }

    #[cfg(test)]
    pub fn tok(&self, w: &str, i: i64, o: i64) {
        self.db.run("insert into tok(day,w,tin,tout) values(?,?,?,?) on conflict(day,w) do update set tin=tin+excluded.tin, tout=tout+excluded.tout", pa![crate::db::day(), w.to_string(), i, o]);
    }

    pub fn hold(&self, w: &str) -> bool {
        let l = self.lv.lock().unwrap();
        l.w.get(w).map(|x| x.hold).unwrap_or(false) || l.o.man || !l.o.pause.is_empty()
    }

    pub async fn held(&self, w: &str) {
        loop {
            self.tick();
            if !self.hold(w) {
                return;
            }
            let j = self.lv.lock().unwrap().w.get(w).and_then(|x| x.job);
            if self
                .lv
                .lock()
                .unwrap()
                .w
                .get(w)
                .map(|x| x.st != "sleep")
                .unwrap_or(false)
            {
                self.st(w, "sleep", j, "");
            }
            sl(5000).await;
        }
    }

    pub fn tick(&self) {
        let n = now();
        let limits = self.db.try_daily_budget_limits().ok();
        let td = limits.map_or(0, |limits| limits.token_limit);
        let used = if td > 0 {
            self.db.try_daily_token_usage(&crate::db::day()).ok()
        } else if limits.is_some() {
            Some(0)
        } else {
            None
        };
        let wh = off_hours(&self.set()["wh"]);
        let bd = limits.map_or(0.0, |limits| limits.usd_limit);
        let bu = if bd > 0.0 {
            self.db.try_usd(None).ok()
        } else if limits.is_some() {
            Some(0.0)
        } else {
            None
        };
        let free_first = crate::routing::enabled(self);
        let settings = self.set();
        let settings_unavailable = self.settings_unavailable();
        // Only a Claude-only configuration needs the legacy global pause.
        // An explicitly configured alternative must remain usable.
        let mixed_providers = settings["md"].as_object().is_some_and(|models| {
            models.values().filter_map(Value::as_str).any(|md| {
                matches!(
                    crate::prov::parse(md).0,
                    "codex" | "opencode" | "nvidia" | "mistral" | "groq" | "openai" | "anthropic"
                )
            })
        });
        let mut l = self.lv.lock().unwrap();
        let p0 = l.o.pause.clone();
        if l.o.rst > 0 && l.o.rst <= n {
            l.o.rl = "allowed".into();
            l.o.rst = 0;
        }
        let lim = l.o.rl != "allowed" && l.o.rl != "allowed_warning" && l.o.rst > n;
        l.o.warn = l.o.rl == "allowed_warning";
        l.o.pause = if settings_unavailable {
            "settings unavailable; paused until the database recovers".into()
        } else if limits.is_none() || used.is_none() || bu.is_none() {
            "budget configuration invalid or ledger unavailable; paused until repaired".into()
        } else if lim && !free_first && !mixed_providers {
            format!(
                "Claude usage limit reached, paused until {}",
                crate::clock::local_label(l.o.rst, "%H:%M")
            )
        } else if td > 0 && used.is_some_and(|u| u >= td) {
            "daily token limit reached, paused until midnight".into()
        } else if bd > 0.0 && bu.is_some_and(|u| u >= bd) {
            format!("daily budget of ${bd:.2} reached, paused until midnight")
        } else if let Some(f) = wh {
            format!("outside working hours, resumes at {f}")
        } else {
            String::new()
        };
        let p1 = l.o.pause.clone();
        drop_(l);
        if p1 != p0 {
            self.say(
                "scout",
                if p1.is_empty() { "office resumed" } else { &p1 },
                None,
            );
        }
    }

    pub fn rl(&self, i: &Value) {
        let mut l = self.lv.lock().unwrap();
        if let Some(s) = i["status"].as_str() {
            l.o.rl = s.into();
        }
        if let Some(r) = i["resetsAt"].as_i64() {
            l.o.rst = r * 1000;
        }
        drop_(l);
        self.tick();
    }

    pub(crate) fn record_provider_failure(
        &self,
        provider: &str,
        kind: &str,
        at: i64,
    ) -> rusqlite::Result<()> {
        let mut pending = self.pending_provider_failures.lock().unwrap();
        // An older in-flight call must not replace a newer pending observation.
        if pending
            .get(provider)
            .is_some_and(|(_, previous)| *previous > at)
        {
            return Ok(());
        }
        // Recovery guarantee: the failure is protected across a restart only
        // once `<provider>.part` exists. An interruption before that point is
        // equivalent to never having observed the failure; the first call
        // after the restart detects it again. Every later point keeps either
        // the hold file or the durable SQLite cooldown.
        hold_abort_point("observed");
        pending.insert(provider.to_string(), (kind.to_string(), at));
        if let Err(file_error) = write_provider_hold(&self.dd, provider, kind, at) {
            eprintln!("provider hold could not be saved for {provider}: {file_error}");
        }
        if let Err(error) = self.db.provider_failure(provider, kind, at) {
            hold_abort_point("sqlite_failed");
            return Err(error);
        }
        pending.remove(provider);
        clear_provider_hold(&self.dd, provider);
        Ok(())
    }

    /// Check and repair the process-local storage hold under the same lock
    /// as failure publication. Never admit a call while repair is uncertain.
    fn repair_provider_failure(&self, provider: &str) -> rusqlite::Result<()> {
        let mut pending = self.pending_provider_failures.lock().unwrap();
        if let Some((kind, at)) = pending.get(provider) {
            // Start the full cooldown when persistence recovers, rather than
            // allowing a long storage outage to consume the entire delay.
            self.db.provider_failure(provider, kind, now().max(*at))?;
            pending.remove(provider);
            clear_provider_hold(&self.dd, provider);
        }
        Ok(())
    }

    pub fn provider_limit(&self, model: &str) -> Option<String> {
        let provider = crate::prov::parse(model).0;
        if self.repair_provider_failure(provider).is_err() {
            return Some(format!("{provider} cooldown storage repair pending"));
        }
        let at = now();
        if provider == "cc" {
            let l = self.lv.lock().unwrap();
            if l.o.rl != "allowed" && l.o.rl != "allowed_warning" && l.o.rst > at {
                return Some(
                    "Claude usage limit is active; try another configured provider".into(),
                );
            }
        }
        if provider == "codex" {
            let usage = self.codex_usage.lock().unwrap_or_else(|e| e.into_inner());
            if crate::codex_usage::hunt_reserve_reached(&usage, at, 0.0) {
                return Some("Codex quota exhausted in a current observed window".into());
            }
        }
        match self.db.provider_cooldown(provider, at) {
            Ok(Some(v)) => Some(format!(
                "{provider} cooldown ({}) until {}",
                v["kind"].as_str().unwrap_or("unavailable"),
                crate::clock::local_label(v["until"].as_i64().unwrap_or(at), "%H:%M:%S")
            )),
            Ok(None) => None,
            Err(_) => Some(format!("{provider} cooldown ledger unavailable")),
        }
    }

    /// Final provider admission serializes with failure publication, without
    /// retaining a mutex across the asynchronous provider request itself.
    /// Circuit-breaker state per provider for the dashboard: ready, cooldown
    /// (with kind and recovery time), probe in flight, probe due, a
    /// process-local storage hold, or an unreadable ledger.
    pub fn provider_status(&self, at: i64) -> Value {
        // Hold the same lock as failure publication so each provider is one
        // consistent observation. Display only: never an admission decision.
        let pending = self.pending_provider_failures.lock().unwrap();
        let rows: Vec<Value> = crate::prov::PV
            .iter()
            .map(|p| {
                let id = p.id;
                if let Some((kind, since)) = pending.get(id) {
                    return json!({"id":id,"state":"storage_hold","kind":kind,"since":since,"until":null});
                }
                match self.db.provider_breaker(id, at) {
                    Err(_) => json!({"id":id,"state":"unavailable","until":null}),
                    Ok((Some(v), _)) => {
                        let probing = v["probe_until"].as_i64().is_some_and(|t| t > at)
                            && v["probe_until"] == v["until"];
                        json!({"id":id,"state":if probing {"probe"} else {"cooldown"},
                            "kind":v["kind"],"count":v["count"],"until":v["until"]})
                    }
                    Ok((None, Some(v))) => json!({"id":id,"state":"probe_due",
                        "kind":v["kind"],"count":v["count"],"until":v["until"]}),
                    Ok((None, None)) => json!({"id":id,"state":"ready","until":null}),
                }
            })
            .collect();
        json!(rows)
    }

    pub(crate) fn admit_provider(
        &self,
        provider: &str,
        at: i64,
        lease_ms: i64,
    ) -> rusqlite::Result<crate::db::ProviderAdmission> {
        let pending = self.pending_provider_failures.lock().unwrap();
        if pending.contains_key(provider) {
            return Ok(crate::db::ProviderAdmission::Blocked);
        }
        self.db.provider_admission(provider, at, lease_ms)
    }

    /// Missing settings retain legacy defaults; unreadable or malformed
    /// settings must not silently lower an owner-configured reserve.
    pub(crate) fn codex_background_settings(&self) -> rusqlite::Result<Value> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = {
            let connection = self.db.0.lock().unwrap();
            connection
                .query_row("select v from kv where k='set'", [], |row| row.get(0))
                .optional()?
        };
        let settings = raw
            .as_deref()
            .map(crate::codex_usage::unique_json)
            .transpose()
            .map_err(|_| rusqlite::Error::InvalidQuery)?
            .unwrap_or_else(|| json!({}));
        if !settings.is_object()
            || settings
                .get("codex_hunt_reserve_percent")
                .is_some_and(|value| {
                    !value
                        .as_f64()
                        .is_some_and(|n| n.is_finite() && (0.0..=100.0).contains(&n))
                })
            || settings
                .get("codex_forecast_deferral")
                .is_some_and(|value| !value.is_boolean())
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(settings)
    }

    /// Forecasts are advisory; only explicitly opted-in background work
    /// can defer before the measured reserve threshold is reached.
    pub(crate) fn codex_background_policy_reason(&self, model: &str) -> Option<&'static str> {
        if crate::prov::parse(model).0 != "codex" {
            return None;
        }
        let Ok(settings) = self.codex_background_settings() else {
            return Some("policy_unavailable");
        };
        let reason = {
            let usage = self.codex_usage.lock().unwrap_or_else(|e| e.into_inner());
            crate::codex_usage::background_reason(&usage, now(), &settings)
        };
        reason.or_else(|| match self.db.codex_background_pending() {
            Ok(true) => Some("durable_slot_occupied"),
            Ok(false) => None,
            Err(_) => Some("durable_slot_unavailable"),
        })
    }

    fn codex_background_reason(&self, model: &str) -> Option<&'static str> {
        match self.codex_background_policy_reason(model) {
            Some("measured_reserve") => {
                Some("Codex quota reserved for fixes and independent reviews")
            }
            Some("forecast_risk") => {
                Some("Codex estimated weekly exhaustion; background work deferred")
            }
            Some("policy_unavailable") => {
                Some("Codex background quota policy unavailable; waiting for recovery")
            }
            Some("durable_slot_occupied") => {
                Some("Codex durable background slot occupied; waiting for receipt reconciliation")
            }
            Some("durable_slot_unavailable") => {
                Some("Codex durable background slot unavailable; waiting for database recovery")
            }
            _ => None,
        }
    }

    /// Observe the single background permit without acquiring or reserving it.
    pub fn codex_background_occupied(&self) -> bool {
        self.codex_background.available_permits() == 0
    }

    pub fn codex_low_priority_blocked(&self, model: &str) -> bool {
        self.codex_background_reason(model).is_some()
    }

    /// Bound concurrent low-priority calls without pretending to predict tokens.
    /// Foreground fixes and independent reviews never acquire this permit.
    pub fn reserve_codex_background(
        &self,
        model: &str,
        low_priority: bool,
    ) -> R<Option<tokio::sync::SemaphorePermit<'_>>> {
        if !low_priority || crate::prov::parse(model).0 != "codex" {
            return Ok(None);
        }
        let permit = self.codex_background.try_acquire().map_err(|_| {
            X::Lim("Codex background slot occupied; capacity reserved for priority work".into())
        })?;
        if let Some(reason) = self.codex_background_reason(model) {
            return Err(X::Lim(reason.into()));
        }
        Ok(Some(permit))
    }

    pub fn hunter_quota_blocked(self: &Arc<Self>) -> bool {
        if crate::routing::enabled(self) {
            return false;
        }
        let preferred = self.md("hunter");
        if !self.codex_low_priority_blocked(&preferred) {
            return false;
        }
        // Admission must agree with the opted-in call-level route selection.
        // The actual call still rechecks quota and provider availability.
        !matches!(
            crate::routing::adaptive_support(self, "hunter", &preferred),
            Ok(Some(_))
        )
    }

    pub fn net(&self, k: &str) -> bool {
        *self.lv.lock().unwrap().o.net.get(k).unwrap_or(&true)
    }

    pub fn note(self: &Arc<Self>, ti: &str, m: &str, p: u8) {
        let a = self.clone();
        let (ti, m) = (ti.to_string(), m.to_string());
        tokio::spawn(async move { crate::ntf::send(&a, &ti, &m, p).await });
    }
}

fn drop_<T>(_: T) {}

pub fn off_hours(w: &Value) -> Option<String> {
    if w["on"].as_bool() != Some(true) {
        return None;
    }
    let m = |s: &str| -> Option<u32> {
        let (h, mi) = s.split_once(':')?;
        Some(h.parse::<u32>().ok()? * 60 + mi.parse::<u32>().ok()?)
    };
    let (f, t) = (m(w["from"].as_str()?)?, m(w["to"].as_str()?)?);
    if f == t {
        return None;
    }
    let n = jiff::ZonedDateTime::now();
    let x = n.hour() as u32 * 60 + n.minute() as u32;
    let inside = if f < t {
        x >= f && x < t
    } else {
        x >= f || x < t
    };
    if inside {
        None
    } else {
        w["from"].as_str().map(String::from)
    }
}

pub fn fast() -> bool {
    std::env::var("APOLLO_OFFICE_FAST")
        .map(|v| v == "1")
        .unwrap_or(false)
}

pub async fn sl(ms: u64) {
    let ms = if fast() { (ms / 100).max(300) } else { ms };
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
}

#[cfg(test)]
mod provider_limit_tests {
    use super::*;

    #[test]
    fn invalid_persisted_control_settings_fail_closed_at_startup() {
        let db = Db::mem();
        db.0.lock()
            .unwrap()
            .execute_batch(
                "insert into kv(k,v) values('hold','{\"fixer\":\"true\"}'),('man','\"paused\"');",
            )
            .unwrap();
        let a = App::new(db, std::env::temp_dir(), 1, "x".into());
        assert!(WS.iter().all(|worker| a.hold(worker)));
        assert!(a.lv.lock().unwrap().o.man);

        let unreadable_db = Db::mem();
        unreadable_db
            .0
            .lock()
            .unwrap()
            .execute_batch("drop table kv")
            .unwrap();
        let unreadable = App::new(unreadable_db, std::env::temp_dir(), 1, "x".into());
        assert!(WS.iter().all(|worker| unreadable.hold(worker)));
        assert!(unreadable.lv.lock().unwrap().o.man);
    }

    #[test]
    fn claude_limit_does_not_pause_other_free_first_routes_or_remove_owner_limits() {
        let db = Db::mem();
        db.ks("set", &json!({"free_first":true,"tokday":0}));
        let a = App::new(db, std::env::temp_dir(), 1, "x".into());
        a.rl(&json!({"status":"rejected","resetsAt":now()/1000+3600}));
        assert!(a.lv.lock().unwrap().o.pause.is_empty());
        assert!(a.provider_limit("cc:sonnet").is_some());
        assert!(a.provider_limit("codex:").is_none());
        assert!(a.provider_limit("opencode:opencode/beam-free").is_none());
        assert!(!a.hold("fixer"));
        a.lv.lock().unwrap().o.man = true;
        assert!(a.hold("fixer"));
        a.lv.lock().unwrap().o.man = false;
        a.db.ks("set", &json!({"free_first":true,"tokday":1}));
        a.tok("fixture", 1, 0);
        a.tick();
        assert!(a.lv.lock().unwrap().o.pause.contains("daily token limit"));
        a.db.ks("set", &json!({"free_first":false,"tokday":0}));
        a.tick();
        assert!(a.lv.lock().unwrap().o.pause.contains("Claude usage limit"));
    }

    #[test]
    fn mixed_models_keep_non_claude_routes_available_without_enabling_fallback() {
        let db = Db::mem();
        db.ks(
            "set",
            &json!({"free_first":false,"md":{"fixer":"codex:","hunter":"codex:"}}),
        );
        let a = App::new(db, std::env::temp_dir(), 1, "x".into());
        a.rl(&json!({"status":"rejected","resetsAt":now()/1000+3600}));
        assert!(a.lv.lock().unwrap().o.pause.is_empty());
        assert!(a.provider_limit("cc:sonnet").is_some());
        assert!(a.provider_limit("claude-haiku-5-5").is_some());
        assert!(a.provider_limit("codex:").is_none());
        assert_eq!(a.md("fixer"), "codex:");
        a.lv.lock().unwrap().o.man = true;
        assert!(a.hold("fixer"));
    }

    #[test]
    fn structurally_invalid_settings_are_unavailable_not_defaults() {
        let a = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        assert!(a.set().is_object());
        assert!(!a.settings_unavailable());
        a.db.ks("set", &json!({"md":{"fixer":"codex:"}}));
        assert_eq!(a.set()["md"]["fixer"], "codex:");
        for corrupt in [json!(["md"]), json!("text"), json!(7)] {
            a.db.ks("set", &corrupt);
            assert_eq!(a.set()["md"]["fixer"], "codex:");
            assert!(a.settings_unavailable());
        }
        a.db.run(
            "update kv set v='{\"md\":{\"fixer\":\"x:\"},\"md\":{}}' where k='set'",
            vec![],
        );
        assert_eq!(a.set()["md"]["fixer"], "codex:");
        assert!(a.settings_unavailable());
        // Invalid inner fields keep the last good settings (working hours
        // included) and pause, instead of silently dropping them.
        a.db.ks(
            "set",
            &json!({"md":{"fixer":"codex:"},"wh":{"on":true,"from":"08:00","to":"18:00"}}),
        );
        assert_eq!(a.set()["wh"]["on"], true);
        for corrupt in [
            json!({"wh":{"on":"true","from":"08:00","to":"18:00"}}),
            json!({"wh":{"on":true,"from":"25:00","to":"18:00"}}),
            json!({"wh":{"on":true,"from":"8:00","to":"18:60"}}),
            json!({"wh":[]}),
            json!({"updates":"yes"}),
            json!({"md":{"fixer":7}}),
            json!({"hunters":-1}),
            json!({"codex_hunt_reserve_percent":101}),
        ] {
            a.db.ks("set", &corrupt);
            assert_eq!(a.set()["wh"]["on"], true, "{corrupt}");
            assert!(a.settings_unavailable(), "{corrupt}");
        }
        a.db.ks("set", &json!({"md":{"fixer":"cc:sonnet"}}));
        assert_eq!(a.set()["md"]["fixer"], "cc:sonnet");
        assert!(!a.settings_unavailable());
    }

    #[test]
    fn unreadable_settings_keep_last_known_values_and_pause_the_office() {
        let a = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        a.db.ks(
            "set",
            &json!({"md":{"fixer":"codex:"},"wh":{"on":true,"from":"00:00","to":"23:59"}}),
        );
        assert_eq!(a.set()["md"]["fixer"], "codex:");
        assert!(!a.settings_unavailable());
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table kv rename to unavailable_kv")
            .unwrap();
        let during = a.set();
        assert_eq!(
            during["md"]["fixer"], "codex:",
            "no silent fallback to defaults"
        );
        assert_eq!(during["wh"]["on"], true, "working hours preserved");
        assert!(a.settings_unavailable());
        a.tick();
        assert!(a
            .lv
            .lock()
            .unwrap()
            .o
            .pause
            .contains("settings unavailable"));
        assert!(a.hold("fixer"));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table unavailable_kv rename to kv")
            .unwrap();
        a.db.ks("set", &json!({"md":{"fixer":"codex:"}}));
        a.tick();
        assert!(!a.settings_unavailable());
        assert!(!a
            .lv
            .lock()
            .unwrap()
            .o
            .pause
            .contains("settings unavailable"));
    }

    #[test]
    fn unreadable_settings_without_a_previous_read_still_pause() {
        let a = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table kv rename to unavailable_kv")
            .unwrap();
        assert_eq!(a.set()["md"], dset()["md"]);
        a.tick();
        assert!(a
            .lv
            .lock()
            .unwrap()
            .o
            .pause
            .contains("settings unavailable"));
    }

    #[test]
    fn unknown_paid_cost_pauses_configured_global_budget() {
        let a = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        a.db.ks("set", &json!({"budday": 1.0}));
        a.db.run(
            "insert into cost(day,repo,sub,usd) values(?,'o/r',0,null)",
            crate::pa![crate::db::day()],
        );

        a.tick();

        assert!(a.hold("fixer"));
        assert!(a.lv.lock().unwrap().o.pause.contains("ledger unavailable"));
    }

    #[test]
    fn malformed_daily_token_limit_pauses_until_configuration_is_repaired() {
        let db = Db::mem();
        db.ks("set", &json!({"tokday": "1", "budday": 0}));
        let a = App::new(db, std::env::temp_dir(), 1, "x".into());

        a.tick();

        assert!(a.hold("fixer"));
        assert!(a
            .lv
            .lock()
            .unwrap()
            .o
            .pause
            .contains("budget configuration invalid"));

        a.db.ks("set", &json!({"tokday": 1, "budday": 0}));
        a.tok("fixture", 1, 0);
        a.tick();
        assert!(a
            .lv
            .lock()
            .unwrap()
            .o
            .pause
            .contains("daily token limit reached"));

        a.db.ks("set", &json!({"tokday": 0, "budday": 0}));
        a.tick();
        assert!(a.lv.lock().unwrap().o.pause.is_empty());
    }
}

#[cfg(test)]
mod quota_reservation_tests {
    use super::*;
    fn state(a: &App, at: i64, id: &str) -> Value {
        a.provider_status(at)
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap()
            .clone()
    }

    #[test]
    fn provider_status_reports_breaker_state_and_recovery_time() {
        use crate::db::ProviderAdmission;
        let (root, cleanup) = crate::test_support::protected_directory();
        let a = App::new(Db::mem(), root.clone(), 1, "x".into());
        let at = now();
        assert_eq!(state(&a, at, "codex")["state"], "ready");
        a.record_provider_failure("codex", "quota", at).unwrap();
        assert!(std::fs::read_dir(provider_hold_dir(&root))
            .unwrap()
            .next()
            .is_none());
        let cooling = state(&a, at + 1, "codex");
        assert_eq!(cooling["state"], "cooldown");
        assert_eq!(cooling["kind"], "quota");
        let until = cooling["until"].as_i64().unwrap();
        assert!(until > at);
        assert_eq!(state(&a, at + 1, "cc")["state"], "ready");
        assert_eq!(state(&a, until + 1, "codex")["state"], "probe_due");
        let Ok(ProviderAdmission::Probe(ticket)) = a.admit_provider("codex", until + 1, 60_000)
        else {
            panic!("expected a recovery probe");
        };
        assert_eq!(state(&a, until + 2, "codex")["state"], "probe");
        a.db.finish_provider_probe("codex", &ticket, until + 3, true)
            .unwrap();
        assert_eq!(state(&a, until + 4, "codex")["state"], "ready");
        a.db.ks("provider:cooldown:codex", &json!({"kind":"bogus"}));
        assert_eq!(state(&a, until + 5, "codex")["state"], "unavailable");
        std::mem::drop(a);
        cleanup.cleanup().unwrap();
        assert!(!root.try_exists().unwrap());
    }

    #[test]
    fn failed_provider_persistence_blocks_only_that_provider_until_repaired() {
        use crate::db::ProviderAdmission;
        let dd = std::env::temp_dir().join(format!(
            "apollo-provider-hold-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        std::fs::create_dir_all(&dd).unwrap();
        let a = App::new(Db::mem(), dd.clone(), 1, "x".into());
        let at = now();
        a.db.run(
            "create trigger cooldown_fault before insert on kv when new.k='provider:cooldown:codex' begin select raise(ignore); end;",
            vec![],
        );
        assert!(a.record_provider_failure("codex", "network", at).is_err());
        // A restart before SQLite recovers keeps the hold for that provider
        // only; the authorized alternative stays eligible.
        let restarted = App::new(Db::mem(), dd.clone(), 1, "x".into());
        assert!(matches!(
            restarted.admit_provider("codex", at + 1, 1000).unwrap(),
            ProviderAdmission::Blocked
        ));
        assert!(matches!(
            restarted.admit_provider("cc", at + 1, 1000).unwrap(),
            ProviderAdmission::Ready
        ));
        std::mem::drop(restarted);
        assert!(a.db.kg("provider:cooldown:codex").is_null());
        assert!(a
            .provider_limit("codex:")
            .unwrap()
            .contains("storage repair pending"));
        assert!(a.provider_limit("cc:sonnet").is_none());
        assert!(matches!(
            a.admit_provider("codex", at + 1, 1000).unwrap(),
            ProviderAdmission::Blocked
        ));
        assert!(matches!(
            a.admit_provider("cc", at + 1, 1000).unwrap(),
            ProviderAdmission::Ready
        ));
        // A stale observation cannot replace the held failure.
        a.record_provider_failure("codex", "quota", at - 1).unwrap();
        assert_eq!(
            a.pending_provider_failures.lock().unwrap()["codex"].0,
            "network"
        );
        a.db.run("drop trigger cooldown_fault", vec![]);
        assert!(a.provider_limit("codex:").is_some());
        let stored = a.db.kg("provider:cooldown:codex");
        assert_eq!(stored["kind"], "network");
        assert!(stored["until"].as_i64().unwrap() >= at + 30_000);
        assert!(a.pending_provider_failures.lock().unwrap().is_empty());
        assert!(!provider_hold_path(&dd, "codex").exists());
        assert!(App::new(Db::mem(), dd.clone(), 1, "x".into())
            .pending_provider_failures
            .lock()
            .unwrap()
            .is_empty());
        assert!(matches!(
            a.admit_provider("codex", at + 1, 1000).unwrap(),
            ProviderAdmission::Blocked
        ));
        let ready = stored["until"].as_i64().unwrap();
        let ProviderAdmission::Probe(ticket) = a.admit_provider("codex", ready, 1000).unwrap()
        else {
            panic!("expected recovery probe");
        };
        assert!(a
            .db
            .finish_provider_probe("codex", &ticket, ready + 1, true)
            .unwrap());
        assert!(a.provider_limit("codex:").is_none());
        // A corrupt hold file still blocks the provider (fail closed).
        std::fs::write(provider_hold_path(&dd, "codex"), "not json").unwrap();
        let corrupt = App::new(Db::mem(), dd.clone(), 1, "x".into());
        assert!(matches!(
            corrupt.admit_provider("codex", now(), 1000).unwrap(),
            ProviderAdmission::Blocked
        ));
        std::fs::remove_dir_all(&dd).unwrap();
    }

    #[test]
    fn hold_file_is_reconciled_with_sqlite_and_unreadable_holds_block() {
        use crate::db::ProviderAdmission;
        let dd = std::env::temp_dir().join(format!(
            "apollo-provider-hold-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        std::fs::create_dir_all(&dd).unwrap();
        let a = App::new(Db::mem(), dd.clone(), 1, "x".into());
        let at = now();
        a.db.run(
            "create trigger cooldown_fault before insert on kv when new.k='provider:cooldown:codex' begin select raise(ignore); end;",
            vec![],
        );
        assert!(a.record_provider_failure("codex", "network", at).is_err());
        assert!(provider_hold_path(&dd, "codex").exists());
        // A later in-flight call persists successfully: memory, SQLite and
        // disk must agree, so no stale hold returns after a restart.
        a.db.run("drop trigger cooldown_fault", vec![]);
        a.record_provider_failure("codex", "quota", at + 1).unwrap();
        assert!(!provider_hold_path(&dd, "codex").exists());
        assert!(a.pending_provider_failures.lock().unwrap().is_empty());
        assert!(App::new(Db::mem(), dd.clone(), 1, "x".into())
            .pending_provider_failures
            .lock()
            .unwrap()
            .is_empty());
        // A write interrupted before the rename leaves only `.part`.
        std::fs::write(
            provider_hold_path(&dd, "codex").with_extension("part"),
            r#"{"kind":"quota","at":1}"#,
        )
        .unwrap();
        let interrupted = App::new(Db::mem(), dd.clone(), 1, "x".into());
        assert_eq!(
            interrupted.pending_provider_failures.lock().unwrap()["codex"].0,
            "quota"
        );
        clear_provider_hold(&dd, "codex");
        assert!(!provider_hold_path(&dd, "codex")
            .with_extension("part")
            .exists());
        // A hold that exists but cannot be read still blocks that provider.
        std::fs::create_dir_all(provider_hold_path(&dd, "codex")).unwrap();
        let unreadable = App::new(Db::mem(), dd.clone(), 1, "x".into());
        assert!(matches!(
            unreadable.admit_provider("codex", now(), 1000).unwrap(),
            ProviderAdmission::Blocked
        ));
        assert!(matches!(
            unreadable.admit_provider("cc", now(), 1000).unwrap(),
            ProviderAdmission::Ready
        ));
        std::fs::remove_dir_all(&dd).unwrap();
    }

    #[test]
    fn hold_survives_abrupt_interruption_of_the_real_writer() {
        use crate::db::ProviderAdmission;
        // Child mode: run the production failure path against a failing
        // SQLite write; the injected abort kills this process mid-write.
        if let Ok(dir) = std::env::var("APOLLO_TEST_HOLD_DIR") {
            let a = App::new(Db::mem(), PathBuf::from(dir), 1, "x".into());
            a.db.run(
                "create trigger cooldown_fault before insert on kv when new.k='provider:cooldown:codex' begin select raise(ignore); end;",
                vec![],
            );
            let _ = a.record_provider_failure("codex", "quota", now());
            return;
        }
        let exe = std::env::current_exe().unwrap();
        for point in [
            "observed",
            "created",
            "written",
            "synced",
            "renamed",
            "sqlite_failed",
        ] {
            let dd = std::env::temp_dir().join(format!(
                "apollo-hold-abort-{point}-{}",
                hex::encode(rand::random::<[u8; 8]>())
            ));
            std::fs::create_dir_all(&dd).unwrap();
            let status = std::process::Command::new(&exe)
                .args([
                    "app::quota_reservation_tests::hold_survives_abrupt_interruption_of_the_real_writer",
                    "--exact",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("APOLLO_TEST_HOLD_DIR", &dd)
                .env("APOLLO_TEST_HOLD_ABORT", point)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(!status.success(), "{point}: child must have aborted");
            let restarted = App::new(Db::mem(), dd.clone(), 1, "x".into());
            if point == "observed" {
                // Delimited guarantee: before `.part` exists nothing durable
                // records the failure, so the provider is admissible again.
                assert!(matches!(
                    restarted.admit_provider("codex", now(), 1000).unwrap(),
                    ProviderAdmission::Ready
                ));
                assert!(!provider_hold_path(&dd, "codex")
                    .with_extension("part")
                    .exists());
                std::fs::remove_dir_all(&dd).unwrap();
                continue;
            }
            // Restart: from `.part` creation on, codex stays held and the
            // authorized alternative stays eligible. `sqlite_failed` aborts
            // after the SQLite write was really attempted and rejected.
            assert!(
                matches!(
                    restarted.admit_provider("codex", now(), 1000).unwrap(),
                    ProviderAdmission::Blocked
                ),
                "{point}"
            );
            assert!(matches!(
                restarted.admit_provider("cc", now(), 1000).unwrap(),
                ProviderAdmission::Ready
            ));
            // Once SQLite works, the hold reconciles into a durable cooldown
            // and both hold files are retired.
            assert!(restarted.provider_limit("codex:").is_some());
            assert!(restarted
                .db
                .provider_cooldown("codex", now())
                .unwrap()
                .is_some());
            assert!(!provider_hold_path(&dd, "codex").exists(), "{point}");
            assert!(
                !provider_hold_path(&dd, "codex")
                    .with_extension("part")
                    .exists(),
                "{point}"
            );
            std::fs::remove_dir_all(&dd).unwrap();
        }
    }

    #[test]
    fn opt_in_forecast_defers_only_codex_background_and_recovers() {
        let a = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        let t = now();
        *a.codex_usage.lock().unwrap() = json!({
            "status":"ok","updated_at":t,
            "weekly":{"remaining":60.0,"resets_at":t/1000+86400},
            "weekly_forecast":{"status":"at_risk","estimated":true,
                "method":"recent_24h","observed_hours":4.0,
                "projected_exhaust_at":t/1000+7200}
        });
        assert!(!a.codex_low_priority_blocked("codex:"));
        a.db.ks("set", &json!({"codex_forecast_deferral":true}));
        assert!(a.codex_low_priority_blocked("codex:"));
        assert!(!a.codex_low_priority_blocked("cc:sonnet"));
        assert!(a.provider_limit("codex:").is_none());
        assert!(a.reserve_codex_background("codex:", true).is_err());
        assert!(a
            .reserve_codex_background("codex:", false)
            .unwrap()
            .is_none());
        assert!(a
            .reserve_codex_background("cc:sonnet", true)
            .unwrap()
            .is_none());
        a.codex_usage.lock().unwrap()["weekly_forecast"]["status"] = json!("on_track");
        assert!(a
            .reserve_codex_background("codex:", true)
            .unwrap()
            .is_some());
        a.codex_usage.lock().unwrap()["weekly_forecast"]["status"] = json!("at_risk");
        a.codex_usage.lock().unwrap()["status"] = json!("stale");
        assert!(!a.codex_low_priority_blocked("codex:"));
    }

    #[test]
    fn concurrent_codex_background_reservation_preserves_priority_and_recovers() {
        let a = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        let t = now();
        *a.codex_usage.lock().unwrap() = json!({
            "status":"ok","updated_at":t,
            "five_hour":{"remaining":60,"resets_at":t/1000+3600},
            "weekly":{"remaining":70,"resets_at":t/1000+86400}
        });
        let start = std::sync::Barrier::new(3);
        let acquired = std::sync::Barrier::new(3);
        let release = std::sync::Barrier::new(3);
        let winners = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    start.wait();
                    let permit = a.reserve_codex_background("codex:", true);
                    if matches!(&permit, Ok(Some(_))) {
                        winners.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    acquired.wait();
                    release.wait();
                    std::mem::drop(permit);
                });
            }
            start.wait();
            acquired.wait();
            // Always release the workers before asserting to avoid a deadlock
            // in the test itself if the observed invariant is broken.
            let occupied = a.codex_background_occupied();
            let priority = matches!(a.reserve_codex_background("codex:", false), Ok(None));
            let other = matches!(a.reserve_codex_background("cc:sonnet", true), Ok(None));
            let third = a.reserve_codex_background("codex:", true).is_err();
            release.wait();
            assert!(occupied && priority && other && third);
        });
        assert_eq!(winners.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!a.codex_background_occupied());

        a.db.ks("set", &json!({"codex_hunt_reserve_percent":65}));
        assert!(a.reserve_codex_background("codex:", true).is_err());
        assert!(!a.codex_background_occupied());
        a.db.ks("set", &json!({"codex_hunt_reserve_percent":10}));
        assert!(a
            .reserve_codex_background("codex:", true)
            .unwrap()
            .is_some());
        a.codex_usage.lock().unwrap()["status"] = json!("stale");
        assert!(a
            .reserve_codex_background("codex:", true)
            .unwrap()
            .is_some());
        assert!(!a.codex_background_occupied());
    }

    #[test]
    fn unreadable_codex_reserve_policy_cannot_release_background_capacity() {
        let a = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        let t = now();
        *a.codex_usage.lock().unwrap() = json!({
            "status":"ok","updated_at":t,
            "five_hour":{"remaining":60,"resets_at":t/1000+3600}
        });
        // Legacy absence permits the usual default, not an invented reserve.
        assert!(a
            .reserve_codex_background("codex:", true)
            .unwrap()
            .is_some());
        a.db.try_ks("set", &json!({"codex_hunt_reserve_percent":80}))
            .unwrap();
        assert_eq!(
            a.codex_background_policy_reason("codex:"),
            Some("measured_reserve")
        );
        for malformed in [
            json!(null),
            json!([]),
            json!({"codex_hunt_reserve_percent":"80"}),
            json!({"codex_hunt_reserve_percent":-1}),
            json!({"codex_hunt_reserve_percent":101}),
            json!({"codex_forecast_deferral":"true"}),
        ] {
            a.db.try_ks("set", &malformed).unwrap();
            assert_eq!(
                a.codex_background_policy_reason("codex:"),
                Some("policy_unavailable")
            );
            assert!(a.reserve_codex_background("codex:", true).is_err());
            assert!(!a.codex_background_occupied());
            assert!(a
                .reserve_codex_background("codex:", false)
                .unwrap()
                .is_none());
            assert!(a
                .reserve_codex_background("cc:sonnet", true)
                .unwrap()
                .is_none());
        }
        a.db.run("update kv set v='{' where k='set'", crate::pa![]);
        assert!(a.reserve_codex_background("codex:", true).is_err());
        assert!(!a.codex_background_occupied());
        a.db.run("alter table kv rename to unavailable_kv", crate::pa![]);
        assert_eq!(
            a.codex_background_policy_reason("codex:"),
            Some("policy_unavailable")
        );
        assert!(a.reserve_codex_background("codex:", true).is_err());
        assert!(!a.codex_background_occupied());
        a.db.run("alter table unavailable_kv rename to kv", crate::pa![]);
        a.db.run("delete from kv where k='set'", crate::pa![]);
        a.db.try_ks("set", &json!({"codex_hunt_reserve_percent":10}))
            .unwrap();
        assert!(a
            .reserve_codex_background("codex:", true)
            .unwrap()
            .is_some());
        assert!(!a.codex_background_occupied());
    }

    #[test]
    fn duplicate_codex_reserve_settings_cannot_release_background_capacity() {
        let a = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        let t = now();
        *a.codex_usage.lock().unwrap() = json!({
            "status":"ok","updated_at":t,
            "five_hour":{"remaining":60,"resets_at":t/1000+3600}
        });
        a.db.try_ks("set", &json!({"codex_hunt_reserve_percent":10}))
            .unwrap();
        assert!(a
            .reserve_codex_background("codex:", true)
            .unwrap()
            .is_some());
        for raw in [
            r#"{"codex_hunt_reserve_percent":80,"codex_hunt_reserve_percent":10}"#,
            r#"{"codex_hunt_reserve_percent":10,"codex_hunt_reserve_percent":80}"#,
            r#"{"codex_forecast_deferral":true,"codex_forecast_deferral":false}"#,
            r#"{"codex_hunt_reserve_percent":80,"\u0063odex_hunt_reserve_percent":10}"#,
        ] {
            a.db.run(
                "update kv set v=? where k='set'",
                crate::pa![raw.to_string()],
            );
            assert_eq!(
                a.codex_background_policy_reason("codex:"),
                Some("policy_unavailable")
            );
            assert!(a.reserve_codex_background("codex:", true).is_err());
            assert!(!a.codex_background_occupied());
            assert!(a
                .reserve_codex_background("codex:", false)
                .unwrap()
                .is_none());
        }
        a.db.try_ks("set", &json!({"codex_hunt_reserve_percent":10}))
            .unwrap();
        assert!(a
            .reserve_codex_background("codex:", true)
            .unwrap()
            .is_some());
        assert!(!a.codex_background_occupied());
    }

    #[test]
    fn durable_codex_slot_is_visible_to_admission_and_releases_after_settlement() {
        let a = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        a.db.ks("set", &json!({"tokday":0,"budday":0}));
        let receipt = a
            .db
            .reserve_provider_usage(None, String::new(), "hunter".into(), "codex:".into(), true)
            .unwrap();
        assert_eq!(
            a.codex_background_policy_reason("codex:"),
            Some("durable_slot_occupied")
        );
        assert!(a.reserve_codex_background("codex:", true).is_err());
        assert!(!a.codex_background_occupied());
        assert!(a
            .reserve_codex_background("codex:", false)
            .unwrap()
            .is_none());
        assert!(a
            .reserve_codex_background("cc:sonnet", true)
            .unwrap()
            .is_none());
        a.db.finish_provider_usage(&receipt, [0; 4], None, true)
            .unwrap();
        assert!(a
            .reserve_codex_background("codex:", true)
            .unwrap()
            .is_some());
        a.db.run("alter table cost rename to unavailable_cost", crate::pa![]);
        assert_eq!(
            a.codex_background_policy_reason("codex:"),
            Some("durable_slot_unavailable")
        );
        assert!(a.reserve_codex_background("codex:", true).is_err());
        assert!(!a.codex_background_occupied());
        a.db.run("alter table unavailable_cost rename to cost", crate::pa![]);
        assert!(a
            .reserve_codex_background("codex:", true)
            .unwrap()
            .is_some());
    }

    #[test]
    fn codex_background_slot_preserves_foreground_and_other_providers() {
        let a = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        let t = now();
        *a.codex_usage.lock().unwrap() = json!({"status":"ok","updated_at":t,"five_hour":{"remaining":80,"resets_at":t/1000+3600}});
        let permit = a.reserve_codex_background("codex:", true).unwrap();
        assert!(permit.is_some());
        assert!(a.reserve_codex_background("codex:", true).is_err());
        assert!(a
            .reserve_codex_background("codex:", false)
            .unwrap()
            .is_none());
        assert!(a
            .reserve_codex_background("cc:sonnet", true)
            .unwrap()
            .is_none());
        std::mem::drop(permit);
        a.codex_usage.lock().unwrap()["five_hour"]["remaining"] = json!(10);
        assert!(a.reserve_codex_background("codex:", true).is_err());
        a.codex_usage.lock().unwrap()["five_hour"]["remaining"] = json!(80);
        assert!(a
            .reserve_codex_background("codex:", true)
            .unwrap()
            .is_some());
    }

    #[test]
    fn hunter_admission_respects_explicit_support_fallback() {
        let a = Arc::new(App::new(Db::mem(), std::env::temp_dir(), 1, "x".into()));
        let t = now();
        *a.codex_usage.lock().unwrap() = json!({"status":"ok","updated_at":t,"five_hour":{"remaining":10,"resets_at":t/1000+3600}});
        a.db.ks(
            "set",
            &json!({"md":{"hunter":"codex:","fixer":"cc:sonnet"}}),
        );
        assert!(a.hunter_quota_blocked());
        a.db.ks(
            "set",
            &json!({"adaptive_support_routing":true,"md":{"hunter":"codex:","fixer":"cc:sonnet"}}),
        );
        assert!(!a.hunter_quota_blocked());
        a.db.provider_failure("cc", "network", t).unwrap();
        assert!(a.hunter_quota_blocked());
        a.db.ks("set",&json!({"adaptive_support_routing":true,"md":{"hunter":"codex:","fixer":"ollama:local","reviewer":"cc:sonnet"}}));
        assert!(a.hunter_quota_blocked());
    }

    #[test]
    fn codex_reserve_and_exhaustion_distinguish_priority_and_staleness() {
        let a = App::new(Db::mem(), std::env::temp_dir(), 1, "x".into());
        let t = now();
        *a.codex_usage.lock().unwrap() = json!({"status":"ok","updated_at":t,"five_hour":{"remaining":10,"resets_at":t/1000+3600}});
        assert!(a.codex_low_priority_blocked("codex:"));
        assert!(!a.codex_low_priority_blocked("cc:sonnet"));
        assert!(a.provider_limit("codex:").is_none());
        a.codex_usage.lock().unwrap()["five_hour"]["remaining"] = json!(0);
        assert!(a.provider_limit("codex:").is_some());
        a.codex_usage.lock().unwrap()["status"] = json!("stale");
        assert!(a.provider_limit("codex:").is_none());
        assert!(!a.codex_low_priority_blocked("codex:"));
        a.db.provider_failure("cc", "network", t).unwrap();
        assert!(a.provider_limit("cc:sonnet").is_some());
        assert!(a.provider_limit("codex:").is_none());
    }
}
