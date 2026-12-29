use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

// E2E children must not inherit user credentials, Git configuration, provider
// overrides, or updater settings. Keep only the OS/tool discovery essentials.
fn tool_command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "SYSTEMDRIVE",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    #[cfg(windows)]
    command.env("PYTHON_MANAGER_AUTOMATIC_INSTALL", "false");
    command
}

// WindowsApps may resolve "python" to the install manager. After LOCALAPPDATA
// is redirected it sees an empty installation and can download a new runtime.
// Discover the real interpreter once, outside the synthetic profile. Only the
// isolated interpreter probe gets the three profile locations.
#[cfg(windows)]
fn python_probe(program: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    const SCRIPT: &str = "import sys\nif sys.version_info.major != 3: sys.exit(1)\n\
                          sys.stdout.buffer.write(sys.executable.encode('utf-8'))";
    let mut command = tool_command(program);
    for key in ["USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .args(args)
        .args(["-I", "-S", "-c", SCRIPT])
        .stdin(Stdio::null())
        .output()
}

#[cfg(windows)]
fn windows_fixture_path() -> &'static std::ffi::OsStr {
    use std::ffi::{OsStr, OsString};
    use std::sync::OnceLock;

    static PATH: OnceLock<OsString> = OnceLock::new();
    PATH.get_or_init(|| {
        let output = python_probe("python", &[])
            .or_else(|error| match error.kind() {
                std::io::ErrorKind::NotFound => python_probe("py", &["-3"]),
                _ => Err(error),
            })
            .expect("an installed Python 3 interpreter is required for Windows E2E");
        assert!(output.status.success(), "Windows Python 3 discovery failed");
        let python =
            PathBuf::from(String::from_utf8(output.stdout).expect("Python path is not UTF-8"));
        assert!(
            python.is_absolute()
                && python.is_file()
                && python
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(OsStr::new("python.exe"))),
            "expected the absolute path to the Python 3 executable"
        );
        let original = std::env::var_os("PATH").unwrap_or_default();
        std::env::join_paths(
            std::iter::once(python.parent().unwrap().to_path_buf())
                .chain(std::env::split_paths(&original)),
        )
        .expect("invalid Windows E2E PATH")
    })
}

