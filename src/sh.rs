use crate::app::{App, Ax};
use crate::pa;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

pub(crate) mod bundle;
mod helper;
pub(crate) use helper::{protected_executable, HostTool};
pub(crate) mod private;
mod provider_stream;
mod watchdog;

#[cfg(all(test, any(windows, target_os = "linux")))]
#[path = "../tests/fixtures/private-helper.rs"]
mod executable_fixture;

#[cfg(all(test, windows))]
pub(crate) fn paired_docker_client() -> (String, Vec<String>) {
    private::command(&[]).expect("trusted local Docker client for paired testing")
}

#[derive(Debug, Clone, Default)]
pub struct Out {
    pub c: i32,
    pub o: String,
    pub e: String,
}

impl Out {
    pub fn all(&self) -> String {
        format!("{}{}", self.o, self.e)
    }
}

const MAXO: usize = 400_000;
// Debian source builds include the CPython test suite; measured full builds
// can exceed one hour while remaining active and CPU-bound.
const WORKER_CONFIGURE_TIMEOUT_SECONDS: u64 = 2 * 60 * 60;
// GitHub observations must be complete, but an unbounded response must not
// exhaust the daemon before JSON or inventory validation can reject it.
pub(crate) const MAX_GH_STDOUT: usize = 32 * 1024 * 1024;

pub fn which(n: &str) -> Option<PathBuf> {
    let ex: Vec<String> = if cfg!(windows) {
        vec![".exe".into(), ".cmd".into(), ".bat".into(), "".into()]
    } else {
        vec!["".into()]
    };
    let mut ps: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(h) = dirs::home_dir() {
        ps.push(h.join(".local/bin"));
        ps.push(h.join(".claude/local"));
    }
    if !cfg!(windows) {
        ps.push("/opt/homebrew/bin".into());
        ps.push("/usr/local/bin".into());
    }
    for d in ps {
        for e in &ex {
            let f = d.join(format!("{n}{e}"));
            if f.is_file() {
                return Some(f);
            }
        }
    }
    None
}

pub fn tool(n: &str) -> String {
    let k = format!("APOLLO_OFFICE_{}", n.to_uppercase());
    if let Ok(v) = std::env::var(&k) {
        if !v.is_empty() {
            return v;
        }
    }
    which(n)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| n.to_string())
}

pub fn bash() -> String {
    if let Ok(v) = std::env::var("APOLLO_OFFICE_BASH") {
        return v;
    }
    #[cfg(windows)]
    if let Some(path) = helper::git_bash(which("git").as_deref(), Path::is_file) {
        return path.display().to_string();
    }
    "bash".into()
}

pub fn cmd(p: &str, a: &[String]) -> tokio::process::Command {
    // Invoke batch files directly too. Rust's Windows Command implementation
    // escapes batch arguments; manually calling cmd /C bypasses that handling.
    let mut c = tokio::process::Command::new(p);
    c.args(a);
    #[cfg(windows)]
    {
        c.creation_flags(0x08000000);
    }
    #[cfg(unix)]
    {
        c.process_group(0);
    }
    c
}

pub fn kill(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
        libc::kill(pid as i32, libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        let _ = isolated_command("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub struct Rq<'a> {
    pub i: Option<String>,
    pub t: u64,
    pub env: Vec<(String, String)>,
    pub rm: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub ln: Option<&'a (dyn Fn(&str) + Send + Sync)>,
    pub keep: bool,
    pub private_helper: bool,
    pub provider_events: bool,
    pub strip_provider_secrets: bool,
    pub strip_worker_secrets: bool,
    /// Keep stdin open after the input until the command ends, so that a
    /// remote watchdog sees EOF only when the transport is lost.
    pub hold_stdin: bool,
}

impl<'a> Default for Rq<'a> {
    fn default() -> Self {
        Rq {
            i: None,
            t: 120,
            env: vec![],
            rm: vec![],
            cwd: None,
            ln: None,
            keep: false,
            private_helper: false,
            provider_events: false,
            strip_provider_secrets: false,
            strip_worker_secrets: false,
            hold_stdin: false,
        }
    }
}

const SERVICE_SETTINGS: &[&str] = &[
    "APOLLO_OFFICE_PROVIDER_APPROVALS",
    "APOLLO_OFFICE_FREE_APPROVALS",
    "APOLLO_OFFICE_GOOGLE_ID",
    "APOLLO_OFFICE_GOOGLE_SECRET",
    "APOLLO_OFFICE_PRIVATE_INSTALLATION",
    "APOLLO_OFFICE_WORKER_IMAGE_ID",
    "APOLLO_OFFICE_WORKER_APPROVAL",
    "APOLLO_OFFICE_COORDINATION_TOKEN_FILE",
    "APOLLO_OFFICE_VAULT",
    "APOLLO_OFFICE_VAULT_RESET",
    "APOLLO_OFFICE_VAULT_KEY_FILE",
    "APOLLO_OFFICE_UPDATE_DIR",
    "APOLLO_OFFICE_UPDATE_URL",
    "APOLLO_OFFICE_UPDATE_PUBKEY",
    "APOLLO_OFFICE_BUILD_COMMIT",
    "APOLLO_SIGNING_KEY_FILE",
];

/// Keep only OS paths and locale for an authorized CLI. Pass the selected
/// account token explicitly afterwards. Never inherit provider routing,
/// proxy, plugin, development, Git or cloud credentials from the controller.
pub(crate) fn prepare_private_helper(
    command: &mut std::process::Command,
) -> Result<(), &'static str> {
    // Resolution may have preceded asynchronous work. Check the actual
    // command again before attaching any private settings or launching it.
    if !protected_executable(Path::new(command.get_program())) {
        return Err("Private executable unavailable");
    }
    command.env_clear();
    for key in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "SYSTEMROOT",
        "WINDIR",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    Ok(())
}

fn remove_service_settings(command: &mut std::process::Command) {
    for key in SERVICE_SETTINGS.iter().chain(crate::vpn::SETTINGS) {
        command.env_remove(key);
    }
}

/// For helper processes that need no ambient service or worker credentials.
/// The daemon itself must retain its profile across an update or restart.
pub(crate) fn isolated_command(program: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    for (name, _) in std::env::vars_os() {
        if worker_secret(&name.to_string_lossy()) {
            command.env_remove(name);
        }
    }
    remove_service_settings(&mut command);
    command
}

pub(crate) fn worker_secret(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    matches!(
        name.as_str(),
        "GH_TOKEN"
            | "CLAUDE_CODE_OAUTH_TOKEN"
            | "OPENAI_BASE_URL"
            | "ANTHROPIC_BASE_URL"
            | "GITHUB_TOKEN"
            | "GH_ENTERPRISE_TOKEN"
            | "GITHUB_ENTERPRISE_TOKEN"
            | "SSH_AUTH_SOCK"
            | "SSH_AGENT_PID"
            | "GIT_ASKPASS"
            | "SSH_ASKPASS"
            | "AWS_ACCESS_KEY_ID"
            | "AWS_SECRET_ACCESS_KEY"
            | "AWS_SESSION_TOKEN"
            | "AZURE_CLIENT_SECRET"
            | "GOOGLE_APPLICATION_CREDENTIALS"
            | "NPM_TOKEN"
            | "NODE_AUTH_TOKEN"
            | "CARGO_REGISTRY_TOKEN"
            | "DOCKER_AUTH_CONFIG"
            | "DATABASE_URL"
            | "SUPABASE_SERVICE_ROLE_KEY"
            | "GIT_SSH_COMMAND"
            | "GIT_SSH"
            | "GIT_CONFIG"
            | "GIT_CONFIG_GLOBAL"
            | "GIT_CONFIG_SYSTEM"
            | "AWS_SECURITY_TOKEN"
            | "AZURE_STORAGE_CONNECTION_STRING"
            | "GOOGLE_CREDENTIALS"
            | "CLOUDSDK_AUTH_ACCESS_TOKEN"
            | "DOCKER_CONFIG"
            | "KUBECONFIG"
    ) || SERVICE_SETTINGS.contains(&name.as_str())
        || name.starts_with("APOLLO_OFFICE_VPN_")
        || crate::vpn::SETTINGS.contains(&name.as_str())
        || name.starts_with("GIT_CONFIG_")
        || name.starts_with("CARGO_REGISTRIES_") && name.ends_with("_TOKEN")
        || name.starts_with("MIGRATION_PROVIDER_")
        || name.ends_with("_API_KEY")
        || name.ends_with("_ACCESS_TOKEN")
        || name.ends_with("_AUTH_TOKEN")
        || name.ends_with("_CLIENT_SECRET")
        || name.ends_with("_SECRET_KEY")
        || name.ends_with("_PRIVATE_KEY")
}

/// F12.2: credentials the local `ssh` client must not see. A user's
/// `SendEnv` could otherwise forward them to the worker. The agent socket is
/// kept for authenticating to the machine itself (agent forwarding stays
/// disabled by `ForwardAgent=no`).
fn ssh_client_secret_removals() -> Vec<String> {
    std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .filter(|k| {
            worker_secret(k)
                && !matches!(
                    k.to_ascii_uppercase().as_str(),
                    "SSH_AUTH_SOCK" | "SSH_AGENT_PID"
                )
        })
        .collect()
}

pub async fn run(p: &str, a: &[String], r: Rq<'_>) -> Out {
    run_with_spawn(p, a, r).await.0
}

// The boolean is set only by a successful OS spawn, never inferred from stderr.
pub(crate) async fn run_with_spawn(p: &str, a: &[String], r: Rq<'_>) -> (Out, bool) {
    run_with_spawn_priority(p, a, r, false, false).await
}

// Worker logs retain their lossy/tail semantics. Remote structured receipts
// require a complete, valid UTF-8 stream, not a reconstructed prefix.
async fn read_github_stdout(
    reader: impl tokio::io::AsyncRead + Unpin,
    limit: usize,
) -> Result<String, &'static str> {
    let mut bytes = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| "GitHub stdout read failed")?;
    if bytes.len() > limit {
        return Err("GitHub stdout exceeds safe limit");
    }
    String::from_utf8(bytes).map_err(|_| "GitHub stdout is not UTF-8")
}

const MAX_KEPT_STDOUT: usize = 32 * 1024 * 1024;
const MAX_JOB_LINE: usize = 4 * 1024 * 1024;
const OMITTED_STDOUT: &str = "[earlier stdout omitted]\n";

fn marked_tail(value: &str, marker: &str) -> String {
    if value.len() <= MAXO {
        return value.to_owned();
    }
    format!("{marker}{}", last(value, MAXO - marker.len()))
}

async fn read_log_tail(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    marker: &str,
) -> Result<String, &'static str> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0; 8192];
    loop {
        let n = reader
            .read(&mut chunk)
            .await
            .map_err(|_| "worker output read failed")?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
        if bytes.len() > MAXO * 2 {
            // Retain a possible UTF-8 sequence spanning the final boundary.
            let start = bytes.len() - MAXO - 4;
            bytes.copy_within(start.., 0);
            bytes.truncate(MAXO + 4);
        }
    }
    Ok(marked_tail(&String::from_utf8_lossy(&bytes), marker))
}

async fn read_stdout(
    reader: impl tokio::io::AsyncRead + Unpin,
    line: Option<&(dyn Fn(&str) + Send + Sync)>,
    keep: bool,
    strict: bool,
) -> Result<String, &'static str> {
    if strict {
        let text = read_github_stdout(reader, MAX_GH_STDOUT).await?;
        if let Some(callback) = line {
            for row in text.split_inclusive('\n') {
                callback(row.trim_end());
            }
        }
        return Ok(if keep { text } else { tail(&text) });
    }
    if !keep && line.is_none() {
        return read_log_tail(reader, OMITTED_STDOUT).await;
    }
    let mut reader = BufReader::new(reader);
    let mut output = String::new();
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        // Bare log consumers can stream a long line. A callback must only
        // receive a complete record, and retained output has a total budget.
        let mut limit = if line.is_some() {
            MAX_JOB_LINE
        } else {
            MAX_KEPT_STDOUT
        };
        if keep {
            limit = limit.min(MAX_KEPT_STDOUT - output.len());
        }
        let read = (&mut reader)
            .take(limit as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .await;
        match read {
            Ok(0) => break,
            Err(_) if keep && line.is_none() => break, // Legacy plain-text prefix.
            Err(_) => return Err("worker stdout read failed"),
            Ok(n) if n > limit => return Err("worker stdout exceeds safe limit"),
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&bytes);
        if keep && text.len() > MAX_KEPT_STDOUT - output.len() {
            return Err("worker stdout exceeds safe limit");
        }
        if let Some(callback) = line {
            callback(text.trim_end());
        }
        output.push_str(&text);
        if !keep && output.len() > MAXO * 2 {
            output = marked_tail(&output, OMITTED_STDOUT);
        }
    }
    Ok(if keep {
        output
    } else {
        marked_tail(&output, OMITTED_STDOUT)
    })
}

// Native Linux workers may create nested GNU timeout process groups. Killing
// only the outer group also kills the stdin watchdog, leaving those groups
// alive. Use a private session and target observed members through pidfds so a
// recycled numeric PID cannot signal an unrelated process.
#[cfg(target_os = "linux")]
fn linux_session_stat(pid: u32) -> Option<(u32, bool)> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let end = stat.iter().rposition(|byte| *byte == b')')?;
    let mut fields = std::str::from_utf8(stat.get(end + 1..)?)
        .ok()?
        .split_ascii_whitespace();
    let state = fields.next()?;
    let session = fields.nth(2)?.parse().ok()?;
    Some((session, !matches!(state, "Z" | "X" | "x")))
}

#[cfg(target_os = "linux")]
fn linux_pidfd(pid: u32) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: pidfd_open takes a numeric PID and zero flags; a successful
    // syscall returns a new descriptor owned by this function.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) };
    (fd >= 0).then(|| unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) })
}

#[cfg(target_os = "linux")]
fn linux_pidfd_signal(fd: &std::os::fd::OwnedFd, signal: i32) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: the owned descriptor remains live, siginfo is optional and
    // flags must be zero. pidfd identity survives numeric PID reuse.
    unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0u32,
        ) == 0
    }
}

#[cfg(target_os = "linux")]
fn linux_session_cleanup_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let pid = std::process::id();
        linux_session_stat(pid).is_some()
            && linux_pidfd(pid).is_some_and(|fd| linux_pidfd_signal(&fd, 0))
    })
}

#[cfg(target_os = "linux")]
fn linux_kill_worker_session(sid: u32) {
    // The guard runs before the owned Child is dropped/reaped. Do not scan
    // or signal a session whose leader identity can no longer be confirmed.
    if !linux_session_stat(sid).is_some_and(|(session, _)| session == sid) {
        eprintln!("Apollo Office: native worker session identity unavailable ({sid})");
        return;
    }
    kill(sid);
    // A nested group can survive the outer kill. Re-scan after signalling
    // to cover children created during the first inventory. Keep cancellation
    // bounded; never treat an uninterruptible process as confirmed stopped.
    for _ in 0..20 {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            break;
        };
        let mut live = false;
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if pid == sid || linux_session_stat(pid) != Some((sid, true)) {
                continue;
            }
            live = true;
            if let Some(fd) = linux_pidfd(pid) {
                if linux_session_stat(pid) == Some((sid, true)) {
                    let _ = linux_pidfd_signal(&fd, libc::SIGKILL);
                }
            }
        }
        if !live {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    eprintln!("Apollo Office: native worker session cleanup not confirmed ({sid})");
}

async fn run_with_spawn_priority(
    p: &str,
    a: &[String],
    r: Rq<'_>,
    low_priority: bool,
    strict_stdout: bool,
) -> (Out, bool) {
    run_command(p, a, r, low_priority, strict_stdout, None).await
}

