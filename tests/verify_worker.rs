//! This CLI must not initialize a data directory, launch the scheduler or
//! echo credentials. Positive coverage uses the disposable real Docker worker.
use std::path::PathBuf;
use std::process::Command;

#[test]
fn verify_worker_fails_closed_before_service_initialization() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "no-service-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    let digest = format!("sha256:{}", "a".repeat(64));
    let private = "must-not-appear";
    for (pin, host, message) in [
        (None, None, "APOLLO_OFFICE_WORKER_IMAGE_ID is required"),
        (Some("latest"), None, "could not be verified"),
        (
            Some(digest.as_str()),
            Some("tcp://must-not-appear.invalid:2375"),
            "could not be verified",
        ),
        (
            Some(digest.as_str()),
            None,
            "Private Docker worker unavailable",
        ),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_apollo-office"));
        command
            .env_clear()
            .arg("--data")
            .arg(&dir)
            .arg("verify-worker")
            .env("APOLLO_OFFICE_DOCKER", dir.join("absent-docker"))
            .env("GH_TOKEN", private);
        for key in ["SystemRoot", "WINDIR", "TEMP", "TMP", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        if let Some(value) = pin {
            command.env("APOLLO_OFFICE_WORKER_IMAGE_ID", value);
        }
        if let Some(value) = host {
            command.env("DOCKER_HOST", value);
        }
        let output = command.output().unwrap();
        let err = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(err.contains(message), "{err}");
        assert!(!err.contains(private) && !err.contains(&digest));
        assert!(!dir.exists());
    }
}