fn fixture_command(root: &Path, program: &str) -> Command {
    let mut command = tool_command(program);
    command.current_dir(root);
    #[cfg(windows)]
    command.env("PATH", windows_fixture_path());
    let home = root.join("home");
    let tmp = root.join("tmp");
    command
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("APPDATA", home.join("appdata"))
        .env("LOCALAPPDATA", home.join("localappdata"))
        .env("CODEX_HOME", home.join("codex"))
        .env("CLAUDE_CONFIG_DIR", home.join("claude"))
        .env("TMPDIR", &tmp)
        .env("TEMP", &tmp)
        .env("TMP", &tmp)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("PYTHONUTF8", "1")
        .env("PYTHONNOUSERSITE", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("APOLLO_OFFICE_VAULT", "file")
        .env("APOLLO_OFFICE_CODEX", root.join("disabled-codex"))
        .env(
            "APOLLO_OFFICE_OPENCODE_SOCKET",
            root.join("disabled-opencode.sock"),
        );
    command
}

fn prepare_fixture_environment(root: &Path) {
    for directory in [
        "home",
        "tmp",
        "home/config",
        "home/cache",
        "home/appdata",
        "home/localappdata",
    ] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    std::fs::write(root.join("home/.gitconfig"), "").unwrap();
}

fn sh(root: &Path, d: &Path, c: &str) {
    let b = if cfg!(windows) {
        r"C:\Program Files\Git\bin\bash.exe"
    } else {
        "bash"
    };
    let o = fixture_command(root, b)
        .arg("-c")
        .arg(c)
        .current_dir(d)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{c}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[cfg(windows)]
fn wrap(d: &Path, n: &str, py: &Path) -> PathBuf {
    let f = d.join(format!("{n}.cmd"));
    std::fs::write(&f, format!("@python \"{}\" %*\r\n", py.display())).unwrap();
    f
}

#[cfg(unix)]
fn wrap(d: &Path, n: &str, py: &Path) -> PathBuf {
    let f = d.join(n);
    std::fs::write(
        &f,
        format!("#!/bin/sh\nexec python3 \"{}\" \"$@\"\n", py.display()),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
    f
}

fn furl(p: &Path) -> String {
    let s = p.display().to_string().replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{s}/")
    } else {
        format!("file:///{s}/")
    }
}

// Diagnostics for the intermittent repo-registration timeout. Only count
// the two fake CLI endpoints used by registration, never print arguments.
fn repo_fixture_progress(root: &Path) -> String {
    let mut counts = [(0usize, 0usize); 2];
    if let Ok(entries) = std::fs::read_dir(root.join("calls")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = std::fs::read(&path) else {
                continue;
            };
            let Ok(args) = serde_json::from_slice::<Vec<String>>(&raw) else {
                continue;
            };
            if args.first().map(String::as_str) != Some("api") {
                continue;
            }
            let index = match args.get(1).map(String::as_str) {
                Some("repos/o/r") => 0,
                Some("repos/o/r/contents/") => 1,
                _ => continue,
            };
            counts[index].0 += 1;
            if path
                .file_stem()
                .is_some_and(|id| root.join("finished").join(id).is_file())
            {
                counts[index].1 += 1;
            }
        }
    }
    format!(
        "fake metadata started/exit-handler={:?}; contents started/exit-handler={:?}",
        counts[0], counts[1]
    )
}

// Serialize the handoff from ephemeral-port selection to authenticated
// readiness, including the public fixture's restart. On Windows also serialize
// initial fixture setup and registration to reduce concurrent CLI startup
// contention. The two pipelines still run concurrently after registration.
// This does not reserve ports against unrelated processes.
static E2E_STARTUP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn daemon_log_diagnostic(path: &Path) -> String {
    const LIMIT: usize = 8192;
    let mut raw = Vec::new();
    if let Err(error) = std::fs::File::open(path)
        .and_then(|file| file.take((LIMIT + 1) as u64).read_to_end(&mut raw))
    {
        return format!("stderr unavailable: {error}");
    }
    let truncated = raw.len() > LIMIT;
    raw.truncate(LIMIT);
    format!(
        "stderr (truncated={truncated}): {}",
        String::from_utf8_lossy(&raw)
    )
}

fn daemon_diagnostic(root: &Path) -> String {
    let initial = daemon_log_diagnostic(&root.join("daemon.stderr"));
    let restart = root.join("daemon.restart.stderr");
    if restart.exists() {
        format!(
            "initial {initial}; restart {}",
            daemon_log_diagnostic(&restart)
        )
    } else {
        initial
    }
}

fn assert_daemon_running(server: &mut FixtureDaemon, root: &Path) {
    if let Some(status) = server.child.try_wait().unwrap() {
        panic!(
            "Apollo Office exited before expected progress ({status}); {}",
            daemon_diagnostic(root)
        );
    }
}

#[cfg(target_os = "linux")]
#[path = "e2e/linux_job.rs"]
mod linux_job;
#[cfg(windows)]
#[path = "e2e/windows_job.rs"]
mod windows_job;

struct FixtureDaemon {
    child: Child,
    #[cfg(windows)]
    job: windows_job::Job,
    #[cfg(target_os = "linux")]
    job: linux_job::Job,
}

impl FixtureDaemon {
    fn spawn(
        root: &Path,
        program: &str,
        setup: impl FnOnce(&mut Command),
    ) -> std::io::Result<Self> {
        #[cfg(target_os = "linux")]
        let mut command = linux_job::command(root, program);
        #[cfg(not(target_os = "linux"))]
        let mut command = fixture_command(root, program);
        setup(&mut command);
        #[cfg(windows)]
        let (job, child) = windows_job::Job::spawn(&mut command)?;
        #[cfg(target_os = "linux")]
        let (job, child) = linux_job::Job::spawn(&mut command)?;
        #[cfg(not(any(windows, target_os = "linux")))]
        let child = command.spawn()?;
        Ok(Self {
            child,
            #[cfg(any(windows, target_os = "linux"))]
            job,
        })
    }

    fn kill_daemon(&mut self) -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        return self.job.kill_daemon();
        #[cfg(not(target_os = "linux"))]
        {
            self.child.kill()?;
            if self.child.wait()?.success() {
                return Err(std::io::Error::other("expected an abrupt daemon stop"));
            }
            Ok(())
        }
    }

    fn stop(&mut self, _drain_limit: Duration) -> std::io::Result<()> {
        self.kill_daemon()?;
        #[cfg(windows)]
        self.job.drain(_drain_limit)?;
        #[cfg(target_os = "linux")]
        self.job.drain(&mut self.child, _drain_limit)?;
        Ok(())
    }
}

// The detached escalation still runs for a full interval after EOF. Keep
// its deadline separate from the five-second fixture shutdown budget.
#[cfg(any(windows, target_os = "linux"))]
const STOP_BUDGET: Duration = Duration::from_secs(5);
#[cfg(any(windows, target_os = "linux"))]
const HELPER_DRAIN: Duration =
    Duration::from_secs(watchdog::ESCALATION_SECS).saturating_add(STOP_BUDGET);
#[cfg(not(any(windows, target_os = "linux")))]
const HELPER_DRAIN: Duration = Duration::ZERO;

