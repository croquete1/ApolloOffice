#![cfg(any(windows, target_os = "linux"))]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "inspect_host/launch.rs"]
mod launch;

const PRIVATE: &str = "private-fixture-must-not-be-in-output";

fn new_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "inventory-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ))
}

fn inspect(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_apollo-office"));
    command
        .env_clear()
        .arg("--data")
        .arg(dir)
        .arg("inspect-host");
    for name in ["SystemRoot", "WINDIR", "TEMP", "TMP", "TMPDIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .env("GH_TOKEN", PRIVATE)
        .env("APOLLO_OFFICE_COORDINATION_TOKEN_FILE", PRIVATE)
        .env("APOLLO_OFFICE_DOCKER", "missing-docker")
        .env("APOLLO_OFFICE_VPN_ADDR", PRIVATE);
    command
}

fn result(cmd: &mut Command, valid: bool) -> Value {
    let output = cmd.output().unwrap();
    let err = String::from_utf8(output.stderr).unwrap();
    let out = String::from_utf8(output.stdout).unwrap();
    assert!(!err.contains(PRIVATE) && !out.contains(PRIVATE));
    assert_eq!(output.status.success(), valid, "{err}");
    if !valid {
        assert_eq!(
            output.status.code(),
            Some(1),
            "expected a verification error"
        );
        assert!(out.is_empty());
        assert!(!err.is_empty());
        return Value::Null;
    }
    assert!(err.is_empty(), "{err}");
    assert_eq!(out.lines().count(), 1);
    let parsed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["format"], "apollo-office.host-inventory/v1");
    assert_eq!(parsed["scope"], "inventory_only");
    assert_eq!(parsed["production_authorized"], false);
    assert!(parsed["review_required"]
        .as_array()
        .is_some_and(|v| !v.is_empty()));
    parsed
}

#[test]
fn operating_system_is_observed_without_credentials_data_or_worker() {
    let dir = new_dir();
    let report = result(&mut inspect(&dir), true);
    let system = &report["system"];
    assert_eq!(system["family"], std::env::consts::OS);
    for field in ["architecture", "distribution", "version", "running_kernel"] {
        let value = system[field].as_str().unwrap();
        assert!(!value.is_empty() && value.len() <= 128);
    }
    assert!(system["privileged"].is_boolean());
    assert!(report["native_x64"].is_boolean());
    #[cfg(target_os = "linux")]
    assert_eq!(
        system["running_kernel"],
        std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .unwrap()
            .trim()
    );
    #[cfg(windows)]
    {
        let build = system["registered_build"]
            .as_str()
            .unwrap()
            .split_once('.')
            .unwrap();
        assert_eq!(
            system["running_kernel"]
                .as_str()
                .unwrap()
                .rsplit('.')
                .next(),
            Some(build.0)
        );
        assert!(build.1.parse::<u32>().unwrap() > 0);
    }
    assert!(report["docker"].is_null() && report["wireguard"].is_null());
    for key in ["installed_release", "worker_approval", "vpn_identity"] {
        assert!(report.get(key).is_none());
    }
    assert!(!dir.exists());
}

#[test]
fn missing_local_proofs_cannot_initialize_storage_or_produce_partial_reports() {
    let dir = new_dir();
    for option in ["--installed-release", "--approved-worker", "--vpn-identity"] {
        result(inspect(&dir).arg(option), false);
        assert!(!dir.exists());
    }
    let mut command = inspect(&dir);
    result(
        command.env("APOLLO_OFFICE_WORKER_APPROVAL", PRIVATE).args([
            "--installed-release",
            "--approved-worker",
            "--vpn-identity",
            "--vpn",
        ]),
        false,
    );
    assert!(!dir.exists());
}

#[test]
fn malformed_tunnel_or_nonlocal_engine_cannot_return_partial_success() {
    let dir = new_dir();
    result(inspect(&dir).arg("--vpn"), false);
    result(
        inspect(&dir)
            .arg("--docker")
            .env("DOCKER_HOST", format!("ssh://{PRIVATE}")),
        false,
    );
    result(
        inspect(&dir)
            .arg("--docker")
            .env("APOLLO_OFFICE_WORKER_IMAGE_ID", "latest"),
        false,
    );
    assert!(!dir.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn relative_or_writable_engine_helper_never_runs_and_pinning_requires_image_evidence() {
    use std::os::unix::fs::PermissionsExt;
    let root = new_dir();
    std::fs::create_dir(&root).unwrap();
    let data = root.join("data");
    let program = root.join("fixture");
    let marker = root.join("observed");
    let run = |exe: &Path| {
        let mut c = inspect(&data);
        c.current_dir(&root)
            .env("APOLLO_OFFICE_DOCKER", exe)
            .arg("--docker");
        c
    };
    std::fs::write(
        &program,
        r#"#!/bin/sh
echo called >> observed
test -z "$GH_TOKEN$APOLLO_OFFICE_COORDINATION_TOKEN_FILE$APOLLO_OFFICE_VPN_ADDR" || exit 1
test "$1" = --host=unix:///var/run/docker.sock || exit 1
test "$3" = info || exit 1
echo '["linux","x86_64",2,8589934592,"2",["name=seccomp,profile=builtin"],"6.18.1","29.10.2"]'
"#,
    )
    .unwrap();
    for (mode, executable) in [(0o700, Path::new("./fixture")), (0o722, program.as_path())] {
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(mode)).unwrap();
        result(&mut run(executable), false);
        assert!(!marker.exists());
    }
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    result(
        run(&program).env("DOCKER_HOST", "tcp://127.0.0.1:1234"),
        false,
    );
    assert!(!marker.exists());
    result(
        run(&program).arg("--approved-worker").env(
            "APOLLO_OFFICE_WORKER_IMAGE_ID",
            format!("sha256:{}", "a".repeat(64)),
        ),
        false,
    );
    assert!(!marker.exists());
    let report = result(&mut run(&program), true);
    assert!(report["docker"]["image_id"].is_null());
    assert!(report["docker"]["worker_tools"].is_null());
    assert_eq!(report["docker"]["linux_kernel"], "6.18.1");
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "called\n");
    let pin = format!("sha256:{}", "a".repeat(64));
    result(
        run(&program).env("APOLLO_OFFICE_WORKER_IMAGE_ID", pin),
        false,
    );
    assert_eq!(
        std::fs::read_to_string(marker).unwrap(),
        "called\n".repeat(3)
    );
    assert!(!data.exists());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn sqlite_runtime_is_observed_in_memory_before_initializing_storage() {
    let dir = new_dir();
    let prior = result(&mut inspect(&dir), true);
    assert!(prior.get("sqlite_runtime").is_none());
    let report = result(inspect(&dir).arg("--sqlite-runtime"), true);
    assert_eq!(
        report["sqlite_runtime"],
        serde_json::json!({
            "scope":"memory_only",
            "source_id":"2026-12-07 14:18:39 c63252be05c68d554991a6c822b67595ea358916c16f2c27d1c611000e56a985",
            "version":"3.55.0",
            "version_number":3055000,
            "defensive":true,"trusted_schema":false,"writable_schema":false,
            "double_quoted_dml":false,"double_quoted_ddl":false,
            "attach_create":false,"attach_write":false,
            "secure_delete":true,"omit_load_extension":true,
            "fts_modules":0,"load_extension_functions":0,
            "json_triggers_ok":true,"quick_check_ok":true
        })
    );
    assert!(!dir.exists());
}