async fn run_command(
    p: &str,
    a: &[String],
    r: Rq<'_>,
    low_priority: bool,
    strict_stdout: bool,
    transfer: Option<bundle::Transfer>,
) -> (Out, bool) {
    let mut c = cmd(p, a);
    #[cfg(target_os = "linux")]
    let local_session = low_priority && r.hold_stdin && linux_session_cleanup_available();
    #[cfg(target_os = "linux")]
    if local_session {
        // setsid already creates the private process group. Do not also use
        // cmd()'s process_group(0), which would make setsid fail with EPERM.
        c = tokio::process::Command::new(p);
        c.args(a);
        // SAFETY: setsid is async-signal-safe and the pre-exec closure only
        // reports its OS error, before any worker script can execute.
        unsafe {
            c.pre_exec(|| {
                if libc::setsid() < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    #[cfg(windows)]
    if low_priority {
        // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS. This applies to
        // native local workers, not to the unrelated Docker/SSH client.
        c.creation_flags(0x08000000 | 0x00004000);
    }
    #[cfg(not(windows))]
    let _ = low_priority;
    c.stdin(if r.i.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    // Worker code and subscription-only calls must not inherit provider secrets.
    if r.private_helper {
        if let Err(message) = prepare_private_helper(c.as_std_mut()) {
            return (
                Out {
                    c: -1,
                    e: message.into(),
                    ..Default::default()
                },
                false,
            );
        }
    } else if r.strip_provider_secrets {
        for (k, _) in std::env::vars_os() {
            let name = k.to_string_lossy();
            if name.ends_with("_API_KEY")
                || name.starts_with("MIGRATION_PROVIDER_")
                || name == "ANTHROPIC_AUTH_TOKEN"
            {
                c.env_remove(&k);
            }
        }
    }
    if r.strip_worker_secrets {
        for (k, _) in std::env::vars_os() {
            if worker_secret(&k.to_string_lossy()) {
                c.env_remove(&k);
            }
        }
    }
    for k in &r.rm {
        c.env_remove(k);
    }
    for (k, v) in &r.env {
        if !r.strip_worker_secrets || !worker_secret(k) {
            c.env(k, v);
        }
    }
    // Apply after explicit overrides, including for Git and provider CLIs.
    remove_service_settings(c.as_std_mut());
    if let Some(d) = &r.cwd {
        c.current_dir(d);
    }
    let mut ch = match c.spawn() {
        Ok(x) => x,
        Err(e) => {
            return (
                Out {
                    c: -1,
                    o: String::new(),
                    e: format!("{p}: {e}"),
                },
                false,
            );
        }
    };
    let pid = ch.id().unwrap_or(0);
    #[cfg(unix)]
    struct ProcessGroup {
        pid: u32,
        #[cfg(target_os = "linux")]
        session: bool,
    }
    #[cfg(unix)]
    impl Drop for ProcessGroup {
        fn drop(&mut self) {
            if self.pid == 0 {
                return;
            }
            #[cfg(target_os = "linux")]
            if self.session {
                linux_kill_worker_session(self.pid);
                return;
            }
            kill(self.pid);
        }
    }
    #[cfg(unix)]
    let mut process_group = ProcessGroup {
        pid,
        #[cfg(target_os = "linux")]
        session: local_session,
    };
    // The writer is owned by this invocation. Cancellation drops even a
    // blocked write. Only the supervisor keeps stdin open after a full send.
    let mut stdin = ch.stdin.take();
    let (upload, download) = match transfer {
        Some(bundle::Transfer::Upload(file)) => (Some(file), None),
        Some(bundle::Transfer::Download(file)) => (None, Some(file)),
        None => (None, None),
    };
    let required = r.hold_stdin || strict_stdout || r.provider_events || r.private_helper;
    let write = Box::pin(async {
        if let Some(input) = r.i {
            let sink = stdin.as_mut().ok_or("command input unavailable")?;
            let result = async {
                sink.write_all(input.as_bytes()).await?;
                if let Some(upload) = upload {
                    upload.send(&mut *sink).await?;
                }
                sink.flush().await
            }
            .await;
            if !r.hold_stdin {
                let _ = sink.shutdown().await;
                drop(stdin.take());
            }
            if required {
                result.map_err(|_| "command input incomplete")?;
            }
        }
        Ok::<(), &'static str>(())
    });
    let so = ch.stdout.take().unwrap();
    let se = ch.stderr.take().unwrap();
    let ln = r.ln;
    let kp = r.keep;
    // These futures are nested through several scheduler and web paths.
    // Box at the shared boundary to avoid amplifying their state sizes.
    let restricted = r.provider_events;
    let rd = Box::pin(async move {
        if let Some(download) = download {
            return download.receive(so).await;
        }
        if let Some(callback) = ln.filter(|_| restricted) {
            return provider_stream::events(so, callback).await;
        }
        if kp && !strict_stdout && (r.private_helper || r.hold_stdin) {
            return read_github_stdout(so, MAX_KEPT_STDOUT)
                .await
                .map_err(|_| "worker receipt incomplete or invalid");
        }
        read_stdout(so, ln, kp, strict_stdout).await
    });
    let re = Box::pin(read_log_tail(se, "[earlier stderr omitted]\n"));
    let w = async {
        let (o, e, ()) = tokio::try_join!(rd, re, write)?;
        let st = ch.wait().await;
        Ok::<_, &'static str>((o, e, st))
    };
    let result = match tokio::time::timeout(Duration::from_secs(r.t), w).await {
        Ok(Ok((o, e, st))) => {
            #[cfg(unix)]
            if st.is_ok() {
                process_group.pid = 0;
            }
            Out {
                c: st.ok().and_then(|s| s.code()).unwrap_or(-1),
                o: if kp { o } else { tail(&o) },
                e,
            }
        }
        failure => {
            // Unix uses the same ownership guard for I/O errors, timeout and cancellation.
            #[cfg(not(unix))]
            if pid != 0 {
                kill(pid);
            }
            Out {
                c: -1,
                o: String::new(),
                e: match failure {
                    Ok(Err(reason)) => reason.into(),
                    _ => format!("timeout after {} s", r.t),
                },
            }
        }
    };
    (result, true)
}

fn tail(s: &str) -> String {
    if s.len() <= MAXO {
        return s.to_string();
    }
    let mut i = s.len() - MAXO;
    while !s.is_char_boundary(i) {
        i += 1;
    }
    s[i..].to_string()
}

pub fn head(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut i = n;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    s[..i].to_string()
}

/// Keep both ends of an oversized tool result; failures and exit markers are at the end.
pub fn clip(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let h = head(s, n / 3);
    let t = last(s, n - h.len());
    format!(
        "{h}\n…[{} bytes omitted]…\n{t}",
        s.len() - h.len() - t.len()
    )
}

pub fn last(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut i = s.len() - n;
    while !s.is_char_boundary(i) {
        i += 1;
    }
    s[i..].to_string()
}

pub fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Ho {
    pub id: String,
    pub ssh: String,
    pub dk: bool,
    pub ln: i64,
    pub ci: i64,
    pub gb: i64,
    pub on: bool,
    pub no: Vec<String>,
    pub cpu: i64,
    /// F12.1: "any", "trusted" or "untrusted"; any other value accepts nothing.
    pub trust: String,
}

impl Ho {
    pub fn skips(&self, repo: &str) -> bool {
        let r = repo.to_lowercase();
        let n = r.rsplit('/').next().unwrap_or(&r).to_string();
        self.no.iter().any(|x| *x == r || *x == n)
    }

    pub(crate) fn of(v: &Value) -> Ho {
        Ho {
            id: v["id"].as_str().unwrap_or("").into(),
            ssh: v["ssh"].as_str().unwrap_or("").into(),
            dk: v["dk"].as_i64().unwrap_or(0) == 1,
            ln: v["ln"].as_i64().unwrap_or(1).clamp(1, 8),
            ci: v["ci"].as_i64().unwrap_or(1).clamp(1, 8),
            gb: v["gb"].as_i64().unwrap_or(50).max(5),
            on: v["on_"].as_i64().unwrap_or(1) == 1,
            no: v["no"]
                .as_str()
                .unwrap_or("")
                .split([',', ' '])
                .map(|x| x.trim().to_lowercase())
                .filter(|x| !x.is_empty())
                .collect(),
            cpu: v["cpu"].as_i64().unwrap_or(0).max(0),
            trust: v["trust"].as_str().unwrap_or("invalid").to_string(),
        }
    }

    fn try_of(v: &Value) -> rusqlite::Result<Ho> {
        let invalid = || rusqlite::Error::InvalidQuery;
        let id = v
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(invalid)?
            .to_string();
        let ssh = v
            .get("ssh")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?
            .to_string();
        let flag = |key| match v.get(key).and_then(Value::as_i64) {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            _ => Err(invalid()),
        };
        let bounded_int = |key, min, max| match v.get(key).and_then(Value::as_i64) {
            Some(value) if (min..=max).contains(&value) => Ok(value),
            _ => Err(invalid()),
        };
        let no = v
            .get("no")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?
            .split([',', ' '])
            .map(|value| value.trim().to_lowercase())
            .filter(|value| !value.is_empty())
            .collect();
        let cpu = v
            .get("cpu")
            .and_then(Value::as_i64)
            .filter(|cpu| *cpu >= 0)
            .ok_or_else(invalid)?;

        let trust = v
            .get("trust")
            .and_then(Value::as_str)
            .filter(|t| matches!(*t, "any" | "trusted" | "untrusted"))
            .ok_or_else(invalid)?
            .to_string();
        Ok(Ho {
            id,
            ssh,
            dk: flag("dk")?,
            ln: bounded_int("ln", 1, 8)?,
            ci: bounded_int("ci", 1, 8)?,
            gb: bounded_int("gb", 5, i64::MAX)?,
            on: flag("on_")?,
            no,
            cpu,
            trust,
        })
    }
}

pub fn hosts(a: &App) -> Vec<Ho> {
    a.db.all("select * from hs order by id='local' desc, id", pa![])
        .iter()
        .map(Ho::of)
        .collect()
}

pub fn try_hosts(a: &App) -> rusqlite::Result<Vec<Ho>> {
    let rows =
        a.db.try_all("select * from hs order by id='local' desc, id", pa![])?;
    let mut ids = std::collections::HashSet::with_capacity(rows.len());
    let mut hosts = Vec::with_capacity(rows.len());
    for row in rows {
        let host = Ho::try_of(&row)?;
        if !ids.insert(host.id.clone()) {
            return Err(rusqlite::Error::InvalidQuery);
        }
        hosts.push(host);
    }
    Ok(hosts)
}

pub fn try_ho(a: &App, id: &str) -> rusqlite::Result<Option<Ho>> {
    configured_host(&a.db.0.lock().unwrap(), id)
}

fn configured_host(c: &rusqlite::Connection, id: &str) -> rusqlite::Result<Option<Ho>> {
    let rows = crate::db::Db::strict_rows(c, "select * from hs where id=?", pa![id.to_string()])?;
    match rows.as_slice() {
        [] => Ok(None),
        [row] => {
            let host = Ho::try_of(row)?;
            if host.id != id {
                return Err(rusqlite::Error::InvalidQuery);
            }
            Ok(Some(host))
        }
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

pub fn ho(a: &App, id: &str) -> Option<Ho> {
    a.db.one("select * from hs where id=?", pa![id.to_string()])
        .map(|v| Ho::of(&v))
}

/// Execution container name. Override it when multiple Apollo Office instances
/// share a Docker daemon so each instance gets its own worker and volumes.
pub fn ct() -> String {
    let configured = std::env::var("APOLLO_OFFICE_CONTAINER").ok();
    match configured {
        None => "apollo-office".into(),
        Some(name)
            if !name.is_empty()
                && name.len() <= 128
                && name.as_bytes()[0].is_ascii_alphanumeric()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')) =>
        {
            name
        }
        // An invalid override must not silently fall back to the official
        // container, which could defeat per-instance isolation.
        Some(_) => "apollo-office-invalid-container".into(),
    }
}
pub fn im() -> String {
    use sha2::{Digest, Sha256};
    format!(
        "apollo-office-build:{}",
        &hex::encode(Sha256::digest(worker_recipe().as_bytes()))[..10]
    )
}

pub fn bp(p: &Path) -> String {
    let s = p.display().to_string();
    if cfg!(windows) {
        let s = s.replace('\\', "/");
        if s.len() > 2 && s.as_bytes()[1] == b':' {
            return format!("/{}{}", s[..1].to_lowercase(), &s[2..]);
        }
        return s;
    }
    s
}

pub fn hb(a: &App, h: &Ho) -> String {
    if h.dk && a.coordinator.is_some() {
        private::WORK.into()
    } else if h.dk {
        "/work".into()
    } else if h.ssh.is_empty() {
        bp(&a.dd.join("work"))
    } else {
        "$HOME/.apollo-office/work".into()
    }
}

pub fn hbid(a: &App, h: &str) -> String {
    ho(a, h)
        .map(|x| hb(a, &x))
        .unwrap_or_else(|| "/work".into())
}

pub const PRE: &str = "ulimit -n 10240 2>/dev/null; export PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:$HOME/go/bin:/usr/local/go/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\" CARGO_TERM_COLOR=never NO_COLOR=1 CI=1 GIT_TERMINAL_PROMPT=0 GIT_NO_REPLACE_OBJECTS=1 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_BENCH_LTO=off; _ao_has_gnu_timeout() { local version; command -v timeout >/dev/null 2>&1 && version=$(timeout --version 2>/dev/null) && [[ ${version%%$'\\n'*} == *coreutils* ]]; }; to() { s=$1; shift; if _ao_has_gnu_timeout; then timeout -k 10 \"$s\" \"$@\"; else \"$@\"; fi; }\n";

// Only the inner worker shell activates fnm; the outer npm cleanup trap is independent.
const NODE_PRE: &str = r#"if [ "${APOLLO_OFFICE_FNM:-}" = 1 ] && command -v fnm >/dev/null 2>&1; then
  _ao_fnm_env=$(fnm env --shell bash --resolve-engines --version-file-strategy recursive) && {
    eval "$_ao_fnm_env"
    _ao_fnm_link=${FNM_MULTISHELL_PATH:-}
    trap 'if [ -L "$_ao_fnm_link" ]; then rm -f -- "$_ao_fnm_link"; fi' EXIT
    _ao_node() {
      local d=$PWD
      while :; do
        if [ -f "$d/.nvmrc" ] || [ -f "$d/.node-version" ] || { [ -f "$d/package.json" ] && python3 -c 'import json,sys; e=json.load(open(sys.argv[1],encoding="utf-8")).get("engines",{}); sys.exit(0 if isinstance(e,dict) and isinstance(e.get("node"),str) and e["node"].strip() else 1)' "$d/package.json" >/dev/null 2>&1; }; then
          fnm use --silent-if-unchanged >/dev/null 2>&1 || fnm use --silent-if-unchanged system >/dev/null 2>&1
          break
        fi
        if [ "$d" = / ]; then fnm use --silent-if-unchanged system >/dev/null 2>&1; break; fi
        d=${d%/*}; d=${d:-/}
      done
      hash -r
    }
    cd() { builtin cd "$@" || return $?; _ao_node || true; }
    _ao_node || true
  }
fi
"#;

fn sshv(h: &Ho) -> Vec<String> {
    let mut v: Vec<String> = vec![
        "-o".into(),
        "ConnectTimeout=15".into(),
        "-o".into(),
        "ServerAliveInterval=15".into(),
        "-o".into(),
        "ServerAliveCountMax=4".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ForwardAgent=no".into(),
        "-o".into(),
        "ForwardX11=no".into(),
        "-o".into(),
        "ClearAllForwardings=yes".into(),
    ];
    if cfg!(unix) {
        if let Some(d) = std::env::var_os("APOLLO_OFFICE_SSH_CONTROL_DIR")
            .map(PathBuf::from)
            .or_else(dirs::home_dir)
        {
            v.extend([
                "-o".into(),
                "ControlMaster=auto".into(),
                "-o".into(),
                format!("ControlPath={}/.ssh/cm-ao-%r@%h:%p", d.display()),
                "-o".into(),
                "ControlPersist=10m".into(),
            ]);
        }
    }
    v.push("--".into());
    v.push(h.ssh.clone());
    v
}

fn jobs(a: &App, h: &Ho) -> String {
    if cfg!(windows) && h.ssh.is_empty() && !h.dk {
        // Native priority is applied at process creation; Unix shell tools
        // do not describe the Windows priority class.
        return String::new();
    }
    let c =
        a.db.kg(&format!("cpu:{}", h.id))
            .as_i64()
            .filter(|_| h.dk)
            .unwrap_or(0);
    jobs_env(c, h.ln)
}

/// Request low CPU/IO priority on Unix workers and report an unconfirmed
/// setting without claiming that every platform supports both mechanisms.
const LOW_PRIORITY: &str = r#"if ! renice -n 19 $$ >/dev/null 2>&1 || [ "$(ps -o ni= -p $$ 2>/dev/null | tr -d '[:space:]')" != 19 ]; then
  echo 'Apollo Office: worker CPU priority could not be confirmed' >&2
fi
if ! ionice -c 3 -p $$ >/dev/null 2>&1 || [ "$(ionice -p $$ 2>/dev/null)" != idle ]; then
  echo 'Apollo Office: worker IO priority could not be confirmed' >&2
fi
"#;

fn jobs_env(cpu: i64, lanes: i64) -> String {
    if cpu <= 0 {
        return LOW_PRIORITY.to_string();
    }
    let j = (cpu / lanes.max(1)).max(1);
    format!("export CARGO_BUILD_JOBS={j} RUST_TEST_THREADS={j} MAKEFLAGS=-j{j} CMAKE_BUILD_PARALLEL_LEVEL={j}\n{LOW_PRIORITY}")
}

pub async fn hraw(h: &Ho, s: &str, t: u64) -> Out {
    let i = format!("{PRE}{s}");
    if h.ssh.is_empty() {
        run(
            &bash(),
            &["-s".into()],
            Rq {
                i: Some(i),
                t,
                strip_provider_secrets: true,
                strip_worker_secrets: true,
                ..Default::default()
            },
        )
        .await
    } else {
        let mut v = sshv(h);
        v.extend(["bash".into(), "-s".into()]);
        run(
            &tool("ssh"),
            &v,
            Rq {
                i: Some(i),
                t,
                strip_provider_secrets: true,
                rm: ssh_client_secret_removals(),
                ..Default::default()
            },
        )
        .await
    }
}

pub async fn hxl(
    a: &App,
    id: &str,
    s: &str,
    t: u64,
    ln: Option<&(dyn Fn(&str) + Send + Sync)>,
) -> Out {
    hxo(a, id, s, t, ln, false, true).await
}

/// F12.1: whether a machine may run a repository of the given trust tier.
/// Untrusted code needs Docker, where it gets its own container.
pub fn accepts(h: &Ho, tier: &str) -> bool {
    match tier {
        "trusted" => matches!(h.trust.as_str(), "any" | "trusted"),
        "untrusted" => h.dk && matches!(h.trust.as_str(), "any" | "untrusted"),
        _ => false,
    }
}

/// Strict trust tier of a configured repository; anything else is an error.
pub fn repo_trust(a: &App, repo: &str) -> Result<String, String> {
    let rows =
        a.db.try_all("select trust from rp where full=?", pa![repo.to_string()])
            .map_err(|e| format!("repository trust unavailable: {e}"))?;
    match rows.as_slice() {
        [row] => match row["trust"].as_str() {
            Some(t @ ("trusted" | "untrusted")) => Ok(t.to_string()),
            _ => Err("repository trust is invalid".into()),
        },
        [] => Err("repository is not configured".into()),
        _ => Err("repository identity is ambiguous".into()),
    }
}

/// Container of an untrusted repository: its own name and volumes.
pub fn untrusted_container(repo: &str) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "{}-u-{}",
        ct(),
        &hex::encode(Sha256::digest(repo.to_lowercase().as_bytes()))[..12]
    )
}

/// Expected identity of an untrusted container as `docker inspect` reports it
/// (mounts sorted): image, labels, privilege flags and exactly its own volumes.
pub fn untrusted_identity(name: &str, repo: &str) -> String {
    let mut mounts = [
        format!("volume:local:{name}-work:/work:true"),
        format!("volume:local:{name}-cargo:/usr/local/cargo/registry:true"),
        format!("volume:local:{name}-npm:/var/cache/apollo-npm:true"),
    ];
    mounts.sort();
    format!(
        "{}|untrusted|{}|false|[\"ALL\"]|[\"no-new-privileges\"]|{};",
        im(),
        repo.to_lowercase(),
        mounts.join(";")
    )
}

// All inspection and mutation targets after enumeration are immutable IDs.
// Inspect the image ID behind the configured tag, not merely Config.Image.
// A volume backed by a host bind mount is not a dedicated local volume.
fn untrusted_inspection(name: &str, repo: &str) -> String {
    format!(
        r#"valid_container_id() {{
  case "$1" in ''|*[!0-9a-f]*) return 1;; esac
  [ "${{#1}}" -eq 64 ]
}}
resolve_image() {{
  expected_image=$(docker image inspect -f '{{{{.Id}}}}' {im}) || return 1
  case "$expected_image" in sha256:*) ;; *) return 1;; esac
  valid_container_id "${{expected_image#sha256:}}"
}}
owned_container() {{
  owner=$(docker inspect -f '{{{{.Name}}}}|{{{{index .Config.Labels "apollo-office.trust"}}}}|{{{{index .Config.Labels "apollo-office.repo"}}}}' "$1") || return 7
  [ "$owner" = {owner} ]
}}
inspect_isolated() {{
  actual=$(docker inspect -f '{{{{.Config.Image}}}}|{{{{index .Config.Labels "apollo-office.trust"}}}}|{{{{index .Config.Labels "apollo-office.repo"}}}}|{{{{.HostConfig.Privileged}}}}|{{{{json .HostConfig.CapDrop}}}}|{{{{json .HostConfig.SecurityOpt}}}}|' "$1" 2>&1) || {{ echo "cannot inspect the repository container: $actual" >&2; return 7; }}
  mounts=$(docker inspect -f '{{{{range .Mounts}}}}{{{{.Type}}}}:{{{{.Driver}}}}:{{{{.Name}}}}:{{{{.Destination}}}}:{{{{.RW}}}}{{{{"\n"}}}}{{{{end}}}}' "$1") || return 7
  mounts=$(printf '%s\n' "$mounts" | sed '/^$/d' | LC_ALL=C sort | paste -sd ';') || return 7
  [ "$actual$mounts;" = {expected} ] || return 1
  owned_container "$1" || return 7
  actual_image=$(docker inspect -f '{{{{.Image}}}}' "$1") || return 7
  [ "$actual_image" = "$expected_image" ] || return 1
  isolation=$(docker inspect -f '{{{{.HostConfig.NetworkMode}}}}|{{{{.HostConfig.PidMode}}}}|{{{{.HostConfig.IpcMode}}}}|{{{{.HostConfig.UTSMode}}}}|{{{{.HostConfig.UsernsMode}}}}|{{{{.HostConfig.CgroupnsMode}}}}|{{{{.HostConfig.Init}}}}|{{{{len .HostConfig.CapAdd}}}}|{{{{len .HostConfig.Devices}}}}|{{{{len .HostConfig.DeviceRequests}}}}|{{{{len .HostConfig.DeviceCgroupRules}}}}' "$1") || return 7
  case "$isolation" in
    'default||private|||private|true|0|0|0|0'|'bridge||private|||private|true|0|0|0|0'|'default||shareable|||private|true|0|0|0|0'|'bridge||shareable|||private|true|0|0|0|0') ;;
    *) return 1;;
  esac
  for volume in {name}-work {name}-cargo {name}-npm; do
    identity=$(docker volume inspect -f '{{{{.Driver}}}}|{{{{len .Options}}}}|{{{{.Scope}}}}' "$volume") || return 7
    [ "$identity" = 'local|0|local' ] || return 7
  done
}}
"#,
        im = im(),
        owner = q(&format!("/{name}|untrusted|{}", repo.to_lowercase())),
        expected = q(&untrusted_identity(name, repo)),
    )
}

/// Creates, starts or revalidates a repository container and returns only
/// the exact validated ID. Existing containers are replaced only when their
/// ownership is proven and their identity differs; volumes are preserved.
pub fn dkup_untrusted(name: &str, repo: &str, cpu: i64) -> String {
    let repo = repo.to_lowercase();
    let inspection = untrusted_inspection(name, &repo);
    format!(
        r#"set -o pipefail
command -v docker >/dev/null || {{ echo 'docker is not installed'; exit 2; }}
{inspection}
resolve_image || {{ echo 'worker image identity unavailable; set up the machine first' >&2; exit 4; }}
present=$(docker ps -aq --no-trunc --filter name='^/{name}$') || exit 7
if [ -n "$present" ]; then
  valid_container_id "$present" || exit 7
  paused=$(docker inspect -f '{{{{.State.Paused}}}}' "$present") || exit 7
  case "$paused" in true) echo 'repository container is paused; retry after it resumes' >&2; exit 6;; false) ;; *) exit 7;; esac
  if inspect_isolated "$present"; then :; else
    rc=$?
    [ "$rc" -eq 1 ] || exit 7
    owned_container "$present" || exit 7
    docker rm -f "$present" >/dev/null || exit 5
    present=
  fi
fi
if [ -z "$present" ]; then
  m=$(( $(docker info --format '{{{{.MemTotal}}}}' 2>/dev/null || echo 0) / 1048576 - 3072 ))
  [ "$m" -lt 2048 ] && m=2048
  present=$(docker create --init --name {name} --label apollo-office.trust=untrusted --label apollo-office.repo={qrepo} --restart unless-stopped --cap-drop ALL --security-opt no-new-privileges --network bridge --ipc private --cgroupns private --cpus {cpu} --cpu-shares 128 --user 0:0 --memory "$m"m --memory-swap "$m"m -v {name}-work:/work -v {name}-cargo:/usr/local/cargo/registry -v {name}-npm:/var/cache/apollo-npm {im} sleep infinity) || exit 3
  valid_container_id "$present" || exit 7
  inspect_isolated "$present" || exit 7
  docker start "$present" >/dev/null || exit 3
else
  r=$(docker inspect -f '{{{{.State.Running}}}}' "$present") || exit 7
  case "$r" in true) ;; false) docker start "$present" >/dev/null || exit 3;; *) exit 7;; esac
fi
state=$(docker inspect -f '{{{{.State.Running}}}}|{{{{.State.Paused}}}}' "$present") || exit 7
[ "$state" = 'true|false' ] || exit 7
printf 'container:%s\n' "$present""#,
        im = im(),
        qrepo = q(&repo),
        cpu = cpu.max(1),
    )
}

// Maintenance never creates, starts or replaces a container. Validate exactly
// the same isolation policy as job admission before executing maintenance.
fn isolated_cache_maintenance_script(repo: &str, limit_kib: u64) -> String {
    let name = untrusted_container(repo);
    let inspection = untrusted_inspection(&name, repo);
    let cleanup = format!(
        "{} || exit 1; {}",
        npm_orphan_cleanup_cmd_for("/tmp"),
        npm_cache_cleanup_cmd_for(NPM_DOWNLOAD_CACHE_DIR, limit_kib)
    );
    format!(
        r#"set -o pipefail
{inspection}
present=$(docker ps -aq --no-trunc --filter name='^/{name}$') || exit 7
[ -n "$present" ] || exit 0
valid_container_id "$present" || exit 7
state=$(docker inspect -f '{{{{.State.Running}}}}|{{{{.State.Paused}}}}' "$present") || exit 7
case "$state" in 'true|false') ;; 'false|false'|'true|true') exit 0;; *) exit 7;; esac
resolve_image || exit 7
inspect_isolated "$present" || exit 7
docker exec -i "$present" timeout -k 5 120s bash -s <<'APOLLO_CACHE_MAINTENANCE'
{cleanup}
APOLLO_CACHE_MAINTENANCE
"#
    )
}

/// Called under the daemon's idle-cache reservation. A failed inventory is
/// not an empty inventory; never enumerate unconfigured containers for cleanup.
pub async fn maintain_isolated_npm_caches(a: &App, h: &Ho) -> Out {
    maintain_isolated_npm_caches_with_limit(a, h, NPM_CACHE_LIMIT_KIB).await
}

async fn maintain_isolated_npm_caches_with_limit(a: &App, h: &Ho, limit_kib: u64) -> Out {
    if a.coordinator.is_some() {
        return private::maintenance(a, h, limit_kib)
            .await
            .unwrap_or_else(|e| Out {
                c: 1,
                e,
                ..Out::default()
            });
    }
    if !accepts(h, "untrusted") {
        return Out::default();
    }
    let Ok(rows) =
        a.db.try_all("select full,trust from rp order by full", pa![])
    else {
        return Out {
            c: 1,
            e: "repository inventory unavailable".into(),
            ..Out::default()
        };
    };
    let mut repos = Vec::new();
    let mut targets = std::collections::HashSet::new();
    for row in rows {
        let Some(repo) = row["full"].as_str().filter(|repo| valid_repo(repo)) else {
            return Out {
                c: 1,
                e: "invalid repository inventory".into(),
                ..Out::default()
            };
        };
        match row["trust"].as_str() {
            Some("trusted") => {}
            Some("untrusted") if targets.insert(untrusted_container(repo)) => {
                repos.push(repo.to_string());
            }
            _ => {
                return Out {
                    c: 1,
                    e: "ambiguous repository inventory".into(),
                    ..Out::default()
                };
            }
        }
    }
    let mut result = Out::default();
    for repo in repos {
        let out = hraw(h, &isolated_cache_maintenance_script(&repo, limit_kib), 180).await;
        if out.c != 0 {
            result.c = out.c;
            result.e = "isolated npm cache maintenance refused or failed".into();
        } else if out.o.lines().any(|line| line == "npm cache cleaned") {
            result.o = "npm cache cleaned".into();
        }
    }
    result
}

/// Where a repository's command runs: `None` for the machine's shared
/// worker (or directly on a non-Docker machine), or a dedicated container.
async fn exec_target(
    a: &App,
    h: &Ho,
    repo: Option<private::Request<'_>>,
) -> Result<Option<String>, String> {
    if a.coordinator.is_some() {
        let repo = repo.ok_or("Private jobs require an authorized repository")?;
        return private::target(a, h, repo).await.map(Some);
    }
    let Some(repo) = repo.map(|request| request.repo) else {
        return Ok(None);
    };
    let tier = repo_trust(a, repo)?;
    if !accepts(h, &tier) {
        return Err(format!(
            "machine {} does not accept {tier} repositories",
            h.id
        ));
    }
    if tier != "untrusted" {
        return Ok(None);
    }
    let name = untrusted_container(repo);
    let cpu = a.db.kg(&format!("cpu:{}", h.id)).as_i64().unwrap_or(1);
    let r = hraw(h, &dkup_untrusted(&name, repo, cpu), 600).await;
    if r.c != 0 {
        return Err(format!(
            "repository container unavailable: {}",
            format!("{}{}", r.o, r.e)
                .trim()
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }
    let id =
        r.o.trim()
            .strip_prefix("container:")
            .filter(|id| {
                id.len() == 64
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .ok_or_else(|| {
                "repository container returned no validated immutable identity".to_string()
            })?;
    Ok(Some(id.to_string()))
}

/// Runs a command of a repository's job on the right isolated target.
pub async fn hx_repo<'a>(
    a: &App,
    id: &str,
    repo: impl Into<private::Request<'a>>,
    s: &str,
    t: u64,
) -> Out {
    hx_repo_output(a, id, repo, s, t, false).await
}

pub(crate) async fn hx_repo_output<'a>(
    a: &App,
    id: &str,
    repo: impl Into<private::Request<'a>>,
    s: &str,
    t: u64,
    keep: bool,
) -> Out {
    let repo = Some(repo.into()).filter(|r| !r.repo.is_empty());
    hxr(
        a,
        id,
        repo,
        s,
        t,
        JobIo {
            keep,
            ..Default::default()
        },
        true,
    )
    .await
}

pub async fn hxl_repo(
    a: &App,
    id: &str,
    repo: private::Request<'_>,
    s: &str,
    t: u64,
    ln: Option<&(dyn Fn(&str) + Send + Sync)>,
) -> Out {
    hxr(
        a,
        id,
        Some(repo),
        s,
        t,
        JobIo {
            ln,
            ..Default::default()
        },
        true,
    )
    .await
}

pub(crate) async fn hx_bundle(
    a: &App,
    id: &str,
    repo: private::Request<'_>,
    s: &str,
    t: u64,
    transfer: bundle::Transfer,
) -> Out {
    hxr(
        a,
        id,
        Some(repo),
        s,
        t,
        JobIo {
            ln: None,
            keep: true,
            transfer: Some(transfer),
        },
        true,
    )
    .await
}

async fn hxo(
    a: &App,
    id: &str,
    s: &str,
    t: u64,
    ln: Option<&(dyn Fn(&str) + Send + Sync)>,
    keep: bool,
    isolate_npm: bool,
) -> Out {
    hxr(
        a,
        id,
        None,
        s,
        t,
        JobIo {
            ln,
            keep,
            transfer: None,
        },
        isolate_npm,
    )
    .await
}

/// F12.2: runs a job script under a transport watchdog. Bash parses the
/// whole brace group (heredoc included) before executing it, so once the job
/// starts nothing but the transport remains on stdin. The caller keeps stdin
/// open for the life of the command (`Rq::hold_stdin`): EOF means the SSH
/// channel, the `docker exec` attachment or the local supervisor is gone, and
/// the job is terminated instead of running on as an orphan. GNU timeout leads
/// its own process group: the whole group gets SIGTERM and, 6 s later, SIGKILL
/// from a detached helper (the outer shell stops the watchdog once timeout
/// exits, and timeout's own escalation does not reliably reach the group on
/// every coreutils version). Without GNU timeout only the job shell and its
/// direct children are signalled (best effort). Background commands of a non-interactive shell
/// read /dev/null by default, hence the explicit `<&0`.
fn supervised_job(s: &str, t: u64) -> String {
    supervised_shell(s, t, PRE)
}

fn supervised_shell(s: &str, t: u64, header: &str) -> String {
    watchdog::shell(format_args!("{header}{NODE_PRE}{s}"), t)
}

#[derive(Default)]
struct JobIo<'a> {
    ln: Option<&'a (dyn Fn(&str) + Send + Sync)>,
    keep: bool,
    transfer: Option<bundle::Transfer>,
}

async fn hxr(
    a: &App,
    id: &str,
    repo: Option<private::Request<'_>>,
    s: &str,
    t: u64,
    io: JobIo<'_>,
    isolate_npm: bool,
) -> Out {
    let Some(h) = ho(a, id) else {
        return Out {
            c: -1,
            o: String::new(),
            e: format!("machine {id} is gone"),
        };
    };
    let container = match exec_target(a, &h, repo).await {
        Ok(target) => target.unwrap_or_else(ct),
        Err(e) => {
            return Out {
                c: -1,
                o: String::new(),
                e,
            }
        }
    };
    // Stream even large git bundles through stdin; never place a script in argv.
    // GNU timeout runs on compatible workers; the outer process watchdog remains
    // active everywhere, including Windows/macOS without GNU coreutils timeout.
    let header = a.coordinator.as_ref().map(|_| private::command_header());
    let body = match &header {
        Some(header) => supervised_shell(s, t, header),
        None => supervised_job(s, t),
    };
    let JobIo { ln, keep, transfer } = io;
    let body = if let Some(bundle::Transfer::Upload(upload)) = &transfer {
        upload.wrap(&body)
    } else {
        body
    };
    // Separate npm exec/npx installations for each command. Only content-
    // addressed downloads are shared; the wrapper removes its private cache.
    let npm_env = if a.coordinator.is_some() {
        private::environment(isolate_npm)
    } else if h.dk && isolate_npm {
        isolated_npm_cache_setup(NPM_DOWNLOAD_CACHE_DIR)
    } else {
        String::new()
    };
    let diagnostic = format!(
        "APOLLO_PRIORITY_{}:",
        hex::encode(rand::random::<[u8; 16]>())
    );
    let priority = jobs(a, &h).replace("Apollo Office: worker ", &format!("{diagnostic} "));
    let header = header.as_deref().unwrap_or(PRE);
    let i = format!("{header}{priority}{npm_env}{body}");
    let mut command: Vec<String> = if h.dk {
        vec!["docker".into(), "exec".into(), "-i".into(), container]
    } else {
        vec![]
    };
    command.extend(["bash".into(), "-s".into()]);
    let (p, v) = if a.coordinator.is_some() {
        match private::command(&command[1..]) {
            Ok(value) => value,
            Err(e) => {
                return Out {
                    c: -1,
                    e,
                    ..Default::default()
                }
            }
        }
    } else if h.ssh.is_empty() {
        let program = command.remove(0);
        (
            if program == "bash" {
                bash()
            } else {
                tool(&program)
            },
            command,
        )
    } else {
        let mut args = sshv(&h);
        args.extend(command);
        (tool("ssh"), args)
    };
    let mut r = run_command(
        &p,
        &v,
        Rq {
            i: Some(i),
            t,
            ln,
            keep,
            private_helper: a.coordinator.is_some(),
            strip_provider_secrets: true,
            strip_worker_secrets: h.ssh.is_empty(),
            rm: if a.coordinator.is_some() {
                private::remove_overrides()
            } else if h.ssh.is_empty() {
                vec![]
            } else {
                ssh_client_secret_removals()
            },
            hold_stdin: true,
            ..Default::default()
        },
        h.ssh.is_empty() && !h.dk,
        false,
        transfer,
    )
    .await
    .0;
    separate_priority_diagnostics(&mut r, &diagnostic, id);
    if h.dk && r.c != 0 && (r.e.contains("is not running") || r.e.contains("No such container")) {
        a.lv.lock().unwrap().o.net.insert(id.into(), false);
    }
    r
}

// Wrapper telemetry is not evidence that the actual job produced an error.
// Match only the per-command marker and the two exact diagnostic messages.
fn separate_priority_diagnostics(out: &mut Out, marker: &str, host: &str) {
    let mut stderr = String::new();
    for line in out.e.split_inclusive('\n') {
        let diagnostic = line.trim_end_matches(['\r', '\n']).strip_prefix(marker);
        if matches!(
            diagnostic,
            Some(" CPU priority could not be confirmed" | " IO priority could not be confirmed")
        ) {
            eprintln!("Apollo Office [{host}]:{}", diagnostic.unwrap_or_default());
        } else {
            stderr.push_str(line);
        }
    }
    out.e = stderr;
}

pub async fn hx(a: &App, id: &str, s: &str, t: u64) -> Out {
    hxl(a, id, s, t, None).await
}

/// Trusted disk-recovery command: avoids allocating another npm execution root
/// when the disk is already full. Never use this for repository-controlled code.
pub async fn hx_maintenance(a: &App, id: &str, s: &str, t: u64) -> Out {
    hxo(a, id, s, t, None, false, false).await
}

pub const DF: &str = include_str!("worker.Dockerfile");

// The daemon sends the entire build over stdin, including over SSH. Use
// literal BuildKit heredocs for the same audited inputs as a checkout build.
const WORKER_INPUTS: &[(&str, &str)] = &[
    ("auditable.lock", include_str!("worker/auditable.lock")),
    ("cargo.lock", include_str!("worker/cargo.lock")),
    ("cargo.patch", include_str!("worker/cargo.patch")),
    ("fnm.lock", include_str!("worker/fnm.lock")),
    ("fnm.patch", include_str!("worker/fnm.patch")),
    ("pnpm.patch", include_str!("worker/pnpm.patch")),
];

fn worker_recipe() -> &'static str {
    static RECIPE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let mut recipe = DF.to_owned();
        for &(name, source) in WORKER_INPUTS {
            let copy = format!("COPY --chown=65534:65534 {name} ./{name}\n");
            let inline = format!(
                "COPY --chown=65534:65534 <<'APOLLO_WORKER_INPUT' ./{name}\n{source}APOLLO_WORKER_INPUT\n"
            );
            recipe = recipe.replacen(&copy, &inline, 1);
        }
        recipe
    });
    &RECIPE
}

/// Only verified npm download blobs persist in this new named volume.
/// The old volume may contain _npx executables and is deliberately not reused.
pub const NPM_DOWNLOAD_CACHE_DIR: &str = "/var/cache/apollo-npm";

/// Give every Docker job invocation its own npm executable-installation cache.
/// The shared volume stores only npm's content-addressed tarballs. The wrapper
/// is deliberately retained as a parent process so EXIT cleanup runs even if
/// a nested command or coreutils timeout returns a non-zero status.
fn isolated_npm_cache_setup(download_cache: &str) -> String {
    let quoted = download_cache.replace("'", "'\\''");
    format!(
        "npm_job_cache=$(mktemp -d /tmp/apollo-npm-XXXXXXXX) || exit 1; \
         if ! mkdir -p '{quoted}/_cacache' || ! ln -s '{quoted}/_cacache' \"$npm_job_cache/_cacache\"; then \
         rm -rf -- \"$npm_job_cache\"; exit 1; fi; \
         trap 'rm -rf -- \"$npm_job_cache\"' EXIT; \
         command -v flock >/dev/null 2>&1 || exit 1; \
         exec 9>\"$npm_job_cache/.owner.lock\" || exit 1; \
         flock -x 9 || exit 1; \
         export npm_config_cache=\"$npm_job_cache\";\n"
    )
}

/// Bound the persistent npm tarball cache at 4 GiB when the worker is idle.
pub const NPM_CACHE_LIMIT_KIB: u64 = 4 * 1024 * 1024;

/// Builds the bounded cleanup command. The directory is a trusted internal path.
fn npm_cache_cleanup_cmd_for(cache_dir: &str, limit_kib: u64) -> String {
    let quoted = cache_dir.replace('\'', "'\\''");
    format!(
        "cache='{quoted}'; \
         if [ -d \"$cache\" ]; then \
         measured=$(du -sk \"$cache\" 2>/dev/null) || exit 1; \
         kb=$(printf '%s\\n' \"$measured\" | awk '{{print $1}}') || exit 1; \
         case \"$kb\" in ''|*[!0-9]*) exit 1;; esac; \
         if [ \"$kb\" -gt {limit_kib} ]; then \
         npm_config_cache=\"$cache\" npm cache clean --force >/dev/null 2>&1 || exit 1; \
         rm -rf -- \"$cache/_npx\" || exit 1; \
         measured=$(du -sk \"$cache\" 2>/dev/null) || exit 1; \
         remaining=$(printf '%s\\n' \"$measured\" | awk '{{print $1}}') || exit 1; \
         case \"$remaining\" in ''|*[!0-9]*) exit 1;; esac; \
         [ \"$remaining\" -le {limit_kib} ] || exit 1; \
         echo 'npm cache cleaned'; \
         fi; fi"
    )
}

/// Remove stale npm execution roots only when their lock is no longer held.
/// A live wrapper and its descendants keep the same file descriptor open.
/// Unmarked legacy roots are left untouched for controlled manual cleanup.
fn npm_orphan_cleanup_cmd_for(tmp_dir: &str) -> String {
    let quoted = tmp_dir.replace('\'', "'\\''");
    format!(
        "set -o pipefail; root='{quoted}'; \
         command -v flock >/dev/null 2>&1 || exit 1; \
         find \"$root\" -mindepth 1 -maxdepth 1 -type d \
         -name 'apollo-npm-????????' -mmin +5 ! -path \"$npm_config_cache\" -print0 | \
         while IFS= read -r -d '' candidate; do \
         lock=\"$candidate/.owner.lock\"; \
         [ -f \"$lock\" ] && [ ! -L \"$lock\" ] || continue; \
         if flock -n -E 75 \"$lock\" rm -rf -- \"$candidate\"; then :; \
         else rc=$?; [ \"$rc\" -eq 75 ] || exit 1; fi; \
         done"
    )
}

/// Command run inside the already-created idle worker; never deletes the volume.
pub fn npm_cache_cleanup_cmd() -> String {
    format!(
        "{} || exit 1; {}",
        npm_orphan_cleanup_cmd_for("/tmp"),
        npm_cache_cleanup_cmd_for(NPM_DOWNLOAD_CACHE_DIR, NPM_CACHE_LIMIT_KIB)
    )
}

/// Cap worker CPU allocation to the host and Docker daemon ceilings.
pub fn cap_docker_cpu(host_cpus: i64, docker_ncpu: Option<i64>, configured: i64) -> i64 {
    let host = host_cpus.max(1);
    let cap = docker_ncpu.filter(|&d| d > 0).map_or(host, |d| host.min(d));
    if configured > 0 {
        configured.min(cap)
    } else {
        (host - 1).clamp(1, cap)
    }
}

pub fn dkup(h: &Ho, cpu: i64) -> String {
    let ct = ct();
    let work = format!("{ct}-work");
    let cargo = format!("{ct}-cargo");
    let npm = format!("{ct}-npm-downloads");
    format!(
        r#"command -v docker >/dev/null || {{ echo 'docker is not installed'; exit 2; }}
docker info >/dev/null 2>&1 || {{ echo 'docker is not running'; exit 2; }}
paused=$(docker inspect -f '{{{{.State.Paused}}}}' {ct} 2>/dev/null)
if [ "$paused" = true ]; then echo 'worker container is paused; retry after it resumes' >&2; exit 6; fi
if ! docker image inspect {im} >/dev/null 2>&1; then BUILDKIT_PROGRESS=plain docker build -t {im} - <<'DOCKERFILE' 2>&1 || {{ echo 'worker image build failed; existing container preserved' >&2; exit 4; }}
{DF}DOCKERFILE
fi
docker image inspect {im} >/dev/null 2>&1 || {{ echo 'replacement worker image unavailable; existing container preserved' >&2; exit 4; }}
old=$(docker inspect -f '{{{{.Config.Image}}}}' {ct} 2>/dev/null)
ini=$(docker inspect -f '{{{{.HostConfig.Init}}}}' {ct} 2>/dev/null)
if [ -n "$old" ] && {{ [ "$old" != {im} ] || [ "$ini" = false ] || [ "$ini" = '<nil>' ]; }}; then docker rm -f {ct} >/dev/null 2>&1 || {{ echo 'cannot remove previous worker container' >&2; exit 5; }}; fi
r=$(docker inspect -f '{{{{.State.Running}}}}' {ct} 2>/dev/null)
m=$(( $(docker info --format '{{{{.MemTotal}}}}' 2>/dev/null || echo 0) / 1048576 - 3072 ))
[ "$m" -lt 2048 ] && m=2048
if [ -z "$r" ]; then out=$(docker run -d --init --name {ct} --restart unless-stopped --cpus {cpu} --cpu-shares 128 --user 0:0 --memory "$m"m --memory-swap "$m"m -v {work}:/work -v {cargo}:/usr/local/cargo/registry -v {npm}:/var/cache/apollo-npm {im} sleep infinity 2>&1) || [ "$(docker inspect -f '{{{{.State.Running}}}}' {ct} 2>/dev/null)" = true ] || docker start {ct} >/dev/null 2>&1 || {{ printf '%s\n' "$out" >&2; exit 3; }}; elif [ "$r" != true ]; then docker start {ct} >/dev/null || exit 3; fi
docker update --cpus {cpu} --cpu-shares 128 --memory "$m"m --memory-swap "$m"m {ct} >/dev/null || {{ echo 'cannot apply worker resource limits' >&2; exit 7; }}
docker images apollo-office-build --format '{{{{.Repository}}}}:{{{{.Tag}}}}' | grep -vx {im} | xargs -r docker rmi >/dev/null 2>&1
echo ok {}"#,
        h.id,
        ct = ct,
        work = work,
        cargo = cargo,
        npm = npm,
        DF = worker_recipe(),
        im = im()
    )
}
pub async fn orph(a: &Ax, id: &str) {
    if a.coordinator.is_some() {
        // Never address the legacy shared worker from the private profile.
        return;
    }
    let Some(h) = ho(a, id) else { return };
    if !h.dk {
        return;
    }
    let Some(_reservation) = crate::pipe::IdleCacheGuard::claim_configured(a, &h) else {
        return;
    };
    let b = hb(a, &h);
    let r = hx(a, id, &format!("n=0; for p in $(pgrep -f \"{b}/\"); do [ \"$p\" = $$ ] || {{ kill -9 \"$p\" 2>/dev/null && n=$((n+1)); }}; done; echo $n"), 60).await;
    let n = r.o.trim().parse::<i64>().unwrap_or(0);
    if n > 0 {
        a.say(
            "ci",
            &format!("[{id}] back online, killed {n} orphaned build processes"),
            None,
        );
    }
}

// BuildKit may echo the Dockerfile and repeat the failing command after
// its output. Retain only validated, fixed-format diagnostic fields.
fn worker_build_error(output: &Out) -> String {
    let combined = output.all();
    let mut diagnostic = None;
    for line in combined.lines() {
        let words: Vec<_> = line.split_whitespace().collect();
        match words.as_slice() {
            [.., "APOLLO_FNM_DOWNLOAD_FAILED", curl, http] => {
                let code = curl
                    .strip_prefix("curl=")
                    .and_then(|v| v.parse::<u8>().ok());
                let status = http
                    .strip_prefix("http=")
                    .filter(|v| v.len() == 3 && v.bytes().all(|b| b.is_ascii_digit()));
                if let (Some(code), Some(status)) = (code.filter(|v| *v != 0), status) {
                    diagnostic = Some(format!("fnm download failed: curl={code} HTTP={status}"));
                }
            }
            [.., "APOLLO_FNM_CHECKSUM_FAILED"] => {
                diagnostic = Some("fnm checksum verification failed".to_string());
            }
            _ => {}
        }
    }
    let tail: String = combined
        .trim()
        .chars()
        .rev()
        .take(400)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    match diagnostic {
        Some(message) => format!("{message}\n{tail}"),
        None => tail,
    }
}

pub(crate) async fn ensure_configured(a: &Ax, h: &Ho) -> Result<(), String> {
    ensure_configured_inner(a, h, false).await
}

pub(crate) async fn ensure_configured_for_setup(a: &Ax, h: &Ho) -> Result<(), String> {
    ensure_configured_inner(a, h, true).await
}

fn ensure_allowed(a: &Ax, expected: &Ho, setup_authorized: bool) -> bool {
    let _transition = a.update_transition.lock().unwrap();
    if ho(a, &expected.id).as_ref() != Some(expected) {
        return false;
    }
    let setup_active = a.host_setup.lock().unwrap().contains(&expected.id);
    let pending = a.db.try_n(
        "select exists(select 1 from kv where k=?)",
        pa![format!("host_setup:{}", expected.id)],
    );
    let expected_pending = if setup_authorized { 1 } else { 0 };
    setup_active == setup_authorized && matches!(pending, Ok(value) if value == expected_pending)
}

async fn ensure_configured_inner(a: &Ax, h: &Ho, setup_authorized: bool) -> Result<(), String> {
    if !ensure_allowed(a, h, setup_authorized) {
        return Err("machine configuration changed or setup is pending".into());
    }
    if a.coordinator.is_some() {
        if setup_authorized && !h.on {
            return Ok(());
        }
        let cpu = private::check_host(a, h).await?;
        if !ensure_allowed(a, h, setup_authorized) {
            return Err("private machine configuration changed".into());
        }
        a.db.try_ks(&format!("cpu:{}", h.id), &serde_json::json!(cpu))
            .map_err(|_| "private worker resource receipt unavailable")?;
        if a.db.kg(&format!("cpu:{}", h.id)).as_i64() != Some(cpu) {
            return Err("private worker resource receipt unavailable".into());
        }
        return Ok(());
    }
    if !h.dk {
        let r = hraw(
            h,
            &format!(
                "mkdir -p \"{}\" && git --version >/dev/null && echo ok",
                hb(a, h)
            ),
            60,
        )
        .await;
        return if r.c == 0 {
            Ok(())
        } else {
            Err(format!("{}{}", r.o, r.e).trim().chars().take(300).collect())
        };
    }
    let reservation = if setup_authorized {
        crate::pipe::IdleCacheGuard::claim_configured_for_setup(a, h)
    } else {
        crate::pipe::IdleCacheGuard::claim_configured(a, h)
    };
    let Some(_reservation) = reservation else {
        return Err("worker busy or undergoing maintenance; no container changes applied".into());
    };
    let probe = hraw(
        h,
        "getconf _NPROCESSORS_ONLN 2>/dev/null || nproc 2>/dev/null || echo 4; docker info --format '{{.NCPU}}' 2>/dev/null || echo 0",
        30,
    )
    .await;
    let mut lines = probe.o.lines();
    let host = lines
        .next()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(4);
    let daemon = lines.next().and_then(|v| v.trim().parse::<i64>().ok());
    let cpu = cap_docker_cpu(host, daemon, h.cpu);
    a.db.ks(&format!("cpu:{}", h.id), &serde_json::json!(cpu));
    let r = hraw(h, &dkup(h, cpu), WORKER_CONFIGURE_TIMEOUT_SECONDS).await;
    // The real hosted test may observe the bounded build output, but never
    // print raw build logs on success or change the production image/command.
    #[cfg(all(test, target_os = "linux"))]
    if h.ssh.is_empty()
        && std::env::var("APOLLO_OFFICE_REAL_DOCKER").as_deref() == Ok("1")
        && ct().starts_with("apollo-ci-")
        && std::env::var("APOLLO_OFFICE_CI_DOCKER_PREFLIGHT").as_deref() == Ok(ct().as_str())
        && r.c == 0
    {
        t::ci_docker_build_report(&r.o);
    }
    if r.c == 0 {
        Ok(())
    } else {
        Err(worker_build_error(&r))
    }
}

// Process-local wrapper counters: one paginated CLI invocation may send
// several HTTP requests. Do not equate these counters with GitHub API usage.
#[derive(Default)]
struct GhCounters {
    attempts: u64,
    api_attempts: u64,
    paginated_api_attempts: u64,
    completed: u64,
    spawned: u64,
    failed: u64,
    parsed_streams: u64,
    parsed_page_documents: u64,
    rejected_streams: u64,
}

impl GhCounters {
    fn begin(&mut self, args: &[&str]) {
        self.attempts = self.attempts.saturating_add(1);
        if args.first() == Some(&"api") {
            self.api_attempts = self.api_attempts.saturating_add(1);
            if args.contains(&"--paginate") {
                self.paginated_api_attempts = self.paginated_api_attempts.saturating_add(1);
            }
        }
    }

    // Only the two pagination parsers report here, after a successful CLI
    // process. These are JSON documents, not HTTP requests or all CLI calls.
    fn record_pagination(&mut self, pages: Option<u64>) {
        if let Some(pages) = pages {
            self.parsed_streams = self.parsed_streams.saturating_add(1);
            self.parsed_page_documents = self.parsed_page_documents.saturating_add(pages);
        } else {
            self.rejected_streams = self.rejected_streams.saturating_add(1);
        }
    }

    fn finish(&mut self, spawned: bool, success: bool) {
        self.completed = self.completed.saturating_add(1);
        if spawned {
            self.spawned = self.spawned.saturating_add(1);
        }
        if !success {
            self.failed = self.failed.saturating_add(1);
        }
    }
}

fn gh_counters() -> &'static std::sync::Mutex<GhCounters> {
    static COUNTERS: std::sync::OnceLock<std::sync::Mutex<GhCounters>> = std::sync::OnceLock::new();
    COUNTERS.get_or_init(|| std::sync::Mutex::new(GhCounters::default()))
}

pub(crate) fn gh_observation() -> Value {
    // Random non-secret generation, not a credential, PID or binary identity.
    static GENERATION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let generation = GENERATION.get_or_init(|| hex::encode(rand::random::<[u8; 16]>()));
    let c = gh_counters().lock().unwrap_or_else(|e| e.into_inner());
    serde_json::json!({
        "generation": generation,
        "attempts": c.attempts,
        "api_attempts": c.api_attempts,
        "paginated_api_attempts": c.paginated_api_attempts,
        "completed": c.completed,
        "spawned": c.spawned,
        "failed": c.failed,
        "pagination": {
            "parsed_streams": c.parsed_streams,
            "parsed_page_documents": c.parsed_page_documents,
            "rejected_streams": c.rejected_streams,
        },
    })
}

pub async fn gh(a: &[&str], t: u64) -> Result<String, String> {
    gh_input(a, t, None).await
}

pub async fn gh_input(a: &[&str], t: u64, input: Option<String>) -> Result<String, String> {
    gh_input_with_spawn(a, t, input)
        .await
        .map_err(|(message, _)| message)
}

/// An error includes whether a process started; only false permits a safe retry.
pub async fn gh_input_with_spawn(
    a: &[&str],
    t: u64,
    input: Option<String>,
) -> Result<String, (String, bool)> {
    #[cfg(test)]
    if let Some(response) = crate::pipe::private_flow::cli(a, input.as_deref()) {
        return response;
    }
    gh_counters()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .begin(a);
    let v: Vec<String> = a.iter().map(|x| x.to_string()).collect();
    let private = std::env::var_os("APOLLO_OFFICE_PRIVATE_INSTALLATION").is_some();
    let mut env = vec![
        ("GH_PROMPT_DISABLED".into(), "1".into()),
        ("NO_COLOR".into(), "1".into()),
    ];
    if private {
        env.push(("GH_HOST".into(), "github.com".into()));
        for key in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_CONFIG_DIR",
            "XDG_CONFIG_HOME",
        ] {
            if let Some(value) = std::env::var_os(key) {
                env.push((
                    key.into(),
                    value
                        .into_string()
                        .map_err(|_| ("invalid GitHub CLI configuration".to_string(), false))?,
                ));
            }
        }
    }
    let Some(program) = HostTool::Gh.resolve(private) else {
        gh_counters()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .finish(false, false);
        return Err(("GitHub CLI unavailable".into(), false));
    };
    let (r, started) = run_with_spawn_priority(
        &program,
        &v,
        Rq {
            i: input,
            t,
            private_helper: private,
            strip_provider_secrets: true,
            env,
            keep: true,
            ..Default::default()
        },
        false,
        true,
    )
    .await;
    gh_counters()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .finish(started, r.c == 0);
    if r.c != 0 {
        return Err((
            format!(
                "gh {}: {}",
                a.iter().take(3).cloned().collect::<Vec<_>>().join(" "),
                if r.e.trim().is_empty() {
                    r.o.trim()
                } else {
                    r.e.trim()
                }
            )
            .chars()
            .take(400)
            .collect(),
            started,
        ));
    }
    Ok(r.o)
}

// Remote observations must not silently let the last duplicate object key
// decide a claim, check result or inventory. Preserve ordinary JSON values
// and the parser's nesting limit while rejecting ambiguity at every depth.
struct UniqueGhJson(Value);

impl<'de> serde::Deserialize<'de> for UniqueGhJson {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{Error, MapAccess, SeqAccess, Visitor};

        struct UniqueVisitor;
        impl<'de> Visitor<'de> for UniqueVisitor {
            type Value = UniqueGhJson;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("JSON without duplicate object keys")
            }

            fn visit_bool<E: Error>(self, value: bool) -> Result<Self::Value, E> {
                Ok(UniqueGhJson(Value::Bool(value)))
            }

            fn visit_i64<E: Error>(self, value: i64) -> Result<Self::Value, E> {
                Ok(UniqueGhJson(Value::from(value)))
            }

            fn visit_u64<E: Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(UniqueGhJson(Value::from(value)))
            }

            fn visit_f64<E: Error>(self, value: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(value)
                    .map(Value::Number)
                    .map(UniqueGhJson)
                    .ok_or_else(|| E::custom("invalid JSON number"))
            }

            fn visit_str<E: Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(UniqueGhJson(Value::String(value.to_owned())))
            }

            fn visit_string<E: Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(UniqueGhJson(Value::String(value)))
            }

            fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueGhJson(Value::Null))
            }

            fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueGhJson(Value::Null))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(UniqueGhJson(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(UniqueGhJson(Value::Array(values)))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut values = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if values.contains_key(&key) {
                        return Err(A::Error::custom("duplicate GitHub JSON object key"));
                    }
                    let UniqueGhJson(value) = map.next_value()?;
                    values.insert(key, value);
                }
                Ok(UniqueGhJson(Value::Object(values)))
            }
        }

        deserializer.deserialize_any(UniqueVisitor)
    }
}

fn parse_gh_json(output: &str) -> Result<Value, String> {
    if output.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str::<UniqueGhJson>(output)
        .map(|value| value.0)
        .map_err(|e| format!("gh json: {e}"))
}

pub async fn ghj(a: &[&str], t: u64) -> Result<Value, String> {
    let o = gh(a, t).await?;
    parse_gh_json(&o)
}

fn record_pagination<T>(result: Result<(T, u64), String>) -> Result<T, String> {
    gh_counters()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_pagination(result.as_ref().ok().map(|(_, pages)| *pages));
    result.map(|(value, _)| value)
}

pub async fn apip(p: &str) -> Result<Vec<Value>, String> {
    // --paginate emits a stream of JSON arrays on old and new gh versions.
    // --slurp is unavailable in the distro's installed gh 2.46.
    let o = gh(
        &[
            "api",
            "--paginate",
            "-H",
            "Accept: application/vnd.github+json",
            p,
        ],
        180,
    )
    .await?;
    record_pagination(api_pages(&o))
}

fn unique_ids(rows: &[Value]) -> Result<(), String> {
    let mut ids = std::collections::BTreeSet::new();
    for row in rows {
        let id = row["id"]
            .as_u64()
            .filter(|id| *id > 0)
            .ok_or("missing or invalid paginated row ID")?;
        if !ids.insert(id) {
            return Err("duplicate paginated row ID; inventory may have changed".into());
        }
    }
    Ok(())
}

/// For review and comment endpoints with numeric IDs, reject repeated rows.
pub async fn apip_unique(p: &str) -> Result<Vec<Value>, String> {
    let rows = apip(p).await?;
    unique_ids(&rows)?;
    Ok(rows)
}

/// Counted REST objects (check-runs and combined commit status) have a
/// different response shape from list endpoints. Every page must agree.
pub(crate) struct CountedPages<'a> {
    rows: Vec<Value>,
    page_count: u64,
    total: Option<u64>,
    state: Option<String>,
    field: &'a str,
    expected_sha: Option<&'a str>,
}

impl<'a> CountedPages<'a> {
    pub(crate) fn new(field: &'a str, expected_sha: Option<&'a str>) -> Self {
        Self {
            rows: Vec::new(),
            page_count: 0,
            total: None,
            state: None,
            field,
            expected_sha,
        }
    }

    pub(crate) fn push(&mut self, mut page: Value) -> Result<(), String> {
        self.page_count = self.page_count.saturating_add(1);
        let count = page["total_count"].as_u64().ok_or("missing total_count")?;
        if self.total.is_some_and(|prior| prior != count) {
            return Err("total_count changed during pagination".into());
        }
        self.total = Some(count);
        if let Some(sha) = self.expected_sha {
            if page["sha"] != sha {
                return Err("combined status SHA differs from requested SHA".into());
            }
            let value = page["state"]
                .as_str()
                .filter(|v| matches!(*v, "success" | "pending" | "failure"))
                .ok_or("invalid combined status")?;
            if self
                .state
                .as_ref()
                .is_some_and(|prior: &String| prior != value)
            {
                return Err("combined status changed during pagination".into());
            }
            self.state = Some(value.to_string());
        }
        let items = page
            .get_mut(self.field)
            .and_then(Value::as_array_mut)
            .ok_or("missing counted page rows")?;
        if items.is_empty() && (count != 0 || self.page_count > 1) {
            return Err("unexpected empty counted page".into());
        }
        self.rows.append(items);
        if self.rows.len() as u64 > count || self.rows.len() > 10_000 {
            return Err("counted page inventory exceeds safe bounds".into());
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<(Value, u64), String> {
        let Self {
            rows,
            page_count,
            total,
            state,
            field,
            ..
        } = self;
        let count = total.ok_or("empty counted page stream")?;
        unique_ids(&rows)?;
        if rows.len() as u64 != count {
            return Err("incomplete counted page inventory".into());
        }
        let mut result = serde_json::json!({"total_count":count});
        result[field] = Value::Array(rows);
        if let Some(value) = state {
            result["state"] = serde_json::json!(value);
        }
        Ok((result, page_count))
    }
}

fn counted_pages(
    output: &str,
    field: &str,
    expected_sha: Option<&str>,
) -> Result<(Value, u64), String> {
    let mut list = CountedPages::new(field, expected_sha);
    for page in serde_json::Deserializer::from_str(output).into_iter::<UniqueGhJson>() {
        let UniqueGhJson(page) = page.map_err(|e| format!("gh counted page JSON: {e}"))?;
        list.push(page)?;
    }
    list.finish()
}

pub async fn apip_counted(
    p: &str,
    field: &str,
    expected_sha: Option<&str>,
) -> Result<Value, String> {
    let o = gh(
        &[
            "api",
            "--paginate",
            "-H",
            "Accept: application/vnd.github+json",
            p,
        ],
        180,
    )
    .await?;
    record_pagination(counted_pages(&o, field, expected_sha))
}

fn api_pages(output: &str) -> Result<(Vec<Value>, u64), String> {
    if output.trim().is_empty() {
        return Err("gh paginated response is empty".into());
    }
    let mut rows = Vec::new();
    let mut page_count = 0u64;
    for page in serde_json::Deserializer::from_str(output).into_iter::<UniqueGhJson>() {
        let UniqueGhJson(page) = page.map_err(|e| format!("gh paginated json: {e}"))?;
        let Value::Array(items) = page else {
            return Err("gh paginated response must contain arrays".into());
        };
        rows.extend(items);
        page_count = page_count.saturating_add(1);
    }
    Ok((rows, page_count))
}

// owner/name with GitHub's allowed characters; rejects paths and queries.
pub(crate) fn valid_repo(repo: &str) -> bool {
    let parts: Vec<_> = repo.split('/').collect();
    parts.len() == 2
        && parts.iter().all(|s| {
            !s.is_empty()
                && *s != "."
                && *s != ".."
                && s.len() <= 100
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
}

#[cfg(test)]
mod t {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn batch_wrapper_preserves_rest_query_arguments() {
        let script =
            std::env::temp_dir().join(format!("apollo-batch-query-{}.cmd", rand::random::<u64>()));
        std::fs::write(&script, "@echo off\r\necho %1\r\n").unwrap();
        let endpoint = "repos/o/r/issues?state=open&sort=created&per_page=100";
        let output = cmd(script.to_str().unwrap(), &[endpoint.to_string()])
            .output()
            .await;
        let _ = std::fs::remove_file(script);
        let output = output.unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(endpoint),
            "{output:?}"
        );
    }

    #[test]
    fn streamed_build_has_all_checked_inputs_and_an_image_specific_identity() {
        use sha2::{Digest, Sha256};
        let recipe = worker_recipe();
        assert_eq!(
            recipe.matches("<<'APOLLO_WORKER_INPUT'").count(),
            WORKER_INPUTS.len()
        );
        assert!(!recipe.lines().any(|line| line == "DOCKERFILE"));
        for &(name, source) in WORKER_INPUTS {
            assert!(!source.contains('\r') && source.ends_with('\n'));
            assert!(!source.lines().any(|line| line == "APOLLO_WORKER_INPUT"));
            let digest = hex::encode(Sha256::digest(source.as_bytes()));
            let check = format!("echo '{digest}  {name}' | sha256sum -c -");
            assert_eq!(recipe.matches(&check).count(), 1);
            assert_eq!(
                recipe
                    .matches(&format!(" ./{name}\n{source}APOLLO_WORKER_INPUT\n"))
                    .count(),
                1
            );
            assert!(!recipe.contains(&format!("COPY --chown=65534:65534 {name} ")));
        }
        assert_eq!(
            im(),
            format!(
                "apollo-office-build:{}",
                &hex::encode(Sha256::digest(recipe.as_bytes()))[..10]
            )
        );
        for marker in [
            "cargo auditable build --frozen --release --manifest-path fnm/Cargo.toml",
            "cargo auditable build --frozen --release -p cargo --bin cargo",
            "cargo test --frozen -p cargo -p cargo-util --lib",
            "COPY --from=rustdist /usr/local/rustup/ /usr/local/rustup/",
            "readelf -d ../cargo-built > ../cargo.link",
            "grep -F 'Shared library: [libsqlite3.so.0]' ../cargo.link",
            "grep -F 'Shared library: [libcurl.so.4]' ../cargo.link",
            "cargo auditable build --frozen --release -p pnpm-cli",
            "LIBSQLITE3_SYS_USE_PKG_CONFIG=1",
            "readelf -d pnpm-built | grep -F 'Shared library: [libsqlite3.so.0]'",
            "install -m 755 /tmp/verified-node /usr/local/bin/node",
            "install -m 755 /tmp/cli/pnpm-built",
            "install -m 755 /tmp/cli/fnm-built",
            "ninja -C out/Release -j 4 node",
            "RUN --network=none <<'NODE_CHECK'",
            "RUN --network=none <<'RUST_COMPILE'",
        ] {
            assert!(recipe.contains(marker), "missing worker gate {marker}");
        }
    }

    #[test]
    fn worker_image_pins_all_bases_and_requires_complete_updates() {
        let mut lines = DF.lines();
        let frontend = lines.next().unwrap();
        assert_eq!(frontend, "# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183");
        assert_eq!(worker_recipe().lines().next(), Some(frontend));
        let base = lines.next().unwrap().strip_suffix(" AS sdk").unwrap();
        let digest = base
            .strip_prefix("FROM rust:1.100.1-slim-trixie@sha256:")
            .unwrap();
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(DF.contains("RUN apt-get -o APT::Update::Error-Mode=any update && apt-get upgrade -y --no-install-recommends && apt-get install"));
        assert!(DF.contains("test ! -e /usr/bin/ssh && test ! -e /usr/bin/wget"));
        assert!(!DF.contains("golang-go"));
        let go = DF
            .lines()
            .find_map(|line| line.strip_prefix("COPY --from=golang:1.27.5-trixie@sha256:"))
            .unwrap();
        let digest = go.strip_suffix(" /usr/local/go/ /usr/local/go/").unwrap();
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(!DF.contains("--allow-unauthenticated"));
        assert!(!DF.contains("--allow-insecure-repositories"));
        assert!(!DF.contains("--allow-untrusted"));
        assert!(DF.contains("RUN apk upgrade --no-cache && apk add --no-cache"));
        assert_eq!(
            DF.lines()
                .filter(|line| line.starts_with("FROM ") && line.contains('@'))
                .count(),
            3
        );
        for (prefix, name) in [
            ("FROM cgr.dev/chainguard/wolfi-base@sha256:", " AS worker"),
            ("FROM alpine:3.22@sha256:", " AS packages"),
        ] {
            let hash = DF
                .lines()
                .find_map(|line| line.strip_prefix(prefix))
                .unwrap()
                .strip_suffix(name)
                .unwrap();
            assert_eq!(hash.len(), 64);
            assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        assert!(DF.contains("COPY --from=xdosdk /xdo/ /opt/apollo-xdo/"));
        let (built, final_stage) = DF.split_once("\nFROM scratch\n").unwrap();
        assert!(built.contains("FROM patched AS verified\n"));
        let copy = final_stage.split_once("\nENV ").unwrap().0;
        assert_eq!(
            copy.split_whitespace()
                .filter(|word| *word != "\\")
                .collect::<Vec<_>>(),
            [
                "COPY",
                "--from=verified",
                "--exclude=dev/console",
                "--exclude=dev/null",
                "--exclude=dev/random",
                "--exclude=dev/urandom",
                "--exclude=dev/zero",
                "/",
                "/",
            ]
        );
        assert_eq!(final_stage.matches("COPY ").count(), 1);
        assert!(final_stage.contains("USER 65532:65532\n"));
        assert!(!final_stage.contains("RUN ") && !final_stage.contains("FROM "));
        assert!(DF.contains("cp -L /etc/debian_version"));
        assert!(DF.contains("dpkg-query -s \"$pkg\" >> \"$dest/var/lib/dpkg/status\""));
        assert!(DF.contains("dpkg-deb -f \"$1\" Version"));
        assert!(DF.contains("su-exec nobody xvfb-run -a /tmp/probe"));
    }

    #[test]
    fn worker_security_updates_are_scoped_and_tested_offline() {
        assert!(!DF.contains("backports install"));
        assert!(DF.contains("linux-headers=7.4-r0"));
        assert!(DF.contains("apk --no-network --no-cache info -v --installed"));
        assert!(DF.contains("test ! -s /tmp/privileged"));
        assert!(DF.contains("busybox --list"));
        assert!(DF.contains("chmod u-s,g-s /usr/libexec/Xorg.wrap"));
        let modules = DF
            .lines()
            .filter(|line| line.starts_with("fetch ") && !line.contains("https://"))
            .collect::<Vec<_>>();
        assert_eq!(modules.len(), 9);
        for line in &modules[..8] {
            let digest = line.split_whitespace().last().unwrap();
            assert_eq!(digest.len(), 128);
            assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        for marker in [
            "fetch glob 14.0.9 ",
            "fetch minimatch 11.0.27 ",
            "fetch postcss-selector-parser 7.1.8 ",
            "sha512sum -c -",
            "fetch \"@pnpm/exe.linux-$arch\"",
            "assert.deepEqual(actual.sort(), expected.sort())",
            "npm query '.workspace'",
            "npm pack --workspace alpha",
        ] {
            assert!(
                DF.contains(marker),
                "missing worker dependency check {marker}"
            );
        }
        assert!(DF.contains("https://registry.npmjs.org/tar/-/tar-8.1.12.tgz"));
        assert!(!DF.contains('\r'));
        assert!(DF.ends_with('\n'));
        let (_, migration) = DF.split_once("sha256sum -c - <<'HASHES'\n").unwrap();
        let (hashes, patch) = migration.split_once("\nHASHES\n").unwrap();
        let edits = patch.split_once("\nDIFF\n").unwrap().0;
        let files = edits
            .lines()
            .filter_map(|line| line.strip_prefix("+++ b/"))
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 12);
        for file in files {
            assert!(hashes.lines().any(|line| line.split_once("  ").is_some_and(
                |(hash, path)| {
                    path == file && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                }
            )));
        }
        assert!(patch.contains("patch --batch --forward --fuzz=0"));
        assert!(patch.contains("grep -q EINTEGRITY"));
        assert!(patch.contains("assert.rejects(run('bad')"));
        assert!(DF.contains("npm_config_offline=true"));
        assert!(DF.contains("npm ci --no-audit --ignore-scripts"));
        assert!(DF.contains("Invalid prompt context key"));
        assert!(DF.contains("compileFunction(source, names, { filename: file })"));
        assert!(DF.contains("const names = [...inputs, ...bindings]"));
        assert!(DF.contains("assert.throws(() => require.resolve('promzard')"));
        assert!(DF.contains("npm init -y --init-module=/tmp/init/custom.js"));
    }

    #[test]
    fn worker_checks_both_expat_abis_and_installed_security_fixes() {
        let (build, install) = DF.split_once("\nFROM tools AS patched\n").unwrap();
        let (bases, tools) = build.split_once("\nFROM worker AS tools\n").unwrap();
        assert!(bases.contains(" AS worker\n"));
        assert!(tools.contains("from=rusttools,source=/tmp/backport"));
        assert!(tools.contains("from=nodebuild,source=/tmp/backport/"));
        let (_, expat) = tools.split_once("\nFROM tools AS expatbuild\n").unwrap();
        let (expat, rest) = expat.split_once("\nFROM ").unwrap();
        assert!(rest.contains("FROM tools AS payload\n"));
        assert!(expat.contains("USER 65534:65534\nRUN --network=none"));
        assert!(expat.contains("patch --fuzz=0 --batch --forward -p1"));
        assert!(expat.contains("build-char/tests/runtests --verbose"));
        assert!(expat.contains("ctest --test-dir build-char --output-on-failure --no-tests=error"));
        assert!(expat.contains("for id in 1537 1535 1538 1542 1545"));
        for id in [
            "1537",
            "1535",
            "1538",
            "1542",
            "1545",
            "1531",
            "1534",
            "1543",
            "1555",
            "1554",
            "1558",
            "1582",
            "1575",
            "152923",
            "154741",
            "154740",
            "154739",
            "sql-64d79a59",
            "sql-72315111",
        ] {
            let hash = build
                .lines()
                .find_map(|line| line.split_once(&format!(" {id}.patch ")))
                .unwrap()
                .1;
            assert_eq!(hash.len(), 64);
            assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        assert!(expat.contains("lib/xmlparse.c\" | sha256sum -c -"));
        assert!(build.contains("abuild-keygen -an"));
        assert!(build.contains("type=tmpfs,target=/home/builder/.abuild"));
        let (_, regression) = build.split_once("FROM sqlbuild AS sqltests").unwrap();
        for marker in [
            "fts5prefix2-4-none-2",
            "fts5corruptB-4.1",
            "sessioncorrupt-1.2",
            "fts5aux-19.2",
            "fts5misc-34.9.2",
            "fts5corruptD-1.2",
            "test/c/unix-closerace1.c",
            "timeout 45 ./closerace",
            "grep -Fx \"$case_id... Ok\"",
        ] {
            assert!(regression.contains(marker), "missing SQLite proof {marker}");
        }
        assert!(install.contains("apk add --keys-dir /tmp/keys --no-cache --no-network"));
        assert!(install.contains("for name in expat expatw; do"));
        assert!(install.contains("diff -u expected actual"));
        for marker in [
            "XML_Parse64",
            "-DXML_UNICODE",
            "./narrow",
            "./wide",
            "libxml2-16=2.15.4-r6",
            "CVE-2026-6653 regression failed",
            "xorg-server=26.1.0-r0",
            "XkbGetMap",
            "XRecordQueryVersion",
            "XIQueryVersion",
            "sqlite-libs=3.55.0-r0",
            "select sqlite_source_id()",
            "ENABLE_SESSION",
            "from=sqltests,source=/tmp/backport/verified",
            "diff -u cli cli.after",
            "diff -u py py.after",
            "libsqlite3.a",
            "priority_queues_erase_if.cc",
            "ucnv_clone",
            "libicuuc.a",
            "only protocol screen zero",
            "python-3.13-base=3.13.18_git20261215-r0",
            "from=audit,source=/tmp/xml-build/result",
        ] {
            assert!(
                install.contains(marker),
                "missing installed-library check {marker}"
            );
        }
        assert!(!install.contains("--force"));
    }

    #[test]
    fn worker_image_uses_verified_node24_instead_of_debian_node20() {
        assert!(DF.contains("node-v24.24.0-linux-${node_arch}.tar.xz"));
        assert!(!DF.contains("nodejs npm"));
        assert!(DF.contains("sha256sum -c -"));
        assert!(DF.contains("tar -xJf /tmp/node.tar.xz --strip-components=1 -C /usr/local"));
        assert!(!DF.contains("ENV npm_config_cache="));
        assert!(DF.contains("amd64) node_arch=x64"));
        assert!(DF.contains("arm64) node_arch=arm64"));
        assert!(DF.contains("ppc64el) node_arch=ppc64le"));
        assert!(DF.contains("s390x) node_arch=s390x"));
    }

    #[test]
    fn cache_cleanup_only_targets_npm_downloads_after_limit() {
        let cmd = npm_cache_cleanup_cmd();
        assert_eq!(NPM_CACHE_LIMIT_KIB, 4 * 1024 * 1024);
        assert!(cmd.contains("cache='/var/cache/apollo-npm'"));
        assert!(cmd.contains("du -sk \"$cache\""));
        assert!(cmd.contains("npm_config_cache=\"$cache\" npm cache clean --force"));
        assert!(cmd.contains("rm -rf -- \"$cache/_npx\""));
        assert!(cmd.contains("measured=$(du -sk"));
        assert!(cmd.contains("-gt 4194304"));
        assert!(!cmd.contains("docker volume rm"));
        assert!(!cmd.contains("node_modules"));
    }

    #[cfg(unix)]
    #[test]
    fn npm_cache_cleanup_only_reports_success_after_bounded_npx_removal() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "apollo-npm-cleanup-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let cache = root.join("cache");
        let bin = root.join("bin");
        std::fs::create_dir_all(cache.join("_npx")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(cache.join("_npx/payload"), vec![0_u8; 256 * 1024]).unwrap();
        let npm = bin.join("npm");
        std::fs::write(&npm, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();

        let run = |limit| {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(npm_cache_cleanup_cmd_for(cache.to_str().unwrap(), limit))
                .env(
                    "PATH",
                    format!(
                        "{}:{}",
                        bin.display(),
                        std::env::var("PATH").unwrap_or_default()
                    ),
                )
                .output()
                .unwrap()
        };

        let below_limit = run(1024);
        assert!(below_limit.status.success());
        assert!(cache.join("_npx/payload").exists());
        assert!(!String::from_utf8_lossy(&below_limit.stdout).contains("npm cache cleaned"));

        let cleaned = run(64);
        assert!(cleaned.status.success(), "{cleaned:?}");
        assert!(!cache.join("_npx").exists());
        assert!(String::from_utf8_lossy(&cleaned.stdout).contains("npm cache cleaned"));

        std::fs::create_dir_all(cache.join("_npx")).unwrap();
        std::fs::write(cache.join("_npx/payload"), vec![0_u8; 256 * 1024]).unwrap();
        std::fs::write(&npm, "#!/bin/sh\nexit 4\n").unwrap();
        let failed = run(64);
        assert!(!failed.status.success());
        assert!(cache.join("_npx/payload").exists());
        assert!(!String::from_utf8_lossy(&failed.stdout).contains("npm cache cleaned"));
        // A producer can print a plausible size and still fail. Its exit
        // status must prevent deletion, not be hidden by awk's success.
        std::fs::write(&npm, "#!/bin/sh\nexit 0\n").unwrap();
        let du = bin.join("du");
        std::fs::write(&du, "#!/bin/sh\nprintf '99999\\t%s\\n' \"$2\"\nexit 1\n").unwrap();
        std::fs::set_permissions(&du, std::fs::Permissions::from_mode(0o755)).unwrap();
        let unavailable = run(64);
        assert!(!unavailable.status.success());
        assert!(cache.join("_npx/payload").exists());
        assert!(!String::from_utf8_lossy(&unavailable.stdout).contains("npm cache cleaned"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn npx_installs_are_ephemeral_and_downloads_survive_multiple_jobs() {
        let root = std::env::temp_dir().join(format!(
            "apollo-npm-isolation-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let downloads = root.join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let mut paths = Vec::new();
        for _ in 0..2 {
            let script = format!(
                "set -e; {}mkdir -p \"$npm_config_cache/_npx\"; \
                 echo tampered > \"$npm_config_cache/_npx/executable\"; \
                 echo cached > \"$npm_config_cache/_cacache/download\"; \
                 printf '%s\\n' \"$npm_config_cache\"",
                isolated_npm_cache_setup(downloads.to_str().unwrap())
            );
            let result = std::process::Command::new("bash")
                .arg("-c")
                .arg(script)
                .output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
            let path = std::path::PathBuf::from(String::from_utf8(result.stdout).unwrap().trim());
            assert!(!path.exists(), "the command's _npx tree must be removed");
            paths.push(path);
        }
        assert_ne!(paths[0], paths[1]);
        assert_eq!(
            std::fs::read_to_string(downloads.join("_cacache/download")).unwrap(),
            "cached\n"
        );
        assert!(!downloads.join("_npx").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn orphaned_npm_execution_caches_are_reclaimed_only_when_idle() {
        use std::os::fd::AsRawFd;

        let root = std::env::temp_dir().join(format!(
            "apollo-npm-orphan-test-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let stale = root.join("apollo-npm-abcdefgh");
        let active = root.join("apollo-npm-12345678");
        let unmarked = root.join("apollo-npm-nomarker");
        let unrelated = root.join("another-app-cache");
        for path in [&stale, &active, &unmarked, &unrelated] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(stale.join(".owner.lock"), "").unwrap();
        let held_lock = std::fs::File::create(active.join(".owner.lock")).unwrap();
        assert_eq!(
            unsafe { libc::flock(held_lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        for path in [&stale, &active, &unmarked] {
            assert!(std::process::Command::new("touch")
                .arg("-d")
                .arg("10 minutes ago")
                .arg(path)
                .status()
                .unwrap()
                .success());
        }
        let output = std::process::Command::new("bash")
            .arg("-c")
            .arg(npm_orphan_cleanup_cmd_for(root.to_str().unwrap()))
            .env("npm_config_cache", root.join("different-job"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(!stale.exists(), "unlocked stale cache may be removed");
        assert!(active.exists(), "a live lock must prevent cleanup");
        assert!(unmarked.exists(), "unmarked legacy roots must fail closed");
        assert!(unrelated.exists(), "unrelated /tmp entries are untouched");
        // A deletion error is not equivalent to a live lock. Force the
        // actual flock subprocess to invoke a failing rm executable.
        use std::os::unix::fs::PermissionsExt;
        let bin = root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(bin.join("rm"), "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(bin.join("rm"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir(&stale).unwrap();
        std::fs::write(stale.join(".owner.lock"), "").unwrap();
        assert!(std::process::Command::new("touch")
            .arg("-d")
            .arg("10 minutes ago")
            .arg(&stale)
            .status()
            .unwrap()
            .success());
        let output = std::process::Command::new("bash")
            .arg("-c")
            .arg(npm_orphan_cleanup_cmd_for(root.to_str().unwrap()))
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .output()
            .unwrap();
        assert!(!output.status.success(), "deletion error must be reported");
        assert!(stale.exists() && active.exists());
        unsafe { libc::flock(held_lock.as_raw_fd(), libc::LOCK_UN) };
        drop(held_lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn trust_tiers_select_machines_and_dedicated_containers() {
        let host = |dk: bool, trust: &str| Ho {
            id: "h".into(),
            ssh: String::new(),
            dk,
            ln: 1,
            ci: 1,
            gb: 50,
            on: true,
            no: Vec::new(),
            cpu: 0,
            trust: trust.into(),
        };
        assert!(accepts(&host(true, "any"), "trusted") && accepts(&host(true, "any"), "untrusted"));
        assert!(accepts(&host(false, "any"), "trusted"));
        assert!(
            !accepts(&host(false, "any"), "untrusted"),
            "untrusted code needs Docker isolation"
        );
        assert!(!accepts(&host(true, "trusted"), "untrusted"));
        assert!(!accepts(&host(true, "untrusted"), "trusted"));
        assert!(
            !accepts(&host(true, "invalid"), "trusted") && !accepts(&host(true, "any"), "other")
        );
        let a_name = untrusted_container("o/a");
        assert_eq!(a_name, untrusted_container("O/A"));
        assert_ne!(a_name, untrusted_container("o/b"));
        assert!(a_name.starts_with(&format!("{}-u-", ct())));
        let script = dkup_untrusted(&a_name, "o/a", 4);
        assert!(script.contains(&format!("-v {a_name}-work:/work ")));
        assert!(script.contains(&format!("-v {a_name}-cargo:/usr/local/cargo/registry ")));
        assert!(
            script.contains(&format!("-v {a_name}-npm:/var/cache/apollo-npm ")),
            "no cache is shared with other workers"
        );
        assert!(
            !script.contains(&format!("{}-work:", ct()))
                && !script.contains(&format!("{}-cargo:", ct()))
                && !script.contains("npm-downloads")
        );
        assert!(
            script.contains("docker rm -f")
                && script.contains(&q(&untrusted_identity(&a_name, "o/a"))),
            "existing containers are revalidated"
        );
        assert!(untrusted_identity(&a_name, "O/A")
            .contains("|untrusted|o/a|false|[\"ALL\"]|[\"no-new-privileges\"]|"));
        assert!(script.contains("docker image inspect -f"));
        assert!(script.contains(".HostConfig.PidMode"));
        assert!(script.contains(".HostConfig.DeviceRequests"));
        assert!(script.contains("docker volume inspect"));
        assert!(script.contains("docker rm -f \"$present\""));
        assert!(script.contains("docker start \"$present\""));
        assert!(script.contains("docker create --init"));
        assert!(!script.contains("docker run -d --init"));
        assert!(script.contains("printf 'container:%s"));
        assert!(
            script.contains("--cap-drop ALL")
                && script.contains("--security-opt no-new-privileges")
        );
        assert!(
            !script.contains("docker build"),
            "never builds an image from repository input"
        );
    }

    /// A failed inspection of an existing container must refuse the command,
    /// never let a later inspection reuse the container unvalidated.
    #[cfg(unix)]
    #[test]
    fn untrusted_container_is_never_reused_when_inspection_fails() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ao-dkup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("docker");
        // `image inspect` succeeds and the container is not paused; the
        // identity inspection fails with a transient error; any other
        // inspection would report a running container. Every call is logged.
        let log = dir.join("log");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho \"$@\" >> {log}\n\
                 case \"$1 $2\" in 'image inspect') echo sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa; exit 0;; 'ps -aq') echo bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb; exit 0;; esac\n\
                 if [ \"$1\" = inspect ]; then case \"$*\" in\n\
                 *State.Paused*) echo false;;\n\
                 *Config.Image*) echo 'error during connect' >&2; exit 1;;\n\
                 *) echo true;; esac; exit 0; fi\n\
                 exit 0\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let name = untrusted_container("o/a");
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(dkup_untrusted(&name, "o/a", 1))
            .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(out.status.code(), Some(7), "{stdout}\n{calls}");
        assert!(!stdout.contains("ok"));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("error during connect"),
            "the original Docker error is reported"
        );
        assert!(
            calls.lines().any(|l| l.contains("Config.Image")),
            "the identity inspection is the one that failed: {calls}"
        );
        assert!(
            !calls.contains("State.Running")
                && !calls
                    .lines()
                    .any(|l| ["start", "run", "create", "rm", "exec", "info"]
                        .iter()
                        .any(|op| l.starts_with(&format!("{op} ")))),
            "refused at the identity inspection, before any reuse: {calls}"
        );
    }

    #[tokio::test]
    async fn private_profile_never_falls_back_to_shared_or_native_execution() {
        let ((a, g), _) = crate::coordination::tests::two_installations();
        a.db.run("update rp set trust='trusted'", pa![]);
        a.db.run(
            "insert into hs(id,ssh,dk,raw,on_) values('local','',0,1,1)",
            pa![],
        );
        let mut h = ho(&a, "local").unwrap();
        assert!(accepts(&h, "trusted"));
        assert!(exec_target(&a, &h, Some(g.full.as_str().into()))
            .await
            .is_err());
        h.dk = true;
        // A Docker machine without an approved image must also fail.
        assert!(exec_target(&a, &h, Some(g.full.as_str().into()))
            .await
            .is_err());
        assert!(exec_target(&a, &h, None).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn untrusted_repository_code_never_runs_on_a_machine_that_cannot_isolate_it() {
        let db = crate::db::Db::mem();
        db.run(
            "insert into hs(id,ssh,dk,raw,on_) values('local','',0,1,1)",
            pa![],
        );
        db.run(
            "insert into rp(full,trust) values('o/trusted','trusted'),('o/untrusted','untrusted')",
            pa![],
        );
        let dir = std::env::temp_dir().join(format!(
            "apollo-trust-{}",
            hex::encode(rand::random::<[u8; 6]>())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let a = App::new(db, dir.clone(), 1, "apollo-office".into());
        let marker = |name: &str| dir.join(name);
        let run = |repo: &'static str, file: std::path::PathBuf| {
            let a = &a;
            async move { hx_repo(a, "local", repo, &format!("touch '{}'", file.display()), 30).await }
        };
        assert_eq!(run("o/trusted", marker("trusted")).await.c, 0);
        assert!(marker("trusted").exists());
        let refused = run("o/untrusted", marker("untrusted")).await;
        assert_eq!(refused.c, -1);
        assert!(
            refused.e.contains("does not accept untrusted"),
            "{}",
            refused.e
        );
        assert!(!marker("untrusted").exists(), "the command never ran");
        // Unknown repository or unreadable tier: refused, never the shared worker.
        assert_eq!(run("o/missing", marker("missing")).await.c, -1);
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table rp rename to unavailable_rp")
            .unwrap();
        assert_eq!(run("o/trusted", marker("unreadable")).await.c, -1);
        assert!(!marker("missing").exists() && !marker("unreadable").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    #[ignore = "explicit real Docker acceptance runs on the isolated daemon"]
    async fn real_docker_private_workers() {
        private::tests::real_docker_private_workers().await;
    }

    // Run only on an isolated, disposable Docker daemon (the hosted CI runner).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires disposable real Docker daemon"]
    async fn real_docker_untrusted_repositories_are_isolated() {
        let name = ct();
        assert!(name.starts_with("apollo-ci-"));
        assert_eq!(
            std::env::var("APOLLO_OFFICE_REAL_DOCKER").as_deref(),
            Ok("1")
        );
        let db = crate::db::Db::mem();
        db.run(
            "insert into hs(id,dk,on_,ln,ci) values('local',1,1,1,1)",
            pa![],
        );
        db.run("insert into rp(full,trust) values('o/trusted','trusted'),('o/a','untrusted'),('o/b','untrusted')", pa![]);
        let a = std::sync::Arc::new(App::new(
            db,
            std::env::temp_dir(),
            1,
            "apollo-office".into(),
        ));
        let host = ho(&a, "local").unwrap();
        ensure_configured(&a, &host).await.unwrap();
        let run = |repo: &'static str, script: &'static str| {
            let a = a.clone();
            async move {
                let out = hx_repo(&a, "local", repo, script, 300).await;
                assert_eq!(out.c, 0, "{repo}: {}", out.all());
                out.o.trim().to_string()
            }
        };
        run("o/trusted", "set -e; mkdir -p /work/o__trusted; echo secret > /work/o__trusted/secret; echo shared > /usr/local/cargo/registry/trusted-probe").await;
        // o/a: own checkout and registry; cannot see the trusted worker's.
        let seen = run("o/a", "set -e; mkdir -p /work/o__a; echo mine > /work/o__a/mark; echo poison > /usr/local/cargo/registry/poison; \
            ls /work; test ! -e /work/o__trusted/secret && echo no-trusted-checkout; test ! -e /usr/local/cargo/registry/trusted-probe && echo no-trusted-registry; \
            grep CapEff /proc/self/status; git --version >/dev/null && cargo --version >/dev/null && echo tools-ok; echo shared-ok > /var/cache/apollo-npm/apollo-isolation-probe").await;
        assert!(
            seen.contains("no-trusted-checkout") && seen.contains("no-trusted-registry"),
            "{seen}"
        );
        assert!(seen.contains("CapEff:\t0000000000000000"), "{seen}");
        assert!(seen.contains("tools-ok"), "{seen}");
        // o/b cannot see o/a's checkout nor its poisoned executable cache.
        let seen = run("o/b", "test ! -e /work/o__a/mark && echo no-a-checkout; test ! -e /usr/local/cargo/registry/poison && echo no-a-registry; test ! -e /var/cache/apollo-npm/apollo-isolation-probe && echo no-a-npm").await;
        assert!(
            seen.contains("no-a-checkout") && seen.contains("no-a-registry"),
            "{seen}"
        );
        assert!(
            seen.contains("no-a-npm"),
            "untrusted npm writes reach no other worker: {seen}"
        );
        // The shared trusted worker never sees untrusted state, npm included.
        let seen = run("o/trusted", "test ! -e /work/o__a/mark && test ! -e /usr/local/cargo/registry/poison && test ! -e /var/cache/apollo-npm/apollo-isolation-probe && echo trusted-clean").await;
        assert_eq!(seen, "trusted-clean");
        // Exercise the same maintenance executor with a small limit on the
        // disposable daemon. Checkout and another repository must survive.
        run("o/a", "mkdir -p /var/cache/apollo-npm/_npx; dd if=/dev/zero of=/var/cache/apollo-npm/_npx/payload bs=1024 count=512 2>/dev/null").await;
        let reservation = crate::pipe::IdleCacheGuard::claim_configured(&a, &host).unwrap();
        let maintenance = maintain_isolated_npm_caches_with_limit(&a, &host, 128).await;
        drop(reservation);
        assert_eq!(maintenance.c, 0, "{}", maintenance.all());
        assert!(maintenance.o.contains("npm cache cleaned"));
        run("o/a", "set -e; test ! -e /var/cache/apollo-npm/_npx; test -f /work/o__a/mark; test -f /usr/local/cargo/registry/poison").await;
        run(
            "o/b",
            "set -e; test ! -e /work/o__a/mark; test ! -e /usr/local/cargo/registry/poison",
        )
        .await;
        let missing = hraw(
            &host,
            &isolated_cache_maintenance_script("o/absent", 128),
            180,
        )
        .await;
        assert_eq!(missing.c, 0, "{}", missing.all());
        assert!(missing.o.trim().is_empty());
        // A container with otherwise correct labels/mounts but a host PID
        // namespace must not execute a repository command or maintenance.
        let a_name = untrusted_container("o/a");
        let tamper = hraw(&host, &format!(
            "docker rm -f {a_name} >/dev/null && docker run -d --init --name {a_name} --label apollo-office.trust=untrusted --label apollo-office.repo=o/a --cap-drop ALL --security-opt no-new-privileges --pid host --network bridge --ipc private --cgroupns private -v {a_name}-work:/work -v {a_name}-cargo:/usr/local/cargo/registry -v {a_name}-npm:/var/cache/apollo-npm {} sleep infinity >/dev/null && echo tampered", im()), 120).await;
        assert_eq!(tamper.o.trim(), "tampered", "{}", tamper.all());
        let refused = hraw(&host, &isolated_cache_maintenance_script("o/a", 128), 180).await;
        assert_ne!(refused.c, 0, "{}", refused.all());
        let before = hraw(
            &host,
            &format!("docker inspect -f '{{{{.Id}}}}' {a_name}"),
            30,
        )
        .await;
        run("o/a", "test -f /work/o__a/mark").await;
        let after = hraw(
            &host,
            &format!("docker inspect -f '{{{{.Id}}}}' {a_name}"),
            30,
        )
        .await;
        assert_eq!(before.c, 0);
        assert_eq!(after.c, 0);
        assert_ne!(before.o.trim(), after.o.trim());
        // A non-conforming existing container (here: the trusted checkout
        // volume mounted in) is replaced before the next command runs.
        let a_name = untrusted_container("o/a");
        let tamper = hraw(&host, &format!(
            "docker rm -f {a_name} >/dev/null && docker run -d --name {a_name} --label apollo-office.trust=untrusted --label apollo-office.repo=o/a -v {a_name}-work:/work -v {name}-work:/trusted {} sleep infinity >/dev/null && echo tampered", im()), 120).await;
        assert_eq!(tamper.o.trim(), "tampered", "{}", tamper.all());
        let refused = hraw(&host, &isolated_cache_maintenance_script("o/a", 128), 180).await;
        assert_ne!(refused.c, 0, "{}", refused.all());
        let seen = run("o/a", "test ! -e /trusted/o__trusted/secret && test -f /work/o__a/mark && grep CapEff /proc/self/status").await;
        assert!(
            seen.contains("CapEff:\t0000000000000000"),
            "replaced with its own volumes and restrictions: {seen}"
        );
    }

    // Run only on an isolated, disposable Docker daemon (the hosted CI runner).
    // Emit only fixed stage names and elapsed time outside libtest capture.
    // Keep successful fixture stdout and other diagnostics captured.
    // BuildKit plain progress is diagnostic evidence, not a proof of a
    // complete build. Retained stdout is bounded and may omit early stages.
    // Only fixed stage names and validated durations may leave capture.
    #[cfg(target_os = "linux")]
    fn ci_docker_build_stage(
        output: &str,
        description: &str,
    ) -> Option<(&'static str, Option<f64>)> {
        fn progress(line: &str) -> Option<(&str, &str)> {
            let (id, body) = line.strip_prefix('#')?.split_once(' ')?;
            if id.is_empty() || !id.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            Some((id, body))
        }
        let mut headers = output
            .lines()
            .filter_map(progress)
            .filter_map(|(id, body)| {
                let command = if body.starts_with('[') {
                    body.split_once("] ")?.1
                } else {
                    body
                };
                command.starts_with(description).then_some(id)
            });
        let id = headers.next()?;
        if headers.next().is_some() {
            return None;
        }
        let mut result = None;
        for (observed_id, body) in output.lines().filter_map(progress) {
            if observed_id != id {
                continue;
            }
            let observation = if body == "CACHED" {
                ("cached", None)
            } else if let Some(raw) = body.strip_prefix("DONE ") {
                let seconds = raw.strip_suffix('s')?.parse::<f64>().ok()?;
                if !seconds.is_finite()
                    || !(0.0..=WORKER_CONFIGURE_TIMEOUT_SECONDS as f64).contains(&seconds)
                {
                    return None;
                }
                ("done", Some(seconds))
            } else {
                continue;
            };
            if result.replace(observation).is_some() {
                return None;
            }
        }
        result
    }

    #[cfg(target_os = "linux")]
    pub(super) fn ci_docker_build_report(output: &str) {
        use std::io::Write as _;
        let stages = [
            (
                "base_metadata",
                "load metadata for docker.io/library/rust:1.100.1-slim-trixie",
            ),
            (
                "base_image",
                "FROM docker.io/library/rust:1.100.1-slim-trixie",
            ),
            (
                "apt_packages",
                "RUN apt-get -o APT::Update::Error-Mode=any update",
            ),
            ("node_npm", "RUN set -eux;"),
            ("fnm", "RUN set -eu;"),
            ("toolchains", "RUN rustup component add"),
            ("export_image", "exporting to image"),
        ];
        let mut stderr = std::io::stderr().lock();
        for (stage, description) in stages {
            match ci_docker_build_stage(output, description) {
                Some(("done", Some(seconds))) => {
                    let _ = writeln!(
                        stderr,
                        "CI Docker build stage={stage} outcome=done elapsed_seconds={seconds}"
                    );
                }
                Some(("cached", None)) => {
                    let _ = writeln!(stderr, "CI Docker build stage={stage} outcome=cached");
                }
                _ => {
                    let _ = writeln!(stderr, "CI Docker build stage={stage} outcome=unavailable");
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn docker_build_stage_evidence_requires_unique_header_and_terminal_result() {
        let output = "#2 [internal] load metadata for docker.io/library/rust:1.100.1-slim-trixie\n\
                      #2 DONE 1.2s\n\
                      #4 [2/6] RUN apt-get -o APT::Update::Error-Mode=any update && apt-get upgrade -y --no-install-recommends && apt-get install -y pkg-config\n\
                      #4 0.3 downloading packages\n\
                      #4 DONE 31.7s\n\
                      #5 [3/6] RUN set -eux; node\n\
                      #5 CACHED\n\
                      #8 exporting to image\n\
                      #8 DONE 2.4s\n";
        assert_eq!(
            ci_docker_build_stage(output, "RUN apt-get -o APT::Update::Error-Mode=any update"),
            Some(("done", Some(31.7)))
        );
        assert_eq!(
            ci_docker_build_stage(output, "RUN set -eux;"),
            Some(("cached", None))
        );
        assert_eq!(
            ci_docker_build_stage(output, "exporting to image"),
            Some(("done", Some(2.4)))
        );
        assert_eq!(ci_docker_build_stage(output, "RUN set -eu;"), None);
        for extra in [
            "#4 DONE 31.7s",
            "#4 CACHED",
            "#9 [2/6] RUN apt-get -o APT::Update::Error-Mode=any update && apt-get upgrade -y --no-install-recommends && apt-get install -y pkg-config",
        ] {
            assert_eq!(
                ci_docker_build_stage(
                    &format!("{output}{extra}"),
                    "RUN apt-get -o APT::Update::Error-Mode=any update"
                ),
                None
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn docker_build_stage_evidence_rejects_truncation_and_invalid_durations() {
        for terminal in ["", "DONE NaNs", "DONE -1s", "DONE 7201s", "DONE 2", "ERROR"] {
            let output = format!(
                "#3 [2/6] RUN apt-get -o APT::Update::Error-Mode=any update\n#3 {terminal}"
            );
            assert_eq!(
                ci_docker_build_stage(&output, "RUN apt-get -o APT::Update::Error-Mode=any update"),
                None
            );
        }
        assert_eq!(
            ci_docker_build_stage(
                "#3 [2/6] RUN apt-get update\n#3 DONE 7200s",
                "RUN apt-get update"
            ),
            Some(("done", Some(7200.0)))
        );
        assert_eq!(
            ci_docker_build_stage("#3 DONE 2s", "RUN apt-get update"),
            None
        );
        assert_eq!(
            ci_docker_build_stage(
                "#x [2/6] RUN apt-get update\n#x DONE 2s",
                "RUN apt-get update"
            ),
            None
        );
    }

    #[cfg(target_os = "linux")]
    fn ci_docker_timing(stage: &str, started: std::time::Instant) {
        use std::io::Write as _;
        let _ = writeln!(
            std::io::stderr().lock(),
            "CI Docker timing stage={stage} elapsed_ms={}",
            started.elapsed().as_millis()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires disposable real Docker daemon"]
    async fn real_docker_worker_lifecycle() {
        let name = ct();
        assert!(name.starts_with("apollo-ci-"));
        assert_eq!(
            std::env::var("APOLLO_OFFICE_REAL_DOCKER").as_deref(),
            Ok("1")
        );
        let db = crate::db::Db::mem();
        db.run(
            "insert into hs(id,dk,on_,ln,ci) values('local',1,1,1,1)",
            pa![],
        );
        let a = std::sync::Arc::new(App::new(
            db,
            std::env::temp_dir(),
            1,
            "apollo-office".into(),
        ));
        let host = ho(&a, "local").unwrap();
        let started = std::time::Instant::now();
        ensure_configured(&a, &host).await.unwrap();
        ci_docker_timing("initial_ensure", started);
        let started = std::time::Instant::now();
        let first = hx(
            &a,
            "local",
            "set -e; test $(node --version) = v24.24.0; test $(npm --version) = 12.2.3; test -L \"$npm_config_cache/_cacache\"; mkdir -p /work/smoke-node20 /work/smoke-default; echo alive > /work/smoke-sentinel; printf '%s' \"$npm_config_cache\"",
            120,
        )
        .await;
        ci_docker_timing("initial_probe", started);
        assert_eq!(first.c, 0, "{}", first.all());
        let cache = first.o.trim();
        assert!(cache.starts_with("/tmp/apollo-npm-"));
        let started = std::time::Instant::now();
        let next = hx(
            &a,
            "local",
            &format!("set -e; test ! -e '{}'; test -f /work/smoke-sentinel; test -L \"$npm_config_cache/_cacache\"; fnm install 20.19.0; echo 20.19.0 > /work/smoke-node20/.node-version; cd /work/smoke-node20; test $(node --version) = v20.19.0; cd /work/smoke-default; test $(node --version) = v24.24.0",cache),
            300,
        )
        .await;
        ci_docker_timing("node20_cache", started);
        assert_eq!(next.c, 0, "{}", next.all());
        let started = std::time::Instant::now();
        let pause = hraw(&host, &format!("docker pause {name}"), 30).await;
        assert_eq!(pause.c, 0, "{}", pause.all());
        assert!(ensure_configured(&a, &host).await.is_err());
        ci_docker_timing("pause_rejection", started);
        let started = std::time::Instant::now();
        let unpause = hraw(&host, &format!("docker unpause {name}"), 30).await;
        assert_eq!(unpause.c, 0, "{}", unpause.all());
        ci_docker_timing("unpause", started);
        let started = std::time::Instant::now();
        let stop = hraw(&host, &format!("docker stop {name}"), 60).await;
        assert_eq!(stop.c, 0, "{}", stop.all());
        ci_docker_timing("stop", started);
        let started = std::time::Instant::now();
        ensure_configured(&a, &host).await.unwrap();
        ci_docker_timing("restart_ensure", started);
        let started = std::time::Instant::now();
        let resumed = hx(
            &a,
            "local",
            "set -e; test $(cat /work/smoke-sentinel) = alive; cd /work/smoke-default; test $(node --version) = v24.24.0",
            60,
        )
        .await;
        ci_docker_timing("resumed_probe", started);
        assert_eq!(resumed.c, 0, "{}", resumed.all());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires disposable loopback SSH server"]
    async fn real_ssh_worker_transport() {
        assert_eq!(std::env::var("APOLLO_OFFICE_REAL_SSH").as_deref(), Ok("1"));
        let db = crate::db::Db::mem();
        db.run(
            "insert into hs(id,ssh,dk,on_,ln,ci) values('ssh-ci','apollo-ci-ssh',0,1,1,1)",
            pa![],
        );
        let a = std::sync::Arc::new(App::new(
            db,
            std::env::temp_dir(),
            1,
            "apollo-office".into(),
        ));
        let host = ho(&a, "ssh-ci").unwrap();
        assert!(std::env::var_os("SSH_AUTH_SOCK").is_some());
        assert!(std::env::var_os("APOLLO_FIXTURE_API_KEY").is_some());
        let probe = hraw(
            &host,
            "set -e; test -z \"$SSH_AUTH_SOCK\"; test -z \"$APOLLO_FIXTURE_API_KEY\"; printf '%s' ssh-ok",
            30,
        )
        .await;
        assert_eq!(probe.c, 0, "{}", probe.all());
        assert_eq!(probe.o, "ssh-ok");
        let streamed = hx(
            &a,
            "ssh-ci",
            &format!(": '{}'\nprintf '%s' stream-ok", "a".repeat(200_000)),
            60,
        )
        .await;
        assert_eq!(streamed.c, 0, "{}", streamed.all());
        assert_eq!(streamed.o, "stream-ok");
        let failed = hx(&a, "ssh-ci", "printf '%s' fixture-error >&2; exit 23", 30).await;
        assert_eq!(failed.c, 23, "{}", failed.all());
        assert!(failed.e.contains("fixture-error"));
        // F12.2 credentials: the fixture forwards NPM_TOKEN through SendEnv
        // (positive control in the workflow); neither transport passes it on.
        assert!(std::env::var_os("NPM_TOKEN").is_some());
        let creds = "test -z \"${NPM_TOKEN:-}\" && test -z \"${SSH_AUTH_SOCK:-}\" && test -z \"${APOLLO_FIXTURE_API_KEY:-}\" && printf clean";
        assert_eq!(hraw(&host, creds, 30).await.o, "clean");
        assert_eq!(hx(&a, "ssh-ci", creds, 30).await.o, "clean");
        // F12.2 transport loss: the remote job must not outlive its channel,
        // whether the multiplexed connection drops or the local command is
        // cancelled. The loopback server shares this filesystem and PID space.
        let control = format!(
            "ControlPath={}/.ssh/cm-ao-%r@%h:%p",
            std::env::var("APOLLO_OFFICE_SSH_CONTROL_DIR").unwrap()
        );
        for scenario in ["connection-lost", "cancelled"] {
            let dir = std::env::temp_dir().join(format!(
                "apollo-ssh-transport-{scenario}-{}",
                rand::random::<u64>()
            ));
            std::fs::create_dir(&dir).unwrap();
            let script = format!(
                "echo $$ > '{d}/job.tmp' && mv '{d}/job.tmp' '{d}/job.pid'; sleep 300 & echo $! > '{d}/child.tmp' && mv '{d}/child.tmp' '{d}/child.pid'; wait; touch '{d}/finished'",
                d = dir.display()
            );
            let job = {
                let a = a.clone();
                tokio::spawn(async move { hx(&a, "ssh-ci", &script, 600).await })
            };
            let pids = wait_for_pids(&dir).await;
            if scenario == "connection-lost" {
                let exit = std::process::Command::new("ssh")
                    .args(["-o", &control, "-O", "exit", "apollo-ci-ssh"])
                    .output()
                    .unwrap();
                assert!(exit.status.success(), "{exit:?}");
                let out = tokio::time::timeout(std::time::Duration::from_secs(90), job)
                    .await
                    .expect("local command must end when the transport is lost")
                    .unwrap();
                assert_ne!(out.c, 0, "{}", out.all());
            } else {
                job.abort();
                assert!(job.await.unwrap_err().is_cancelled());
            }
            wait_until_gone(&pids, scenario).await;
            assert!(!dir.join("finished").exists(), "{scenario}");
            std::fs::remove_dir_all(dir).unwrap();
        }
        // Positive control: a new channel works after both losses.
        assert_eq!(
            hx(&a, "ssh-ci", "printf '%s' reconnected", 60).await.o,
            "reconnected"
        );
    }

    #[cfg(target_os = "linux")]
    fn real_docker_app(repos: &str) -> std::sync::Arc<App> {
        assert!(ct().starts_with("apollo-ci-"));
        assert_eq!(
            std::env::var("APOLLO_OFFICE_REAL_DOCKER").as_deref(),
            Ok("1")
        );
        let db = crate::db::Db::mem();
        db.run(
            "insert into hs(id,dk,on_,ln,ci) values('local',1,1,1,1)",
            pa![],
        );
        db.run(&format!("insert into rp(full,trust) values{repos}"), pa![]);
        std::sync::Arc::new(App::new(
            db,
            std::env::temp_dir(),
            1,
            "apollo-office".into(),
        ))
    }

    #[cfg(target_os = "linux")]
    async fn docker_field(host: &Ho, container: &str, format: &str) -> String {
        let out = hraw(
            host,
            &format!("docker inspect -f {} {container}", q(format)),
            30,
        )
        .await;
        assert_eq!(out.c, 0, "{}", out.all());
        out.o.trim().to_string()
    }

    // F12.2 migration: a worker image change (here the previous image under
    // another tag, a container without --init and a repository container from
    // the old image) replaces the containers and keeps every volume intact.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires disposable real Docker daemon"]
    async fn real_docker_image_migration_preserves_worker_data() {
        let name = ct();
        let a = real_docker_app("('o/trusted','trusted'),('o/a','untrusted')");
        let host = ho(&a, "local").unwrap();
        ensure_configured(&a, &host).await.unwrap();
        let run = |repo: &'static str, script: String| {
            let a = a.clone();
            async move {
                let out = hx_repo(&a, "local", repo, &script, 300).await;
                assert_eq!(out.c, 0, "{repo}: {}", out.all());
                out.o.trim().to_string()
            }
        };
        let seed = |dir: &str, tag: &str| {
            format!("set -e; mkdir -p /work/{dir}/.git /var/cache/apollo-npm/_cacache; echo {tag} > /work/{dir}/.git/state; echo {tag} > /usr/local/cargo/registry/migration-probe; echo {tag} > /var/cache/apollo-npm/_cacache/migration-probe")
        };
        let check = |dir: &str, tag: &str| {
            format!("set -e; test \"$(cat /work/{dir}/.git/state)\" = {tag}; test \"$(cat /usr/local/cargo/registry/migration-probe)\" = {tag}; test \"$(cat /var/cache/apollo-npm/_cacache/migration-probe)\" = {tag}; echo intact")
        };
        run("o/trusted", seed("o__trusted", "trusted-v1")).await;
        run("o/a", seed("o__a", "untrusted-v1")).await;
        let a_name = untrusted_container("o/a");
        let legacy = "apollo-office-build:0000000000";
        assert_ne!(legacy, im());
        let downgrade = hraw(&host, &format!(
            "set -e; docker tag {im} {legacy}; \
             docker rm -f {name} >/dev/null; \
             docker run -d --name {name} -v {name}-work:/work -v {name}-cargo:/usr/local/cargo/registry -v {name}-npm-downloads:/var/cache/apollo-npm {legacy} sleep infinity >/dev/null; \
             docker rm -f {a_name} >/dev/null; \
             docker run -d --name {a_name} --label apollo-office.trust=untrusted --label apollo-office.repo=o/a --cap-drop ALL --security-opt no-new-privileges -v {a_name}-work:/work -v {a_name}-cargo:/usr/local/cargo/registry -v {a_name}-npm:/var/cache/apollo-npm {legacy} sleep infinity >/dev/null; \
             echo legacy", im = im()), 120).await;
        assert_eq!(downgrade.o.trim(), "legacy", "{}", downgrade.all());
        assert_eq!(
            docker_field(&host, &name, "{{.Config.Image}}").await,
            legacy
        );
        // Docker reports an unset init flag as `<nil>`; dkup treats both
        // `<nil>` and `false` as a legacy container.
        assert!(matches!(
            docker_field(&host, &name, "{{.HostConfig.Init}}")
                .await
                .as_str(),
            "false" | "<nil>"
        ));
        let shared_before = docker_field(&host, &name, "{{.Id}}").await;
        let isolated_before = docker_field(&host, &a_name, "{{.Id}}").await;
        // The shared worker migrates on the next configuration.
        ensure_configured(&a, &host).await.unwrap();
        assert_ne!(docker_field(&host, &name, "{{.Id}}").await, shared_before);
        assert_eq!(docker_field(&host, &name, "{{.Config.Image}}").await, im());
        assert_eq!(
            docker_field(&host, &name, "{{.HostConfig.Init}}").await,
            "true"
        );
        let tags = hraw(
            &host,
            "docker images apollo-office-build --format '{{.Repository}}:{{.Tag}}'",
            30,
        )
        .await;
        assert_eq!(tags.o.trim(), im(), "previous worker image tag removed");
        assert_eq!(
            run("o/trusted", check("o__trusted", "trusted-v1")).await,
            "intact"
        );
        // The repository container migrates before its next command runs,
        // with its own volumes and restrictions.
        assert_eq!(run("o/a", check("o__a", "untrusted-v1")).await, "intact");
        assert_ne!(
            docker_field(&host, &a_name, "{{.Id}}").await,
            isolated_before
        );
        assert_eq!(
            docker_field(&host, &a_name, "{{.Config.Image}}").await,
            im()
        );
        let seen = run(
            "o/a",
            "grep CapEff /proc/self/status; test ! -e /work/o__trusted && echo own-checkout".into(),
        )
        .await;
        assert!(
            seen.contains("CapEff:\t0000000000000000") && seen.contains("own-checkout"),
            "{seen}"
        );
        // No volume was recreated or emptied by the migration.
        let volumes = hraw(
            &host,
            &format!("docker volume ls -q --filter name=^{name}"),
            30,
        )
        .await;
        for volume in [
            format!("{name}-work"),
            format!("{name}-cargo"),
            format!("{name}-npm-downloads"),
            format!("{a_name}-work"),
            format!("{a_name}-cargo"),
            format!("{a_name}-npm"),
        ] {
            assert!(
                volumes.o.lines().any(|line| line == volume),
                "{volume}: {}",
                volumes.all()
            );
        }
    }

    // F12.2 credentials and transport: synthetic secrets exported by the CI
    // step never reach a worker, and a job stops when its `docker exec`
    // attachment is cancelled instead of running on inside the container.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires disposable real Docker daemon"]
    async fn real_docker_jobs_get_no_credentials_and_stop_with_their_transport() {
        const SECRETS: [&str; 5] = [
            "GH_TOKEN",
            "NPM_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "OPENAI_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
        ];
        for secret in SECRETS {
            assert!(
                std::env::var(secret).is_ok_and(|v| v.starts_with("apollo-synthetic-")),
                "{secret} must be a synthetic CI value"
            );
        }
        let name = ct();
        let a = real_docker_app("('o/trusted','trusted'),('o/a','untrusted')");
        let host = ho(&a, "local").unwrap();
        ensure_configured(&a, &host).await.unwrap();
        let a_name = untrusted_container("o/a");
        for repo in ["o/trusted", "o/a"] {
            let out = hx_repo(
                &a,
                "local",
                repo,
                "env; cat /proc/1/environ | tr '\\0' '\\n'",
                120,
            )
            .await;
            assert_eq!(out.c, 0, "{repo}: {}", out.all());
            assert!(
                !out.o.contains("apollo-synthetic-"),
                "{repo}: credential reached the worker"
            );
            for secret in SECRETS {
                assert!(
                    !out.o
                        .lines()
                        .any(|line| line.starts_with(&format!("{secret}="))),
                    "{repo}: {secret}"
                );
            }
        }
        for container in [&name, &a_name] {
            let env = docker_field(&host, container, "{{json .Config.Env}}").await;
            assert!(!env.contains("apollo-synthetic-"), "{container}: {env}");
        }
        for repo in ["o/trusted", "o/a"] {
            let started = hx_repo(
                &a,
                "local",
                repo,
                "rm -rf /tmp/apollo-transport && mkdir /tmp/apollo-transport && echo ready",
                60,
            )
            .await;
            assert_eq!(started.o.trim(), "ready", "{}", started.all());
            let job = {
                let a = a.clone();
                tokio::spawn(async move {
                    hx_repo(&a, "local", repo, "echo $$ > /tmp/apollo-transport/job.tmp && mv /tmp/apollo-transport/job.tmp /tmp/apollo-transport/job.pid; sleep 300 & echo $! > /tmp/apollo-transport/child.tmp && mv /tmp/apollo-transport/child.tmp /tmp/apollo-transport/child.pid; wait; touch /tmp/apollo-transport/finished", 600).await
                })
            };
            let target = if repo == "o/a" {
                a_name.clone()
            } else {
                name.clone()
            };
            let mut pids = String::new();
            for _ in 0..300 {
                let out = hraw(&host, &format!("docker exec {target} sh -c 'cat /tmp/apollo-transport/job.pid /tmp/apollo-transport/child.pid 2>/dev/null'"), 30).await;
                if out.o.lines().count() == 2 {
                    pids = out.o.split_whitespace().collect::<Vec<_>>().join(" ");
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            assert!(!pids.is_empty(), "{repo}: job did not start");
            job.abort();
            assert!(job.await.unwrap_err().is_cancelled());
            let alive = format!("for p in {pids}; do if [ -e /proc/$p ] && ! grep -q '^State:[[:space:]]*Z' /proc/$p/status 2>/dev/null; then echo $p; fi; done");
            let mut remaining = String::from("unchecked");
            for _ in 0..300 {
                let out = hraw(
                    &host,
                    &format!("docker exec {target} sh -c {}", q(&alive)),
                    30,
                )
                .await;
                assert_eq!(out.c, 0, "{}", out.all());
                remaining = out.o.trim().to_string();
                if remaining.is_empty() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            assert!(
                remaining.is_empty(),
                "{repo}: {remaining} outlived the cancelled exec"
            );
            let finished = hraw(
                &host,
                &format!("docker exec {target} test -e /tmp/apollo-transport/finished"),
                30,
            )
            .await;
            assert_ne!(finished.c, 0, "{repo}: job must not have completed");
        }
    }

    #[cfg(target_os = "linux")]
    fn local_process_alive(pid: u32) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            // A zombie has already terminated; only its exit status remains.
            Ok(stat) => stat
                .rsplit_once(") ")
                .is_some_and(|(_, rest)| !rest.starts_with('Z')),
            Err(_) => false,
        }
    }

    #[cfg(target_os = "linux")]
    async fn wait_for_pids(dir: &std::path::Path) -> Vec<u32> {
        for _ in 0..600 {
            let read = |name: &str| match std::fs::read_to_string(dir.join(name)) {
                Ok(value) => {
                    let pid = value.trim().parse::<u32>().expect("invalid PID marker");
                    assert!(pid > 0, "invalid zero PID marker");
                    Some(pid)
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => panic!("cannot read PID marker {name}: {error}"),
            };
            if let (Some(job), Some(child)) = (read("job.pid"), read("child.pid")) {
                assert!(local_process_alive(job) && local_process_alive(child));
                return vec![job, child];
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("job did not start in {}", dir.display());
    }

    #[cfg(target_os = "linux")]
    async fn wait_until_gone(pids: &[u32], scenario: &str) {
        // The watchdog signals at once; GNU timeout escalates to SIGKILL
        // after 5 s. Allow scheduling slack, never an unbounded wait.
        for _ in 0..300 {
            if !pids.iter().any(|pid| local_process_alive(*pid)) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let states: Vec<String> = pids
            .iter()
            .map(|pid| std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default())
            .collect();
        panic!("{scenario}: job processes {pids:?} outlived their transport: {states:?}");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn native_linux_worker_cancellation_stops_nested_timeout_groups() {
        assert!(
            linux_session_cleanup_available(),
            "Linux cancellation regression requires procfs and pidfd support"
        );
        let gnu = std::process::Command::new("timeout")
            .arg("--version")
            .output()
            .unwrap();
        assert!(gnu.status.success());
        assert!(String::from_utf8_lossy(&gnu.stdout).contains("coreutils"));
        let dir =
            std::env::temp_dir().join(format!("apollo-native-cancel-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let cleanup = crate::test_support::TempDirGuard::new(dir.clone());
        let mut unrelated = tokio::process::Command::new("sleep")
            .arg("120")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let nested = format!(
            "set -e; cd {}; echo $BASHPID > job.tmp; mv job.tmp job.pid; trap '' TERM; sleep 120 & echo $! > child.tmp; mv child.tmp child.pid; wait",
            q(&dir.display().to_string())
        );
        let script = format!(
            "{PRE}{}",
            supervised_job(&format!("to 120 bash -c {}", q(&nested)), 120)
        );
        let program = bash();
        let args = ["-s".into()];
        let mut running = Box::pin(run_with_spawn_priority(
            &program,
            &args,
            Rq {
                i: Some(script),
                t: 120,
                hold_stdin: true,
                ..Default::default()
            },
            true,
            false,
        ));
        let pids = tokio::select! {
            _ = &mut running => panic!("worker ended before nested command started"),
            pids = wait_for_pids(&dir) => pids,
        };
        let session = linux_session_stat(pids[0]).unwrap().0;
        assert_ne!(session, linux_session_stat(std::process::id()).unwrap().0);
        assert!(pids
            .iter()
            .all(|pid| linux_session_stat(*pid) == Some((session, true))));
        assert_ne!(unsafe { libc::getpgid(pids[0] as i32) }, session as i32);
        let handles: Vec<_> = pids.iter().map(|pid| linux_pidfd(*pid).unwrap()).collect();
        drop(running);
        let stopped = tokio::time::timeout(Duration::from_secs(5), async {
            while pids.iter().any(|pid| local_process_alive(*pid)) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .is_ok();
        if !stopped {
            // Preserve a failing regression, but clean only the observed
            // fixture processes before the test reports the failure.
            for fd in &handles {
                let _ = linux_pidfd_signal(fd, libc::SIGKILL);
            }
        }
        assert!(stopped, "nested timeout commands survived cancellation");
        assert!(unrelated.try_wait().unwrap().is_none());
        unrelated.kill().await.unwrap();
        cleanup.cleanup().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn supervised_jobs_end_when_their_transport_closes_stdin() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let gnu_timeout = std::process::Command::new("timeout")
            .arg("--version")
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("coreutils"));
        // Positive control: with stdin held open the job's output and exit
        // status are unchanged, and the command ends on its own.
        let done = run(
            &bash(),
            &["-s".into()],
            Rq {
                i: Some(format!(
                    "{PRE}{}",
                    supervised_job("printf kept; exit 23", 30)
                )),
                t: 30,
                hold_stdin: true,
                ..Default::default()
            },
        )
        .await;
        assert_eq!((done.c, done.o.as_str()), (23, "kept"), "{}", done.all());
        let mut cases = vec![("plain", "sleep 300 & echo $! > child; wait")];
        if gnu_timeout {
            // TERM ignored everywhere: only the SIGKILL escalation ends it.
            cases.push((
                "ignores-term",
                "trap '' TERM; sleep 300 & echo $! > child; while :; do sleep 1; done",
            ));
        }
        for (name, body) in cases {
            let dir = std::env::temp_dir().join(format!(
                "apollo-supervised-{name}-{}",
                rand::random::<u64>()
            ));
            std::fs::create_dir(&dir).unwrap();
            let script = format!(
                "cd '{}' && echo $$ > job.tmp && mv job.tmp job.pid; {}",
                dir.display(),
                body.replace("> child;", "> child.tmp && mv child.tmp child.pid;")
            );
            let mut child = tokio::process::Command::new(bash())
                .arg("-s")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin
                .write_all(format!("{PRE}{}", supervised_job(&script, 300)).as_bytes())
                .await
                .unwrap();
            stdin.flush().await.unwrap();
            let pids = wait_for_pids(&dir).await;
            // Still running while the transport is open.
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            assert!(pids.iter().all(|pid| local_process_alive(*pid)), "{name}");
            drop(stdin);
            let status = tokio::time::timeout(std::time::Duration::from_secs(30), child.wait())
                .await
                .expect("the supervising shell must end after EOF")
                .unwrap();
            assert!(!status.success(), "{name}");
            wait_until_gone(&pids, name).await;
            let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
            assert!(lines.next_line().await.unwrap().is_none(), "{name}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn job_commands_run_at_low_priority_with_or_without_a_cpu_ceiling() {
        assert!(!jobs_env(0, 2).contains("CARGO_BUILD_JOBS"));
        assert!(jobs_env(8, 2).starts_with("export CARGO_BUILD_JOBS=4 "));
        assert!(jobs_env(1, 4).contains("CARGO_BUILD_JOBS=1 "));
        for cpu in [0, 8] {
            let script = format!("{}ps -o ni= -p $$", jobs_env(cpu, 2));
            let out = std::process::Command::new("bash")
                .arg("-c")
                .arg(&script)
                .output()
                .unwrap();
            let nice: i64 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
            assert_eq!(nice, 19, "cpu={cpu}");
            // Best effort: IO priority is verified only where ionice exists
            // (Linux); elsewhere the command is skipped and CPU niceness holds.
            let io = std::process::Command::new("bash")
                .arg("-c")
                .arg(format!(
                    "{}command -v ionice >/dev/null && ionice -p $$",
                    jobs_env(cpu, 2)
                ))
                .output()
                .unwrap();
            if io.status.success() {
                assert_eq!(
                    String::from_utf8_lossy(&io.stdout).trim(),
                    "idle",
                    "cpu={cpu}"
                );
            }
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn native_worker_starts_with_below_normal_priority() {
        let (out, started) = run_with_spawn_priority(
            "powershell.exe",
            &[
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                "(Get-Process -Id $PID).PriorityClass.ToString()".into(),
            ],
            Rq::default(),
            true,
            false,
        )
        .await;
        assert!(started);
        assert_eq!(out.c, 0, "{}", out.all());
        assert_eq!(out.o.trim(), "BelowNormal");
    }

    #[cfg(unix)]
    #[test]
    fn unavailable_priority_is_diagnostic_not_a_false_success() {
        let output = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!(
                "renice() {{ return 1; }}; ionice() {{ return 1; }}; {}echo job",
                jobs_env(0, 1)
            ))
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "job");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("CPU priority could not be confirmed"));
        assert!(stderr.contains("IO priority could not be confirmed"));
    }

    #[test]
    fn priority_diagnostics_do_not_turn_silent_worker_failure_into_job_error() {
        let marker = "APOLLO_PRIORITY_fixture:";
        let mut out = Out {
            c: 1,
            e: format!("{marker} CPU priority could not be confirmed\n{marker} IO priority could not be confirmed\n"),
            ..Out::default()
        };
        separate_priority_diagnostics(&mut out, marker, "fixture");
        assert_eq!(out.c, 1);
        assert!(out.all().trim().is_empty());
        out.e = format!("{marker} IO priority could not be confirmed\nfatal: bad revision\n");
        separate_priority_diagnostics(&mut out, marker, "fixture");
        assert_eq!(out.e, "fatal: bad revision\n");
        out.e = "APOLLO_PRIORITY_other: IO priority could not be confirmed\n".into();
        separate_priority_diagnostics(&mut out, marker, "fixture");
        assert!(!out.e.is_empty());
    }

    #[test]
    fn docker_cpu_cap_respects_daemon_ceiling() {
        assert_eq!(cap_docker_cpu(16, Some(12), 0), 12);
        assert_eq!(cap_docker_cpu(16, Some(12), 15), 12);
        assert_eq!(cap_docker_cpu(16, Some(12), 6), 6);
        assert_eq!(cap_docker_cpu(16, None, 0), 15);
        assert_eq!(cap_docker_cpu(1, Some(1), 0), 1);
    }

    #[test]
    fn worker_build_diagnostic_survives_trailing_output() {
        let out = Out {
            c: 4,
            o: format!(
                "#8 2.013 APOLLO_FNM_DOWNLOAD_FAILED curl=22 http=429\n{}",
                "build details\n".repeat(100)
            ),
            e: "worker image build failed; existing container preserved".into(),
        };
        let message = worker_build_error(&out);
        assert!(message.starts_with("fnm download failed: curl=22 HTTP=429\n"));
        assert!(message.ends_with("existing container preserved"));
        let out = Out {
            c: 4,
            o: "#8 2.013 APOLLO_FNM_CHECKSUM_FAILED".into(),
            e: String::new(),
        };
        assert!(worker_build_error(&out).starts_with("fnm checksum verification failed"));
        let out = Out {
            c: 4,
            o: "APOLLO_FNM_DOWNLOAD_FAILED curl=22 http=invalid".into(),
            e: String::new(),
        };
        assert_eq!(worker_build_error(&out), out.o);
    }

    #[test]
    fn worker_image_build_must_succeed_before_replacing_container() {
        let host = Ho {
            id: "test".into(),
            ssh: String::new(),
            dk: true,
            ln: 1,
            ci: 1,
            gb: 5,
            on: true,
            no: vec![],
            cpu: 0,
            trust: "any".into(),
        };
        let script = dkup(&host, 1);
        let build = script.find("BUILDKIT_PROGRESS=plain docker build").unwrap();
        let guarded = script
            .find("worker image build failed; existing container preserved")
            .unwrap();
        let remove = script.find("docker rm -f").unwrap();
        assert!(build < guarded && guarded < remove);
        assert!(script.contains("exit 4; }"));
        assert!(script.contains("replacement worker image unavailable"));
        assert!(script.contains("cannot remove previous worker container"));
        assert!(script.contains("docker run -d --init"));
        assert!(script.contains("worker container is paused"));
        assert!(script.contains("HostConfig.Init"));
        assert!(script.contains("cannot apply worker resource limits"));
        assert!(script.contains("-v apollo-office-npm-downloads:/var/cache/apollo-npm"));
        assert!(!script.contains("-v apollo-office-npm:/root/.npm"));
        assert!(!script.contains("-v apollo-office-npm-downloads:/root/.npm"));
    }

    #[cfg(unix)]
    fn docker_fixture(dir: &std::path::Path) -> std::process::Command {
        let host = Ho {
            id: "local".into(),
            ssh: String::new(),
            dk: true,
            ln: 1,
            ci: 1,
            gb: 5,
            on: true,
            no: vec![],
            cpu: 0,
            trust: "any".into(),
        };
        let mut paths = vec![dir.to_owned()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        // Match hraw's bash -s transport. The verified source locks and
        // patches exceed Linux's per-argument limit for bash -c.
        let script = dir.join("configure.sh");
        std::fs::write(&script, format!("{PRE}{}", dkup(&host, 1))).unwrap();
        let mut command = std::process::Command::new("bash");
        command
            .env_clear()
            .env("PATH", std::env::join_paths(paths).unwrap())
            .arg("-s")
            .stdin(std::fs::File::open(script).unwrap());
        command
    }

    /// Simulates a Docker image build failure without accessing real Docker.
    /// A failed build must never reach docker rm for the existing worker.
    #[cfg(unix)]
    #[test]
    fn failed_image_build_does_not_remove_existing_container() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "apollo-docker-build-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let docker = dir.join("docker");
        let trace = dir.join("calls.txt");
        std::fs::write(
            &docker,
            "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$APOLLO_DOCKER_TRACE\"\ncase \"$1\" in\n  info) exit 0 ;;\n  image) exit 1 ;;\n  build) cat >\"$APOLLO_DOCKER_TRACE.body\" || exit 89; exit 17 ;;\n  rm) exit 90 ;;\n  *) exit 0 ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o700)).unwrap();

        let output = docker_fixture(&dir)
            .env("APOLLO_DOCKER_TRACE", &trace)
            .output()
            .unwrap();
        let calls = std::fs::read_to_string(&trace).unwrap();
        let recipe = std::fs::read(dir.join("calls.txt.body")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(
            output.status.code(),
            Some(4),
            "unexpected shell status: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            recipe == worker_recipe().as_bytes(),
            "incomplete build input"
        );
        assert_eq!(calls.lines().filter(|line| *line == "build").count(), 1);
        assert!(!calls.lines().any(|line| line == "rm"));
    }

    #[cfg(unix)]
    #[test]
    fn failed_docker_limit_update_is_not_reported_as_success() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "apollo-docker-limits-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let docker = dir.join("docker");
        std::fs::write(
            &docker,
            "#!/bin/sh\ncase \"$1\" in\n  info) echo 8589934592 ;;\n  inspect) case \"$3\" in\n    '{{.State.Paused}}') echo false ;;\n    '{{.State.Running}}'|'{{.HostConfig.Init}}') echo true ;;\n  esac ;;\n  update) exit 17 ;;\n  *) exit 0 ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = docker_fixture(&dir).output().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(output.status.code(), Some(7), "{output:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("ok local"));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("cannot apply worker resource limits")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn credentials_stay_available_to_cli_but_are_removed_from_workers() {
        let _lock = crate::ai::CLI_TEST_LOCK.lock().await;
        let key = "APOLLO_TEST_WORKER_API_KEY";
        std::env::set_var(key, "controlled-fixture-value");
        let args = vec![
            "-c".into(),
            "printf '%s' \"$APOLLO_TEST_WORKER_API_KEY\"".into(),
        ];
        let cli = run(&bash(), &args, Rq::default()).await;
        let worker = run(
            &bash(),
            &args,
            Rq {
                strip_provider_secrets: true,
                ..Default::default()
            },
        )
        .await;
        std::env::remove_var(key);
        assert_eq!(cli.c, 0);
        assert_eq!(cli.o, "controlled-fixture-value");
        assert_eq!(worker.c, 0);
        assert_eq!(worker.o, "");
    }

    #[test]
    fn worker_secret_filter_covers_ci_and_registry_credentials() {
        for key in [
            "github_token",
            "CARGO_REGISTRIES_PRIVATE_TOKEN",
            "AWS_SECURITY_TOKEN",
            "GOOGLE_CREDENTIALS",
            "KUBECONFIG",
            "DOCKER_CONFIG",
            "GIT_SSH_COMMAND",
            "EXAMPLE_PRIVATE_KEY",
            "MIGRATION_PROVIDER_FIXTURE",
        ] {
            assert!(worker_secret(key), "{key}");
        }
        for key in ["PATH", "HOME", "CARGO_BUILD_JOBS", "RUST_TEST_THREADS"] {
            assert!(!worker_secret(key), "{key}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn private_service_settings_never_reach_cli_or_worker_children() {
        for strip_worker_secrets in [false, true] {
            let args=vec!["-c".into(),
                "test -z \"$APOLLO_OFFICE_VAULT$APOLLO_OFFICE_VAULT_RESET$APOLLO_OFFICE_VAULT_KEY_FILE$APOLLO_OFFICE_GOOGLE_SECRET$APOLLO_OFFICE_GOOGLE_ID$APOLLO_OFFICE_VPN_KEY_FILE$APOLLO_OFFICE_VPN_ADDR$APOLLO_OFFICE_VPN_PEERS$APOLLO_OFFICE_VPN_CERT_FILE$APOLLO_OFFICE_VPN_CA_FILE$APOLLO_OFFICE_VPN_INTERFACE$APOLLO_OFFICE_WORKER_IMAGE_ID$APOLLO_OFFICE_WORKER_APPROVAL$APOLLO_OFFICE_UPDATE_DIR$APOLLO_OFFICE_UPDATE_URL$APOLLO_OFFICE_UPDATE_PUBKEY$APOLLO_OFFICE_BUILD_COMMIT$APOLLO_SIGNING_KEY_FILE\" && printf '%s:%s:%s' \"$APOLLO_OFFICE_PRIVATE_INSTALLATION\" \"$APOLLO_OFFICE_COORDINATION_TOKEN_FILE\" \"$APOLLO_FIXTURE_MODE\"".into()];
            let mut env: Vec<(String, String)> = SERVICE_SETTINGS
                .iter()
                .chain(crate::vpn::SETTINGS)
                .map(|name| ((*name).into(), "private".into()))
                .collect();
            env.push(("APOLLO_FIXTURE_MODE".into(), "available".into()));
            let result = run(
                &bash(),
                &args,
                Rq {
                    env,
                    strip_worker_secrets,
                    ..Default::default()
                },
            )
            .await;
            assert_eq!(result.o, "::available");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn explicit_worker_environment_cannot_restore_filtered_credentials() {
        let args = vec![
            "-c".into(),
            "printf '%s:%s' \"$APOLLO_FIXTURE_PRIVATE_KEY\" \"$APOLLO_FIXTURE_MODE\"".into(),
        ];
        let result = run(
            &bash(),
            &args,
            Rq {
                strip_worker_secrets: true,
                env: vec![
                    ("APOLLO_FIXTURE_PRIVATE_KEY".into(), "fixture".into()),
                    ("APOLLO_FIXTURE_MODE".into(), "allowed".into()),
                ],
                ..Default::default()
            },
        )
        .await;
        assert_eq!(result.c, 0);
        assert_eq!(result.o, ":allowed");
    }

    #[tokio::test]
    async fn github_stdout_rejects_invalid_bytes_without_changing_worker_logs() {
        for (script, valid) in [
            (r#"printf '{"login":"a\377"}\n'"#, false),
            (r#"printf '{"login":"caf\303\251"}\n'"#, true),
            (r#"printf '{"login":"a\357\277\275"}\n'"#, true),
        ] {
            let args = ["-c".into(), script.into()];
            let (out, spawned) = run_with_spawn_priority(
                &bash(),
                &args,
                Rq {
                    keep: true,
                    ..Default::default()
                },
                false,
                true,
            )
            .await;
            assert!(spawned);
            if valid {
                assert_eq!(out.c, 0, "{}", out.all());
                assert!(parse_gh_json(&out.o).is_ok());
            } else {
                assert_ne!(out.c, 0);
                assert!(out.o.is_empty());
                assert_eq!(out.e, "GitHub stdout is not UTF-8");
                let worker = run(&bash(), &args, Rq::default()).await;
                assert_eq!(worker.c, 0);
                assert_eq!(parse_gh_json(&worker.o).unwrap()["login"], "a�");
            }
        }
    }

    #[tokio::test]
    async fn github_stdout_read_error_is_not_complete_json() {
        struct Broken;
        impl tokio::io::AsyncRead for Broken {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
                _buf: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Err(std::io::Error::other("fixture read failure")))
            }
        }
        let prefix = b"{\"state\":\"OPEN\"}\n";
        let reader = || BufReader::new(std::io::Cursor::new(prefix).chain(Broken));
        assert_eq!(
            read_stdout(reader(), None, true, true).await,
            Err("GitHub stdout read failed")
        );
        let legacy = read_stdout(reader(), None, true, false).await.unwrap();
        assert_eq!(parse_gh_json(&legacy).unwrap()["state"], "OPEN");
        let complete = BufReader::new(std::io::Cursor::new(prefix));
        let valid = read_stdout(complete, None, true, true).await.unwrap();
        assert_eq!(parse_gh_json(&valid).unwrap()["state"], "OPEN");
    }

    #[tokio::test]
    async fn github_stdout_limit_reads_only_one_extra_byte_and_rejects_valid_prefix() {
        let valid = b"{\"ok\":true}\n";
        let mut exact = std::io::Cursor::new(valid);
        assert_eq!(
            read_github_stdout(&mut exact, valid.len()).await.unwrap(),
            std::str::from_utf8(valid).unwrap()
        );
        let mut bytes = valid.to_vec();
        bytes.extend_from_slice(&[b' '; 64]);
        let mut over = std::io::Cursor::new(bytes);
        assert_eq!(
            read_github_stdout(&mut over, valid.len()).await,
            Err("GitHub stdout exceeds safe limit")
        );
        assert_eq!(over.position(), valid.len() as u64 + 1);
        let empty = std::io::Cursor::new(Vec::<u8>::new());
        assert_eq!(read_github_stdout(empty, 0).await.unwrap(), "");
    }

    #[test]
    fn subprocess_future_keeps_bounded_stack_state() {
        let args = Vec::new();
        let future = run_with_spawn_priority("unused", &args, Rq::default(), false, true);
        assert!(std::mem::size_of_val(&future) < 8192);
    }

    #[tokio::test]
    async fn stderr_tail_preserves_the_previous_decoded_suffix() {
        let mut bytes = vec![b'x'; MAXO * 5];
        bytes.extend_from_slice(" café 🧪".repeat(MAXO / 4).as_bytes());
        bytes.extend_from_slice(b"\xff\nlast diagnostic");
        let expected = last(&String::from_utf8_lossy(&bytes), MAXO);
        let actual = read_log_tail(std::io::Cursor::new(bytes), "")
            .await
            .unwrap();
        assert_eq!(actual, expected);
        assert!(actual.ends_with("last diagnostic"));
    }

    #[tokio::test]
    async fn github_process_rejects_oversized_successful_json_prefix() {
        let script = format!(
            "printf '{{\\\"ok\\\":true}}\\n'; printf '%*s' {} ''",
            MAX_GH_STDOUT
        );
        let args = ["-c".into(), script];
        let (out, spawned) = run_with_spawn_priority(
            &bash(),
            &args,
            Rq {
                keep: true,
                ..Default::default()
            },
            false,
            true,
        )
        .await;
        assert!(spawned);
        assert_ne!(out.c, 0);
        assert!(out.o.is_empty());
        assert_eq!(out.e, "GitHub stdout exceeds safe limit");
    }

    #[test]
    fn github_json_rejects_duplicate_keys_in_all_observation_parsers() {
        let ordinary = r#"{"state":"CLOSED","state":"OPEN"}"#;
        assert_eq!(
            serde_json::from_str::<Value>(ordinary).unwrap()["state"],
            "OPEN"
        );
        for output in [
            ordinary,
            r#"{"comments":[{"author":{"login":"other","login":"me"}}]}"#,
            r#"{"id":1,"\u0069d":2}"#,
            r#"{"nested":{"a":1,"a":1}}"#,
        ] {
            assert!(parse_gh_json(output).is_err(), "{output}");
            assert!(api_pages(&format!("[{output}]")).is_err(), "{output}");
        }
        let valid = r#"{"null":null,"bool":true,"int":-3,"uint":18446744073709551615,"float":1.5,"text":"ok","array":[{"a":1},{"a":2}]}"#;
        assert_eq!(
            parse_gh_json(valid).unwrap(),
            serde_json::from_str::<Value>(valid).unwrap()
        );
        assert_eq!(parse_gh_json(" ").unwrap(), Value::Null);
        assert!(parse_gh_json("{} {}").is_err());
        assert!(api_pages("[{\"id\":1}]\n[{\"id\":2,\"id\":3}]").is_err());
        let checks = r#"{"total_count":1,"check_runs":[{"id":1,"conclusion":"success"}]}"#;
        assert!(counted_pages(checks, "check_runs", None).is_ok());
        for output in [
            r#"{"total_count":2,"total_count":1,"check_runs":[{"id":1}]}"#,
            r#"{"total_count":1,"check_runs":[{"id":1,"conclusion":"failure","conclusion":"success"}]}"#,
            r#"{"total_count":1,"check_runs":[],"check_runs":[{"id":1}]}"#,
        ] {
            assert!(
                counted_pages(output, "check_runs", None).is_err(),
                "{output}"
            );
        }
        assert!(counted_pages(
            r#"{"total_count":1,"sha":"old","sha":"wanted","state":"success","statuses":[{"id":1}]}"#,
            "statuses",
            Some("wanted")
        )
        .is_err());
    }

    #[test]
    fn paginated_api_accepts_old_cli_streams_without_hiding_invalid_pages() {
        assert_eq!(
            api_pages("[{\"id\":1}]\n[]\n[{\"id\":2}]").unwrap(),
            (
                vec![serde_json::json!({"id":1}), serde_json::json!({"id":2})],
                3
            )
        );
        assert_eq!(api_pages("[]").unwrap(), (Vec::new(), 1));
        assert!(api_pages("").is_err());
        assert!(api_pages("  ").is_err());
        assert!(api_pages("[{\"id\":1}]\n[{broken").is_err());
        assert!(api_pages("[]\n{\"message\":\"error\"}").is_err());
    }

    #[tokio::test]
    async fn job_output_is_bounded_even_without_a_newline() {
        let large = || tokio::io::repeat(b'x').take(4 * 1024 * 1024 + 1);
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let line = |_: &str| {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        };
        assert!(read_stdout(large(), Some(&line), false, false)
            .await
            .is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
        let boundary = tokio::io::repeat(b'y').take(MAX_JOB_LINE as u64);
        let limited = read_stdout(boundary, Some(&line), false, false)
            .await
            .unwrap();
        assert!(limited.len() <= MAXO && limited.starts_with(OMITTED_STDOUT));
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        let tail = read_stdout(large(), None, false, false).await.unwrap();
        assert!(tail.len() <= MAXO && tail.starts_with("[earlier stdout omitted]\n"));
        assert!(tail.ends_with("xxxx"));
        let oversized = tokio::io::repeat(b'y').take(32 * 1024 * 1024 + 1);
        assert!(read_stdout(oversized, None, true, false).await.is_err());
        let boundary = tokio::io::repeat(b'y').take(MAX_KEPT_STDOUT as u64);
        assert_eq!(
            read_stdout(boundary, None, true, false)
                .await
                .unwrap()
                .len(),
            MAX_KEPT_STDOUT
        );
    }

    #[tokio::test]
    async fn job_transport_marks_omitted_logs_and_rejects_lossy_receipts() {
        let command = [
            "-c".into(),
            "head -c 900000 /dev/zero | tr '\\0' z >&2; printf tail >&2".into(),
        ];
        let out = run(&bash(), &command, Rq::default()).await;
        assert_eq!(out.c, 0);
        assert_eq!(out.e.len(), MAXO);
        assert!(out.e.starts_with("[earlier stderr omitted]\n"));
        assert!(out.e.ends_with("ztail"));
        let invalid = ["-c".into(), "printf 'valid\\377'".into()];
        let out = run(
            &bash(),
            &invalid,
            Rq {
                hold_stdin: true,
                keep: true,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(out.c, -1);
        assert!(out.o.is_empty());
        assert_eq!(out.e, "worker receipt incomplete or invalid");
    }

    #[tokio::test]
    async fn keeps_long_output() {
        let r = run(
            &bash(),
            &[
                "-c".into(),
                "head -c 900000 /dev/zero | tr '\\0' a; echo END".into(),
            ],
            Rq {
                t: 30,
                keep: true,
                ..Default::default()
            },
        )
        .await;
        assert!(r.o.starts_with('a') && r.o.trim_end().ends_with("END") && r.o.len() > 900_000);
    }

    #[tokio::test]
    async fn utf8_stderr() {
        let r = run(
            &bash(),
            &[
                "-c".into(),
                "printf a >&2; printf '€%.0s' {1..200000} >&2".into(),
            ],
            Rq {
                t: 30,
                ..Default::default()
            },
        )
        .await;
        assert!(r.e.len() <= MAXO && r.e.ends_with('€'));
    }
    #[tokio::test]
    async fn timeout_probe_uses_builtins_and_preserves_fallback() {
        let script = r#"
timeout() {
    if [ "$1" = --version ]; then printf '%s\n' "$probe_version"; return "$probe_status"; fi
    printf 'wrapped:%s\n' "$*"
    return 124
}
head() { return 99; }
grep() { return 99; }
probe_version='timeout (GNU coreutils) 9.0'
probe_status=0
_ao_has_gnu_timeout || exit 11
to 3 printf unexpected
[ "$?" = 124 ] || exit 12
probe_version=$'BusyBox\ncoreutils'
if _ao_has_gnu_timeout; then exit 13; fi
to 3 printf 'fallback\n' || exit 14
probe_version='timeout (GNU coreutils) 9.0'
probe_status=1
if _ao_has_gnu_timeout; then exit 15; fi
to 3 printf 'failed-probe-fallback\n' || exit 16
"#;
        let r = run(
            &bash(),
            &["-c".into(), format!("{PRE}{script}")],
            Rq {
                t: 10,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.c, 0, "{}", r.all());
        assert_eq!(
            r.o,
            "wrapped:-k 10 3 printf unexpected\nfallback\nfailed-probe-fallback\n"
        );
    }

    #[tokio::test]
    async fn pilot_streams_large_scripts_without_exec_argument_limits() {
        let db = crate::db::Db::mem();
        db.ks("set", &serde_json::json!({"free_first":true}));
        db.run(
            "insert into hs(id,ssh,dk,raw,on_) values('local','',0,1,1)",
            pa![],
        );
        let a = App::new(db, std::env::temp_dir(), 1, "apollo-office".into());
        let script = format!("#{}\nprintf BUNDLE_STREAM_OK\n", "x".repeat(200_000));
        let r = hxo(&a, "local", &script, 10, None, true, true).await;
        assert_eq!(r.c, 0, "{}", r.e);
        assert!(r.o.ends_with("BUNDLE_STREAM_OK"));
        // The watchdog deliberately discards partial output on timeout. Keep
        // only fixed test markers through the streaming callback for diagnosis.
        let started = std::time::Instant::now();
        let stages = std::sync::Mutex::new(Vec::new());
        let observe = |line: &str| {
            if matches!(line, "nested-enter" | "nested-timeout-ok" | "nested-exit") {
                stages
                    .lock()
                    .unwrap()
                    .push((line.to_owned(), started.elapsed().as_millis()));
            }
        };
        let nested = hxl(
            &a,
            "local",
            "printf 'nested-enter\\n'; to 3 bash -c 'printf \"nested-timeout-ok\\n\"'; rc=$?; printf 'nested-exit\\n'; exit \"$rc\"",
            5,
            Some(&observe),
        )
        .await;
        let observed = stages.lock().unwrap();
        assert_eq!(
            nested.c,
            0,
            "{}; elapsed_ms={}; observed={observed:?}",
            nested.all(),
            started.elapsed().as_millis()
        );
        assert_eq!(nested.o, "nested-enter\nnested-timeout-ok\nnested-exit\n");
        let names: Vec<&str> = observed.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["nested-enter", "nested-timeout-ok", "nested-exit"]);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn worker_image_pins_supported_node_and_npm_runtime() {
        for marker in [
            "node-v24.24.0-linux-${node_arch}.tar.xz",
            "https://registry.npmjs.org/npm/-/npm-12.2.3.tgz",
            "fa0711dd513fa1386bbad3962a292cb813461cb57dedf07d6eb7efe76dffe897  /tmp/npm.tgz\" | sha256sum -c -",
            "npm install --global /tmp/npm.tgz --offline --ignore-scripts --no-audit --no-fund",
            "test \"$(node --version)\" = v24.24.0",
            "test \"$(npm --version)\" = 12.2.3",
        ] {
            assert!(
                super::DF.contains(marker),
                "missing worker image setting: {marker}"
            );
        }
        assert!(!super::DF.contains("python3-dev nodejs npm"));
    }

    #[test]
    fn clip_keeps_exit_marker_at_the_end() {
        let s = format!(
            "{}FAILED test_offset\n[exit 1]",
            "collected line\n".repeat(2000)
        );
        let c = super::clip(&s, 6000);
        assert!(c.len() < 6100);
        assert!(c.starts_with("collected line"));
        assert!(c.ends_with("FAILED test_offset\n[exit 1]"));
        assert!(c.contains("bytes omitted"));
        assert_eq!(super::clip("short", 6000), "short");
    }

    #[test]
    fn gh_counters_separate_attempts_completion_and_pagination() {
        let mut c = super::GhCounters::default();
        c.begin(&["api", "--paginate", "private"]);
        c.begin(&["pr", "view"]);
        c.begin(&["api", "user"]);
        c.finish(true, true);
        c.finish(false, false);
        assert_eq!(c.attempts, 3);
        assert_eq!(c.api_attempts, 2);
        assert_eq!(c.paginated_api_attempts, 1);
        assert_eq!(c.completed, 2);
        assert_eq!(c.spawned, 1);
        assert_eq!(c.failed, 1);
        c.attempts = u64::MAX;
        c.begin(&["pr", "view"]);
        assert_eq!(c.attempts, u64::MAX);
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[tokio::test]
    async fn private_dispatch_rechecks_permissions_before_spawn() {
        use super::{executable_fixture, protected_executable, run_with_spawn_priority, Rq};

        let (root, _guard) = crate::test_support::helper_directory();
        let path = executable_fixture::build(&root);
        let marker = path.parent().unwrap().join("calls");
        let program = path.to_str().unwrap();
        let args = ["--version".to_owned()];
        let launch = || {
            run_with_spawn_priority(
                program,
                &args,
                Rq {
                    t: 10,
                    private_helper: true,
                    ..Default::default()
                },
                false,
                true,
            )
        };
        assert!(protected_executable(&path));
        let (out, spawned) = launch().await;
        assert!(
            spawned && out.c == 0 && out.o.trim() == "fixture",
            "{out:?}"
        );
        assert_eq!(std::fs::read(&marker).unwrap(), b"1");
        #[cfg(windows)]
        executable_fixture::grant(&path, Some("WD"));
        #[cfg(target_os = "linux")]
        executable_fixture::grant(&path, Some(0o720));
        let (out, spawned) = launch().await;
        assert!(!spawned && out.c == -1 && out.o.is_empty(), "{out:?}");
        assert_eq!(std::fs::read(&marker).unwrap(), b"1");
        executable_fixture::grant(&path, None);
        let (out, spawned) = launch().await;
        assert!(
            spawned && out.c == 0 && out.o.trim() == "fixture",
            "{out:?}"
        );
        assert_eq!(std::fs::read(marker).unwrap(), b"11");
    }

    #[test]
    fn pagination_counters_count_only_whole_parsed_streams() {
        let mut counters = super::GhCounters::default();
        for output in ["[] []", "[{\"id\":1}]", "[] {broken", ""] {
            let result = super::api_pages(output);
            counters.record_pagination(result.as_ref().ok().map(|(_, pages)| *pages));
        }
        let result =
            super::counted_pages(r#"{"total_count":0,"check_runs":[]}"#, "check_runs", None);
        counters.record_pagination(result.as_ref().ok().map(|(_, pages)| *pages));
        assert_eq!(counters.parsed_streams, 3);
        assert_eq!(counters.parsed_page_documents, 4);
        assert_eq!(counters.rejected_streams, 2);
        counters.parsed_page_documents = u64::MAX;
        counters.record_pagination(Some(2));
        assert_eq!(counters.parsed_page_documents, u64::MAX);
    }

    #[tokio::test]
    async fn spawn_evidence_distinguishes_missing_executable_from_process_failure() {
        let missing = std::env::current_exe().unwrap().join("not-an-executable");
        let (out, started) = super::run_with_spawn(
            missing.to_str().unwrap(),
            &[],
            super::Rq {
                t: 5,
                ..Default::default()
            },
        )
        .await;
        assert!(!started);
        assert_ne!(out.c, 0);
        let (out, started) = super::run_with_spawn(
            "git",
            &["not-an-apollo-git-command".into()],
            super::Rq {
                t: 10,
                ..Default::default()
            },
        )
        .await;
        assert!(started);
        assert_ne!(out.c, 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_child_processes() {
        if std::process::Command::new("timeout")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let o = super::run(
            "bash",
            &[
                "-c".into(),
                format!(
                    "{}to 1 bash -c 'sleep 30 & wait'; echo \"[exit $?]\"",
                    super::PRE
                ),
            ],
            super::Rq {
                t: 20,
                ..Default::default()
            },
        )
        .await;
        assert!(o.o.contains("[exit 124]"), "{}", o.all());
    }
}

#[cfg(test)]
mod worker_boundary_tests {
    use super::*;
    #[test]
    fn known_worker_secrets_are_removed_without_stripping_path() {
        for name in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "ssh_auth_sock",
            "AWS_SECRET_ACCESS_KEY",
            "GIT_CONFIG_COUNT",
            "NPM_TOKEN",
            "DATABASE_URL",
            "EXAMPLE_API_KEY",
        ] {
            assert!(worker_secret(name), "{name}");
        }
        assert!(!worker_secret("PATH"));
        assert!(!worker_secret("HOME"));
    }
}

#[cfg(test)]
mod counted_pagination_tests {
    use super::*;
    #[test]
    fn counted_pages_require_complete_unique_stable_inventory() {
        let good = r#"{"total_count":2,"check_runs":[{"id":1}]} {"total_count":2,"check_runs":[{"id":2}]}"#;
        assert_eq!(
            counted_pages(good, "check_runs", None).unwrap().0["check_runs"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(counted_pages(good, "check_runs", None).unwrap().1, 2);
        for bad in [
            r#"{"total_count":2,"check_runs":[{"id":1}]}"#,
            r#"{"total_count":2,"check_runs":[{"id":1}]} {"total_count":2,"check_runs":[{"id":1}]}"#,
            r#"{"total_count":2,"check_runs":[{"id":1}]} {"total_count":3,"check_runs":[{"id":2}]}"#,
            r#"{"total_count":1,"check_runs":[{}]}"#,
            "",
        ] {
            assert!(counted_pages(bad, "check_runs", None).is_err(), "{bad}");
        }
    }
    #[test]
    fn combined_status_requires_exact_sha_and_consistent_state() {
        let good = r#"{"sha":"abc","state":"success","total_count":2,"statuses":[{"id":1,"state":"success"}]} {"sha":"abc","state":"success","total_count":2,"statuses":[{"id":2,"state":"success"}]}"#;
        assert!(counted_pages(good, "statuses", Some("abc")).is_ok());
        assert!(counted_pages(good, "statuses", Some("def")).is_err());
        assert!(counted_pages(
            &good.replacen("success", "failure", 1),
            "statuses",
            Some("abc")
        )
        .is_err());
    }
}
