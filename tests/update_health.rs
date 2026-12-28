// Process-level acceptance of the post-install health gate: the real binary
// is the "installed update". A previous executable records its relaunch on
// Windows (compiled PE) and Unix (a shell fixture).

use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn asset() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" if cfg!(windows) => "apollo-office-windows-arm64.exe",
        _ if cfg!(windows) => "apollo-office-windows-x64.exe",
        "aarch64" if cfg!(target_os = "macos") => "apollo-office-macos-arm64",
        _ if cfg!(target_os = "macos") => "apollo-office-macos-x64",
        "aarch64" => "apollo-office-linux-arm64",
        _ => "apollo-office-linux-x64",
    }
}

fn sha(path: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
}

struct Install {
    _fixture: Fixture,
    root: PathBuf,
    data: PathBuf,
    me: PathBuf,
    snapshot: Vec<u8>,
    previous_sha: String,
}

#[cfg(unix)]
fn previous_executable(root: &Path, previous: &Path) {
    std::fs::write(
        previous,
        format!(
            "#!/bin/sh\necho \"previous $*\" > '{}'\n",
            root.join("relaunched").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(previous, std::fs::Permissions::from_mode(0o755)).unwrap();
}
#[cfg(windows)]
fn previous_executable(root: &Path, previous: &Path) {
    // A real PE process makes a successful Windows CreateProcess observable.
    let src = root.join("previous.rs");
    std::fs::write(
        &src,
        r#"
fn main() {
    let dir = std::env::current_exe().unwrap();
    let args = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    std::fs::write(dir.parent().unwrap().join("relaunched"), format!("previous {args}")).unwrap();
}"#,
    )
    .unwrap();
    let result = Command::new("rustc")
        .arg("--edition=2021")
        .arg(&src)
        .arg("-o")
        .arg(previous)
        .env_remove("RUSTFLAGS")
        .env_remove("RUSTC_WRAPPER")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

// Lay out exactly what replace_verified_update leaves behind: the installed
// executable, a recovery pair with receipt and the pending marker.
fn installed(name: &str, starts: u64) -> Install {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "{name}-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    let fixture = Fixture(root.clone());
    let data = root.join("data");
    #[cfg(windows)]
    assert!(
        std::process::Command::new(env!("CARGO_BIN_EXE_apollo-office"))
            .arg("--data")
            .arg(&data)
            .arg("init-storage")
            .status()
            .unwrap()
            .success()
    );
    let recovery_name = format!("update-backup-{}", hex::encode(rand::random::<[u8; 16]>()));
    let recovery = data.join(&recovery_name);
    std::fs::create_dir_all(&recovery).unwrap();
    let me = root.join(if cfg!(windows) {
        "office.exe"
    } else {
        "office"
    });
    std::fs::copy(env!("CARGO_BIN_EXE_apollo-office"), &me).unwrap();
    let previous = recovery.join(me.file_name().unwrap());
    previous_executable(&root, &previous);
    let database = recovery.join("office.db");
    let c = rusqlite::Connection::open(&database).unwrap();
    c.execute_batch("create table kv(k text primary key, v text); insert into kv values('fixture','\"before\"');")
        .unwrap();
    drop(c);
    let receipt = serde_json::json!({
        "format": 1,
        "asset": asset(),
        "schema": 0,
        "database_sha256": sha(&database),
        "executable_sha256": sha(&previous)
    });
    std::fs::write(recovery.join("recovery.json"), receipt.to_string()).unwrap();
    let marker = serde_json::json!({
        "format": 1,
        "recovery": recovery_name,
        "from": "0.0.1",
        "executable_sha256": sha(&me),
        "starts": starts
    });
    std::fs::write(data.join("update-pending.json"), marker.to_string()).unwrap();
    let snapshot = std::fs::read(&database).unwrap();
    Install {
        _fixture: fixture,
        root,
        data,
        me,
        snapshot,
        previous_sha: sha(&previous),
    }
}

fn run(install: &Install) -> std::process::Child {
    let mut command = Command::new(&install.me);
    for (name, _) in std::env::vars_os() {
        let key = name.to_string_lossy().to_ascii_uppercase();
        if key.starts_with("APOLLO_")
            || key.starts_with("GH_")
            || key.starts_with("GITHUB_")
            || key.starts_with("GIT_")
            || key.ends_with("_API_KEY")
        {
            command.env_remove(name);
        }
    }
    command
        .env("GH_CONFIG_DIR", install.root.join("gh"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("--data")
        .arg(&install.data)
        .args(["--port", "0", "--quiet"])
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn failed_dirs(data: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(data)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("update-failed-")
        })
        .collect()
}

fn assert_relaunched(install: &Install, output: &std::process::Output) -> PathBuf {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("rolled back in place"), "{stderr}");
    // The restored previous executable was relaunched with the same arguments.
    let relaunched = std::fs::read_to_string(install.root.join("relaunched")).unwrap();
    assert!(relaunched.starts_with("previous --data"), "{relaunched}");
    assert_eq!(sha(&install.me), install.previous_sha);
    #[cfg(unix)]
    assert!(std::fs::read_to_string(&install.me)
        .unwrap()
        .starts_with("#!/bin/sh"));
    assert_eq!(
        std::fs::read(install.data.join("office.db")).unwrap(),
        install.snapshot
    );
    assert!(!install.data.join("update-pending.json").exists());
    let failed = failed_dirs(&install.data);
    assert_eq!(failed.len(), 1);
    failed[0].join("office.db")
}

fn assert_rolled_back(install: &Install, output: std::process::Output, failed_db: &[u8]) {
    let path = assert_relaunched(install, &output);
    assert_eq!(std::fs::read(path).unwrap(), failed_db);
}

#[test]
fn database_with_a_broken_reference_rolls_back_before_health_confirmation() {
    let install = installed("update-reference", 0);
    let path = install.data.join("office.db");
    std::fs::write(&path, &install.snapshot).unwrap();
    let c = rusqlite::Connection::open(&path).unwrap();
    // Simulate historical data from a different writer. The service will
    // migrate a structurally valid DB with one unresolved reference.
    c.execute_batch(
        "pragma foreign_keys=off;
      create table fixture_parent(id integer primary key);
      create table fixture_link(id integer primary key references fixture_parent(id));
      insert into fixture_link values (7);",
    )
    .unwrap();
    let quick: String = c
        .query_row("pragma quick_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(quick, "ok");
    drop(c);
    let mut child = run(&install);
    let deadline = Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("update with inconsistent database did not roll back");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("update health confirmation failed: database relationship check failed"),
        "{stderr}"
    );
    assert!(!stderr.contains("confirmed healthy") && !stderr.contains("fixture_link"));
    let failed = assert_relaunched(&install, &output);
    let c =
        rusqlite::Connection::open_with_flags(failed, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let issue: String = c
        .query_row("pragma foreign_key_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(issue, "fixture_link");
    let records: i64 = c
        .query_row(
            "select count(*) from kv where k='upd_confirmed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(records, 0);
}

#[test]
fn unhealthy_first_start_rolls_back_in_place_and_relaunches_previous() {
    let install = installed("update-health-unhealthy", 0);
    // The new executable cannot open this database: health is never confirmed.
    std::fs::write(install.data.join("office.db"), b"not a database").unwrap();
    let output = run(&install).wait_with_output().unwrap();
    assert_rolled_back(&install, output, b"not a database");
}

#[test]
fn start_after_unconfirmed_attempt_rolls_back_before_opening_the_database() {
    let install = installed("update-health-crashed", 1);
    // A previous start migrated/wrote and died before confirmation.
    std::fs::write(install.data.join("office.db"), b"left by crashed start").unwrap();
    let output = run(&install).wait_with_output().unwrap();
    assert_rolled_back(&install, output, b"left by crashed start");
}

// Unlinking the pending marker precedes the directory sync, readback and
// confirmation diagnostic. Only the serving loop runs after all three.
fn serves_authenticated_api(install: &Install, deadline: Instant) -> Option<bool> {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, SocketAddr, TcpStream};
    let c = rusqlite::Connection::open_with_flags(
        install.data.join("office.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    c.busy_timeout(Duration::ZERO).ok()?;
    let raw: String = c
        .query_row("select v from kv where k='port'", [], |row| row.get(0))
        .ok()?;
    let port = serde_json::from_str::<u16>(&raw).ok().filter(|p| *p > 0)?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let timeout = || {
        deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(1))
    };
    let mut stream = TcpStream::connect_timeout(&addr, timeout()).ok()?;
    stream.set_write_timeout(Some(timeout())).ok()?;
    write!(
        &mut stream,
        "GET /api/cfg HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    stream.set_read_timeout(Some(timeout())).ok()?;
    let mut head = [0; 12];
    stream.read_exact(&mut head).ok()?;
    Some(&head == b"HTTP/1.1 401")
}

fn wait_for_server(install: &Install, child: &mut std::process::Child) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("server exited before confirming health: {status}")
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("no health confirmation and authenticated HTTP readiness")
        }
        if !install
            .data
            .join("update-pending.json")
            .try_exists()
            .unwrap()
        {
            match serves_authenticated_api(install, deadline) {
                Some(true) => return,
                Some(false) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("unexpected unauthenticated dashboard response")
                }
                None => {}
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn healthy_first_start_confirms_before_serving_and_keeps_update() {
    let install = installed("update-health-healthy", 0);
    std::fs::copy(
        install.data.join(format!(
            "{}/office.db",
            serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(install.data.join("update-pending.json")).unwrap()
            )
            .unwrap()["recovery"]
                .as_str()
                .unwrap()
        )),
        install.data.join("office.db"),
    )
    .unwrap();
    let installed_sha = sha(&install.me);
    let mut child = run(&install);
    wait_for_server(&install, &mut child);
    // Still running the new executable after confirmation.
    std::thread::sleep(Duration::from_millis(300));
    assert!(child.try_wait().unwrap().is_none());
    child.kill().unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("confirmed healthy"), "{stderr}");
    assert_eq!(sha(&install.me), installed_sha);
    assert!(!install.root.join("relaunched").exists());
    assert!(failed_dirs(&install.data).is_empty());
    let c = rusqlite::Connection::open_with_flags(
        install.data.join("office.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let record: String = c
        .query_row("select v from kv where k='upd_confirmed'", [], |r| r.get(0))
        .unwrap();
    let record: serde_json::Value = serde_json::from_str(&record).unwrap();
    assert_eq!(record["from"], "0.0.1");
    assert_eq!(record["executable_sha256"], installed_sha);
    // A restart after confirmation is a normal start.
    let mut again = run(&install);
    wait_for_server(&install, &mut again);
    std::thread::sleep(Duration::from_secs(2));
    assert!(again.try_wait().unwrap().is_none());
    again.kill().unwrap();
    again.wait().unwrap();
    assert!(!install.root.join("relaunched").exists());
}