impl Drop for FixtureDaemon {
    fn drop(&mut self) {
        if let Err(error) = self.stop(HELPER_DRAIN) {
            if std::thread::panicking() {
                eprintln!("E2E shutdown failed during unwind: {error}");
            } else {
                panic!("E2E shutdown failed: {error}");
            }
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[path = "../src/sh/watchdog.rs"]
mod watchdog;

#[cfg(windows)]
const FIXTURE_PYTHON: &str = "python";
#[cfg(target_os = "linux")]
const FIXTURE_PYTHON: &str = "python3";

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn fixture_waits_for_the_transport_watchdog_after_an_abrupt_stop() {
    // Drop the transport owner only after its real supervised shell starts.
    // The second-stage timer must still be free to run after EOF.
    let (root, _cleanup) = FixtureRoot::create();
    prepare_fixture_environment(&root);
    let command = watchdog::shell(
        format_args!("trap '' TERM; echo ready > active; exec sleep 30"),
        30,
    );
    let script = format!(
        "_ao_has_gnu_timeout() {{ [[ $(timeout --version) == *coreutils* ]]; }}\n_ao_has_gnu_timeout || exit 2\n{command}"
    );
    std::fs::write(root.join("job.sh"), script).unwrap();
    let transport = r#"
from pathlib import Path
import subprocess, sys
p = subprocess.Popen([sys.argv[1], "-s"], stdin=subprocess.PIPE)
p.stdin.write(Path("job.sh").read_bytes())
p.stdin.flush()
sys.exit(p.wait())
"#;
    #[cfg(windows)]
    let bash = r"C:\Program Files\Git\bin\bash.exe";
    #[cfg(target_os = "linux")]
    let bash = "/bin/bash";
    let mut daemon = FixtureDaemon::spawn(&root, FIXTURE_PYTHON, |command| {
        command
            .args(["-I", "-c", transport, bash])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    })
    .unwrap();
    let started = Instant::now();
    while !root.join("active").try_exists().unwrap() {
        assert!(daemon.child.try_wait().unwrap().is_none());
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "watchdog did not start"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let disconnected = Instant::now();
    daemon.stop(HELPER_DRAIN).unwrap();
    assert!(disconnected.elapsed() >= Duration::from_secs(watchdog::ESCALATION_SECS));
}

#[cfg(any(windows, target_os = "linux"))]
fn verify_finished_calls(root: &Path) {
    use std::collections::BTreeSet;
    use std::ffi::OsStr;
    let records = |directory: &str, extension: Option<&str>| {
        let mut ids = BTreeSet::new();
        for entry in std::fs::read_dir(root.join(directory)).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            assert!(entry.file_type().unwrap().is_file());
            assert_eq!(path.extension(), extension.map(OsStr::new));
            assert!(ids.insert(path.file_stem().unwrap().to_owned()));
        }
        assert!(!ids.is_empty());
        ids
    };
    assert_eq!(records("calls", Some("json")), records("finished", None));
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn fixture_waits_for_descendants_before_removing_their_files() {
    // The test service launches a helper which retains an open record until
    // we release it. Killing its parent alone cannot prove quiescence.
    let (root, _cleanup) = FixtureRoot::create();
    prepare_fixture_environment(&root);
    let helper = r#"
from pathlib import Path
import time
with Path('record').open('x') as record:
    Path('started').touch()
    deadline = time.monotonic() + 15
    while not Path('release').is_file():
        if time.monotonic() >= deadline:
            raise TimeoutError('missing release')
        time.sleep(0.01)
    record.write('complete')
Path('finished').touch()
"#;
    let mut daemon = FixtureDaemon::spawn(&root, FIXTURE_PYTHON, |command| {
        command.args([
            "-I", "-c",
            "import subprocess, sys; subprocess.run([sys.executable, '-I', '-c', sys.argv[1]], check=True, start_new_session=sys.platform=='linux')",
            helper,
        ]);
    }).unwrap();
    let wait = |name| {
        let start = Instant::now();
        while !root.join(name).try_exists().unwrap() {
            assert!(start.elapsed() < Duration::from_secs(10), "missing {name}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait("started");
    let early = daemon.stop(Duration::ZERO);
    let active = !root.join("finished").try_exists().unwrap();
    std::fs::write(root.join("release"), "").unwrap();
    daemon.stop(Duration::from_secs(5)).unwrap();
    let completed = root.join("finished").try_exists().unwrap();
    wait("finished");
    assert!(active);
    assert_eq!(early.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    assert!(completed);
    assert_eq!(
        std::fs::read_to_string(root.join("record")).unwrap(),
        "complete"
    );
}

struct FixtureRoot(PathBuf);

impl FixtureRoot {
    fn reserve(nonce: u64) -> std::io::Result<(PathBuf, Self)> {
        let parent = Path::new(env!("CARGO_TARGET_TMPDIR"));
        std::fs::create_dir_all(parent)?;
        let root = parent.join(format!("e2e-{}-{nonce:016x}", std::process::id()));
        // A reused PID is not evidence that an existing directory belongs to us.
        std::fs::create_dir(&root)?;
        Ok((root.clone(), Self(root)))
    }

    fn create() -> (PathBuf, Self) {
        Self::reserve(rand::random()).expect("reserve an exclusive E2E directory")
    }
}

fn remove_after_close(
    mut remove: impl FnMut() -> std::io::Result<()>,
    delays_ms: &[u64],
) -> std::io::Result<()> {
    let mut result = remove();
    for &delay in delays_ms {
        if !matches!(&result, Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty) {
            break;
        }
        std::thread::sleep(Duration::from_millis(delay));
        result = remove();
    }
    result
}

#[test]
fn fixture_cleanup_bounds_nonempty_retries_and_preserves_other_errors() {
    use std::io::ErrorKind;

    let (root, _cleanup) = FixtureRoot::create();
    let dir = root.join("child");
    std::fs::create_dir(&dir).unwrap();
    let marker = dir.join("sentinel");
    std::fs::write(&marker, "retained").unwrap();
    let mut calls = 0;
    let err = remove_after_close(
        || {
            calls += 1;
            std::fs::remove_dir(&dir)
        },
        &[0, 0],
    )
    .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::DirectoryNotEmpty);
    assert_eq!(calls, 3);

    calls = 0;
    let err = remove_after_close(
        || {
            calls += 1;
            Err(ErrorKind::PermissionDenied.into())
        },
        &[0, 0],
    )
    .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    assert_eq!(calls, 1);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "retained");

    calls = 0;
    remove_after_close(
        || {
            calls += 1;
            if calls == 2 {
                std::fs::remove_file(&marker)?;
            }
            std::fs::remove_dir(&dir)
        },
        &[0, 0],
    )
    .unwrap();
    assert_eq!(calls, 2);
    assert!(!dir.try_exists().unwrap());
}

impl Drop for FixtureRoot {
    fn drop(&mut self) {
        // Windows may defer a directory deletion until the last handle closes.
        let delays: &[u64] = if cfg!(windows) {
            &[10, 20, 40, 80, 160]
        } else {
            &[]
        };
        if let Err(error) = remove_after_close(|| std::fs::remove_dir_all(&self.0), delays) {
            if std::thread::panicking() {
                eprintln!("E2E cleanup failed during unwind: {error}");
            } else {
                panic!("E2E cleanup failed: {error}");
            }
        }
    }
}

#[test]
fn fixture_directory_preserves_collisions_and_cleans_on_exit_and_unwind() {
    let nonce = rand::random();
    let (root, guard) = FixtureRoot::reserve(nonce).unwrap();
    let marker = root.join("sentinel");
    std::fs::write(&marker, "retained").unwrap();
    assert!(
        matches!(FixtureRoot::reserve(nonce), Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists)
    );
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "retained");

    let (other, second) = FixtureRoot::create();
    assert_ne!(root, other);
    let stopped = std::panic::catch_unwind(move || {
        let _owned = second;
        panic!("simulated early test exit");
    });
    assert!(stopped.is_err());
    assert!(!other.try_exists().unwrap());
    assert!(root.is_dir());
    drop(guard);
    assert!(!root.try_exists().unwrap());
}

#[test]
fn daemon_diagnostic_is_bounded_and_reports_missing_log() {
    let (root, _cleanup) = FixtureRoot::create();
    let missing = daemon_diagnostic(&root);
    let mut raw = b"startup failure: port occupied\n".to_vec();
    raw.resize(8192, b'x');
    raw.extend_from_slice(b"outside-bound");
    std::fs::write(root.join("daemon.stderr"), raw).unwrap();
    let diagnostic = daemon_diagnostic(&root);

    assert!(missing.contains("stderr unavailable"));
    assert!(diagnostic.contains("truncated=true"));
    assert!(diagnostic.contains("startup failure: port occupied"));
    assert!(!diagnostic.contains("outside-bound"));
}

#[test]
fn daemon_diagnostic_preserves_both_generations() {
    let (root, _cleanup) = FixtureRoot::create();
    let mut initial = b"before interrupted publication\n".to_vec();
    initial.resize(8192, b'x');
    initial.extend_from_slice(b"initial-outside-bound");
    let mut restart = b"after restart\n".to_vec();
    restart.resize(8192, b'y');
    restart.extend_from_slice(b"restart-outside-bound");
    std::fs::write(root.join("daemon.stderr"), initial).unwrap();
    std::fs::write(root.join("daemon.restart.stderr"), restart).unwrap();
    let diagnostic = daemon_diagnostic(&root);

    assert!(diagnostic.contains("before interrupted publication"));
    assert!(diagnostic.contains("after restart"));
    assert_eq!(diagnostic.matches("truncated=true").count(), 2);
    assert!(!diagnostic.contains("outside-bound"));
}

#[test]
fn fixture_environment_uses_private_git_and_provider_configuration() {
    // This synchronous fixture also launches Git and Python. Coordinate its
    // startup with the Windows E2E fixtures; the re-entered test is a separate
    // process with its own mutex.
    let _startup_guard = if cfg!(windows) {
        Some(E2E_STARTUP.blocking_lock())
    } else {
        None
    };
    // Re-enter this exact test in a child with deliberately poisoned ambient
    // values. No process-global environment mutation in parallel libtest cases.
    if std::env::var("APOLLO_E2E_ENV_CHILD").as_deref() != Ok("1") {
        let (root, _cleanup) = FixtureRoot::create();
        prepare_fixture_environment(&root);
        let exe = std::env::current_exe().unwrap();
        let output = fixture_command(&root, exe.to_str().unwrap())
            .args([
                "--exact",
                "fixture_environment_uses_private_git_and_provider_configuration",
                "--nocapture",
            ])
            .env("APOLLO_E2E_ENV_CHILD", "1")
            .env("GH_TOKEN", "synthetic-token")
            .env("ANTHROPIC_API_KEY", "synthetic-key")
            .env("APOLLO_OFFICE_UPDATE_URL", "https://invalid.example")
            .env("APOLLO_OFFICE_UPDATE_DIR", "synthetic-dir")
            .env("APOLLO_OFFICE_UPDATE_PUBKEY", "synthetic-public")
            .env("APOLLO_OFFICE_BUILD_COMMIT", "synthetic-commit")
            .env("APOLLO_SIGNING_KEY_FILE", "synthetic-file")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "user.email")
            .env("GIT_CONFIG_VALUE_0", "ambient@example.invalid")
            .output()
            .unwrap();

        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
            "fixture environment child failed: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    assert_eq!(std::env::var("GH_TOKEN").as_deref(), Ok("synthetic-token"));
    assert_eq!(std::env::var("GIT_CONFIG_COUNT").as_deref(), Ok("1"));
    let (root, _cleanup) = FixtureRoot::create();
    prepare_fixture_environment(&root);
    {
        let output = fixture_command(&root, "git")
            .args(["config", "--global", "--list"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        let output = fixture_command(&root, "git")
            .args(["config", "--get", "user.email"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let output = fixture_command(&root, "git")
            .args(["config", "--global", "user.name", "Fixture only"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(std::fs::read_to_string(root.join("home/.gitconfig"))
            .unwrap()
            .contains("Fixture only"));
        let python = if cfg!(windows) { "python" } else { "python3" };
        let output = fixture_command(&root, python)
            .args([
                "-c",
                "import json, os; print(json.dumps(sorted(os.environ)))",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let keys: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
        for forbidden in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "SSH_AUTH_SOCK",
            "GIT_CONFIG_COUNT",
            "GIT_ASKPASS",
            "APOLLO_OFFICE_UPDATE_URL",
            "APOLLO_OFFICE_UPDATE_DIR",
            "APOLLO_OFFICE_BUILD_COMMIT",
            "APOLLO_SIGNING_KEY_FILE",
            "APOLLO_OFFICE_UPDATE_PUBKEY",
            "APOLLO_OFFICE_REMOTE",
            "APOLLO_E2E_ENV_CHILD",
        ] {
            assert!(!keys.iter().any(|key| key.eq_ignore_ascii_case(forbidden)));
        }
        let command = fixture_command(&root, "git");
        for (key, name) in [
            ("APOLLO_OFFICE_CODEX", "disabled-codex"),
            ("APOLLO_OFFICE_OPENCODE_SOCKET", "disabled-opencode.sock"),
        ] {
            assert!(command.get_envs().any(|(actual, value)| {
                actual == key && value == Some(root.join(name).as_os_str())
            }));
        }
        assert!(!root.join("disabled-codex").exists());
    }
}

#[cfg(windows)]
#[test]
fn windows_fixture_runs_the_same_installed_python_directly_and_through_cmd() {
    let (root, _cleanup) = FixtureRoot::create();
    prepare_fixture_environment(&root);
    let script = root.join("python check.py");
    std::fs::write(
        &script,
        r#"
import json, os, sys
print(json.dumps([sys.executable, os.environ["LOCALAPPDATA"],
                  os.environ["PYTHON_MANAGER_AUTOMATIC_INSTALL"]]))
"#,
    )
    .unwrap();
    let wrapper = wrap(&root, "check", &script);
    let installed = std::env::split_paths(windows_fixture_path())
        .next()
        .unwrap()
        .join("python.exe");
    let expected = json!([installed, root.join("home").join("localappdata"), "false"]);
    let mut direct = fixture_command(&root, FIXTURE_PYTHON);
    direct.arg(&script);
    for mut command in [direct, fixture_command(&root, wrapper.to_str().unwrap())] {
        let output = command.output().unwrap();
        assert!(output.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            expected
        );
    }
    assert!(!root.join("home/localappdata/Python").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn public_repo() {
    full_run(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn private_repo() {
    full_run(true).await;
}

// Write directly to stderr so successful libtest cases emit measurements
// without disabling capture for every test or exposing fixture diagnostics.
fn e2e_timing(case: &str, stage: &str, started: Instant) -> Instant {
    use std::io::Write as _;
    let now = Instant::now();
    let _ = writeln!(
        std::io::stderr().lock(),
        "CI E2E timing case={case} stage={stage} elapsed_ms={}",
        now.duration_since(started).as_millis()
    );
    now
}

async fn full_run(pv: bool) {
    let case = if pv { "private" } else { "public" };
    let total = Instant::now();
    let mut startup_guard = if cfg!(windows) {
        Some(E2E_STARTUP.lock().await)
    } else {
        None
    };
    let phase = if cfg!(windows) {
        e2e_timing(case, "startup_slot_wait", total)
    } else {
        total
    };
    // Drop the daemon and its open handles before removing the fixture tree.
    let (t, _cleanup) = FixtureRoot::create();
    prepare_fixture_environment(&t);
    let rm = t.join("remotes");
    let fk = t.join("ghd");
    std::fs::create_dir_all(rm.join("o")).unwrap();
    std::fs::create_dir_all(&fk).unwrap();
    let seed = t.join("seed");
    std::fs::create_dir_all(seed.join("t")).unwrap();
    std::fs::write(seed.join("add.sh"), "add() { echo $(( $1 - $2 )); }\n").unwrap();
    std::fs::write(
        seed.join("t/run.sh"),
        "e=0\nfor f in t/*_test.sh; do bash \"$f\" || e=1; done\nexit $e\n",
    )
    .unwrap();
    std::fs::write(seed.join("t/zero_test.sh"), "source ./add.sh\n[ \"$(add 0 0)\" = 0 ] && echo 'ok 1 - zero' || { echo 'not ok 1 - zero'; exit 1; }\n").unwrap();
    sh(&t, &seed, "git init -q -b main . && git -c user.name=t -c user.email=t@t add -A && git -c user.name=t -c user.email=t@t commit -q -m init");
    sh(
        &t,
        &rm.join("o"),
        &format!(
            "git clone -q --bare \"{}\" r.git",
            seed.display().to_string().replace('\\', "/")
        ),
    );
    let owned = json!({"number": 1, "title": "add subtracts instead of adding", "body": "`add 2 3` prints -1, expected 5.", "author": {"login": "o","id":1}, "updatedAt": "2026-01-01T00:00:00Z", "labels": [], "assignees": [], "url": "https://github.com/o/r/issues/1"});
    let mut external = owned.clone();
    external["number"] = json!(2);
    external["url"] = json!("https://github.com/o/r/issues/2");
    external["author"] = json!({"login":"outside","id":99});
    external["body"] = json!("UNAUTHORIZED_EXTERNAL_ISSUE");
    std::fs::write(fk.join("issues.json"), json!([owned, external]).to_string()).unwrap();
    let td = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests");
    let gw = wrap(&t, "gh", &td.join("fake-gh.py"));
    let cw = wrap(&t, "claude", &td.join("fake-claude.py"));
    let gitw = wrap(&t, "git-f05", &td.join("fake-git-f05.py"));
    if startup_guard.is_none() {
        startup_guard = Some(E2E_STARTUP.lock().await);
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let data = t.join("data");
    let exe = env!("CARGO_BIN_EXE_apollo-office");
    let envs = [
        ("APOLLO_OFFICE_GH", gw.display().to_string()),
        ("APOLLO_OFFICE_CLAUDE", cw.display().to_string()),
        ("APOLLO_OFFICE_REMOTE", furl(&rm)),
        ("APOLLO_OFFICE_FAST", "1".into()),
        ("FAKE_GH_DIR", fk.display().to_string()),
        ("FAKE_GH_PRIVATE", if pv { "1".into() } else { "0".into() }),
        ("APOLLO_OFFICE_GIT", gitw.display().to_string()),
        (
            "FAKE_GH_PUSH_FAULT",
            if pv { "0".into() } else { "1".into() },
        ),
        (
            "FAKE_GH_FAIL_RECEIPT_ONCE",
            if pv { "1".into() } else { "0".into() },
        ),
        (
            "FAKE_GH_FAIL_CREATION_RECEIPT",
            if pv { "1".into() } else { "0".into() },
        ),
    ];
    let spawn_server = |log_name: &str| {
        let log = std::fs::File::create(t.join(log_name)).unwrap();
        FixtureDaemon::spawn(&t, exe, |command| {
            command
                .args([
                    "--data",
                    &data.display().to_string(),
                    "--port",
                    &port.to_string(),
                    "--quiet",
                ])
                .envs(envs.iter().cloned())
                .stdout(Stdio::null())
                .stderr(Stdio::from(log));
        })
        .unwrap()
    };
    let mut server = spawn_server("daemon.stderr");
    let phase = e2e_timing(case, "fixture_setup", phase);
    let o = format!("http://127.0.0.1:{port}");
    let c = reqwest::Client::builder()
        // All fixture HTTP requests are loopback; never use a host proxy.
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let started = Instant::now();
    loop {
        assert_daemon_running(&mut server, &t);
        if let Ok(response) = c.get(format!("{o}/api/state")).send().await {
            assert_eq!(response.status().as_u16(), 401);
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "Apollo Office did not become ready; {}",
            daemon_diagnostic(&t)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let l = fixture_command(&t, exe)
        .args(["--data", &data.display().to_string(), "login-link"])
        .output()
        .unwrap();
    assert!(
        l.status.success(),
        "login-link command failed: {}",
        String::from_utf8_lossy(&l.stderr)
    );
    let l = String::from_utf8_lossy(&l.stdout)
        .lines()
        .find(|x| x.starts_with("http"))
        .unwrap()
        .trim()
        .to_string();
    let r = c.post(&l).header("origin", &o).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 303);
    let ck = r
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let get = |p: &str| {
        let c = c.clone();
        let u = format!("{o}{p}");
        let ck = ck.clone();
        async move {
            c.get(u)
                .header("cookie", ck)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    let post = |p: &str, b: Value| {
        let c = c.clone();
        let u = format!("{o}{p}");
        let ck = ck.clone();
        let o = o.clone();
        let fixture = fk.clone();
        let op = b["op"].as_str().unwrap_or("").to_string();
        let endpoint = p.to_string();
        async move {
            let started = Instant::now();
            c.post(u)
                .header("cookie", ck)
                .header("origin", o)
                .header("x-ao", "1")
                .json(&b)
                .send()
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "POST {endpoint} op={op} after {:?}: {error}; {}",
                        started.elapsed(),
                        repo_fixture_progress(&fixture)
                    )
                })
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    assert_eq!(
        c.get(format!("{o}/api/state"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        c.post(format!("{o}/api/act"))
            .header("cookie", &ck)
            .header("origin", "http://evil.example")
            .header("x-ao", "1")
            .json(&json!({"a": "pause", "on": true}))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );
    if !cfg!(windows) {
        drop(startup_guard.take());
    }
    let phase = e2e_timing(case, "readiness_auth", phase);
    let h = post(
        "/api/host",
        json!({"op": "set", "id": "local", "dk": false}),
    )
    .await;
    assert!(h["error"].is_string(), "direct mode must need confirmation");
    let h = post(
        "/api/host",
        json!({"op": "set", "id": "local", "dk": false, "raw": true, "ln": 1}),
    )
    .await;
    assert_eq!(h["ok"], true, "{h}");
    let denied = post("/api/repo", json!({"op":"add","full":"tester/r"})).await;
    assert_eq!(
        denied["error"], "repository ownership not confirmed",
        "{denied}"
    );
    let registration = rusqlite::Connection::open(data.join("office.db")).unwrap();
    assert_eq!(
        registration
            .query_row("select count(*) from rp", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        0
    );
    let a = post("/api/repo", json!({"op":"add","full":"o/r"})).await;
    assert_eq!(a["full"], "o/r", "{a}");
    assert_eq!(
        registration
            .query_row("select on_ from rp where full='o/r'", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let settings = json!({"op":"set","full":"o/r","ci":"bash t/run.sh","hunt":false,"on_":true});
    std::fs::write(fk.join("foreign-owner"), "").unwrap();
    let rejected = post("/api/repo", settings.clone()).await;
    assert_eq!(rejected["error"], "repository ownership not confirmed");
    assert_eq!(
        registration
            .query_row("select count(*) from repository_bindings", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    std::fs::remove_file(fk.join("foreign-owner")).unwrap();
    let saved = post("/api/repo", settings).await;
    assert!(saved.get("error").is_none(), "{saved}");
    assert_eq!(registration.query_row("select count(*) from repository_bindings where full='o/r' and owner_id=1 and repository_id=2 and approved=1",[], |row|row.get::<_,i64>(0)).unwrap(),1);
    drop(registration);
    let phase = e2e_timing(case, "registration", phase);
    drop(startup_guard);
    let t0 = Instant::now();
    let jid = loop {
        let s = get("/api/state").await;
        if let Some(j) = s["q"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["st"] == "approve")
        {
            break j["id"].as_i64().unwrap();
        }
        if let Some(j) = s["dn"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["st"] == "drop")
        {
            panic!("dropped: {j}\n{}", s["ev"]);
        }
        assert!(
            t0.elapsed() < Duration::from_secs(240),
            "no approval in time: {}; {}",
            s["ev"],
            daemon_diagnostic(&t)
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let j = get(&format!("/api/job?id={jid}")).await;
    let pb = j["pb"].as_str().unwrap();
    assert!(pb.starts_with("Fixes #1"), "{pb}");
    assert!(
        pb.contains("`adds two numbers`: fails on `main` without the fix"),
        "{pb}"
    );
    assert!(pb.contains("`bash t/run.sh` passes."), "{pb}");
    assert!(pb.contains("Generated with AI by [ApolloOffice]"), "{pb}");
    assert!(
        j["df"]
            .as_str()
            .unwrap()
            .contains("+add() { echo $(( $1 + $2 )); }"),
        "{}",
        j["df"]
    );
    let phase = e2e_timing(case, "pipeline_to_approval", phase);
    let r = post(
        "/api/act",
        json!({"a": "approve", "id": jid, "pt": "Make add sum its arguments"}),
    )
    .await;
    assert!(r["error"].is_null(), "{r}");
    // Concurrent network probes can defer submission with 30/60/120s
    // backoffs. Private fixtures also inject a receipt failure and may
    // need the next 240s retry. Keep bounded deadlines and all assertions.
    let submission_timeout = Duration::from_secs(if pv { 540 } else { 300 });
    let t0 = Instant::now();
    // Read through a separate SQLite connection: the candidate intent must
    // be durable before the fixture releases the original push process.
    let read_job = || -> (String, Value) {
        let db = rusqlite::Connection::open_with_flags(
            data.join("office.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        db.busy_timeout(Duration::from_secs(2)).unwrap();
        let (state, raw): (String, String) = db
            .query_row("select st,d from jobs where id=?", [jid], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        (state, serde_json::from_str(&raw).unwrap())
    };
    let interrupted_intent = if !pv {
        while !fk.join("push-receipt-fault").is_file() {
            assert_daemon_running(&mut server, &t);
            assert!(
                t0.elapsed() < submission_timeout,
                "push was never dispatched; {}",
                daemon_diagnostic(&t)
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let (state, before) = read_job();
        assert_eq!(state, "submit");
        assert_eq!(before["ap"], true);
        assert!(before["published_sha"].is_null());
        let intent = before["fix_push_intent"].clone();
        assert_eq!(intent["publication"]["job"], jid);
        assert_eq!(intent["publication"]["head"], "o/r");
        let branch = intent["publication"]["branch"].as_str().unwrap();
        let head = fixture_command(&t, "git")
            .args([
                "--git-dir",
                &rm.join("o/r.git").display().to_string(),
                "rev-parse",
                &format!("refs/heads/{branch}"),
            ])
            .output()
            .unwrap();
        assert!(head.status.success());
        assert_eq!(
            intent["publication"]["head_sha"],
            String::from_utf8_lossy(&head.stdout).trim()
        );
        assert!(!fk.join("prs.json").is_file());
        assert!(!fk.join("push-receipt-released").exists());
        // Child::kill is SIGKILL on Unix and TerminateProcess on Windows.
        // No graceful shutdown or persisted result may precede the restart.
        let restart_guard = E2E_STARTUP.lock().await;
        server.kill_daemon().unwrap();
        let (state, after) = read_job();
        assert_eq!(state, "submit");
        assert_eq!(after["fix_push_intent"], intent);
        assert_eq!(after["ap"], true);
        assert!(after["published_sha"].is_null());
        std::fs::write(fk.join("push-receipt-released"), "").unwrap();
        assert!(!fk.join("push-receipt-gate-timed-out").exists());
        server = spawn_server("daemon.restart.stderr");
        let restarted = Instant::now();
        loop {
            assert_daemon_running(&mut server, &t);
            if let Ok(response) = c
                .get(format!("{o}/api/state"))
                .header("cookie", &ck)
                .send()
                .await
            {
                assert_eq!(response.status().as_u16(), 200);
                break;
            }
            assert!(
                restarted.elapsed() < Duration::from_secs(30),
                "daemon restart not ready; {}",
                daemon_diagnostic(&t)
            );
            assert!(
                t0.elapsed() < submission_timeout,
                "submission deadline exceeded during restart; {}",
                daemon_diagnostic(&t)
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        drop(restart_guard);
        Some(intent)
    } else {
        None
    };
    loop {
        let s = get("/api/state").await;
        if let Some(x) = s["dn"].as_array().unwrap().iter().find(|x| x["id"] == jid) {
            assert_eq!(x["st"], "done", "{x}\n{}", s["ev"]);
            break;
        }
        assert!(
            t0.elapsed() < submission_timeout,
            "not submitted: {}; {}",
            s["ev"],
            daemon_diagnostic(&t)
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let phase = e2e_timing(case, "submission_and_recovery", phase);
    let ps: Value =
        serde_json::from_str(&std::fs::read_to_string(fk.join("prs.json")).unwrap()).unwrap();
    assert_eq!(ps.as_array().unwrap().len(), 1);
    assert!(!fk.join("external-input").exists());
    let calls: Vec<Vec<String>> = std::fs::read_dir(fk.join("calls"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| {
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap_or_else(|error| {
                panic!("invalid CLI call record {}: {error}", path.display())
            })
        })
        .collect();
    assert_eq!(
        calls
            .iter()
            .filter(|args| args.starts_with(&["pr".into(), "create".into()]))
            .count(),
        1,
        "retry must not create another PR"
    );
    if pv {
        let creation_fault: Value = serde_json::from_str(
            &std::fs::read_to_string(fk.join("creation-receipt-fault.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(creation_fault["number"], 100);
        assert!(
            std::fs::read_dir(fk.join("creation-recovery-inventories"))
                .unwrap()
                .count()
                >= 2,
            "lost creation response must be reconciled by two subsequent inventories"
        );
        let fault: Value =
            serde_json::from_str(&std::fs::read_to_string(fk.join("receipt-fault.json")).unwrap())
                .unwrap();
        assert_eq!(fault["main_advanced"], true);
        assert!(
            calls
                .iter()
                .filter(|args| args.starts_with(&["api".into(), "repos/o/r/pulls/100".into()]))
                .count()
                >= 2,
            "recovery must verify the original PR again"
        );
    }
    if !pv {
        assert_eq!(
            calls
                .iter()
                .filter(|args| args.starts_with(&[
                    "api".into(),
                    "-X".into(),
                    "POST".into(),
                    "repos/o/r/forks".into(),
                ]))
                .count(),
            0,
            "foreign fork creation must never be attempted"
        );
        assert!(!fk.join("fork-receipt-fault.json").is_file());
        assert_eq!(
            std::fs::read_dir(fk.join("push-dispatches"))
                .unwrap()
                .count(),
            1,
            "push must not be dispatched twice, even if a retry would be a no-op"
        );
        assert!(fk.join("push-receipt-fault").is_file());
        assert!(fk.join("push-observation-fault").is_file());
        assert!(fk.join("push-recovery-observed").is_file());
        assert!(!fk.join("push-receipt-gate-timed-out").exists());
        let (state, finished) = read_job();
        assert_eq!(state, "done");
        assert_eq!(finished["ap"], true);
        let original = interrupted_intent.as_ref().unwrap();
        assert_eq!(
            finished["published_sha"],
            original["publication"]["head_sha"]
        );
        let db = rusqlite::Connection::open_with_flags(
            data.join("office.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let jobs: i64 = db
            .query_row(
                "select count(*) from jobs where repo='o/r' and kind='fix' and num=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(jobs, 1, "restart must not queue a duplicate fix");
    }
    assert_eq!(ps[0]["head_repo"], "o/r");
    let db = rusqlite::Connection::open_with_flags(
        data.join("office.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    assert_eq!(
        db.query_row("select count(*) from jobs where num=2", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "select count(*) from github_issues where num=2",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert!(!calls.iter().any(|args| args
        .iter()
        .any(|arg| arg.contains("/issues/2/") || arg.contains("repos/tester/r/contents"))));
    assert_eq!(ps[0]["base"], "main");
    assert_eq!(ps[0]["title"], "Make add sum its arguments");
    let submitted_body = ps[0]["body"].as_str().unwrap();
    assert!(submitted_body.starts_with("Fixes #1"), "{submitted_body}");
    assert!(submitted_body.contains("\n\n"), "{submitted_body}");
    assert!(
        submitted_body.contains("`bash t/run.sh` passes."),
        "{submitted_body}"
    );
    let br = ps[0]["head"].as_str().unwrap().to_string();
    assert!(br.starts_with("fix/1-"), "{br}");
    let published = rm.join("o/r.git");
    assert!(
        !rm.join("tester/r.git").exists(),
        "no fork or foreign checkout"
    );
    let o = fixture_command(&t, "git")
        .args([
            "--git-dir",
            &published.display().to_string(),
            "log",
            "-1",
            "--format=%B",
            &br,
        ])
        .output()
        .unwrap();
    let m = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        m.starts_with("fix: Make add sum its arguments\n\nFixes #1"),
        "{m}"
    );
    assert!(
        m.contains("Co-Authored-By: Claude Sonnet 5.5 <noreply@anthropic.com>"),
        "{m}"
    );
    assert!(
        m.contains("Co-Authored-By: Claude Haiku 5.5 <noreply@anthropic.com>"),
        "{m}"
    );
    let o = fixture_command(&t, "git")
        .args([
            "--git-dir",
            &published.display().to_string(),
            "show",
            &format!("{br}:add.sh"),
        ])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&o.stdout).contains("$1 + $2"));
    let s = get("/api/state").await;
    assert_eq!(s["pr"][0]["num"], 100);
    drop(server);
    #[cfg(any(windows, target_os = "linux"))]
    verify_finished_calls(&fk);
    e2e_timing(case, "verification", phase);
    e2e_timing(case, "total", total);
}
