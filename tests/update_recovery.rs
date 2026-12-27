use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::process::Command;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn recovery_command_exports_verified_pair_without_opening_live_database() {
    let fixture = Fixture(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "update-recovery-{}",
        hex::encode(rand::random::<[u8; 16]>())
    )));
    let backup = fixture.0.join("backup");
    let live = fixture.0.join("live");
    let destination = fixture.0.join("export");
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(live.join("office.db"), b"live sentinel").unwrap();
    let database = backup.join("office.db");
    let c = rusqlite::Connection::open(&database).unwrap();
    c.execute_batch("create table fixture(value text); insert into fixture values('before'); pragma user_version=17;").unwrap();
    drop(c);
    let executable = if cfg!(windows) {
        "office.exe"
    } else {
        "office"
    };
    std::fs::write(backup.join(executable), b"previous executable").unwrap();
    let asset = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "aarch64") => "apollo-office-windows-arm64.exe",
        ("windows", _) => "apollo-office-windows-x64.exe",
        ("macos", "aarch64") => "apollo-office-macos-arm64",
        ("macos", _) => "apollo-office-macos-x64",
        ("linux", "aarch64") => "apollo-office-linux-arm64",
        _ => "apollo-office-linux-x64",
    };
    let receipt = serde_json::json!({
        "format": 1,
        "asset": asset,
        "schema": 17,
        "database_sha256": hex::encode(Sha256::digest(std::fs::read(&database).unwrap())),
        "executable_sha256": hex::encode(Sha256::digest(b"previous executable"))
    });
    std::fs::write(backup.join("recovery.json"), receipt.to_string()).unwrap();
    let recover = |target: &std::path::Path, pin: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_apollo-office"));
        command
            .arg("--data")
            .arg(&live)
            .args(["recover-update", "--backup"])
            .arg(&backup)
            .arg("--destination")
            .arg(target);
        if let Some(sha) = pin {
            command.args(["--receipt-sha256", sha]);
        }
        command.output().unwrap()
    };
    let run = |target: &std::path::Path| recover(target, None);
    let first = run(&destination);
    assert!(first.status.success(), "{:?}", first.stderr);
    assert_eq!(
        std::fs::read(destination.join(executable)).unwrap(),
        b"previous executable"
    );
    let c = rusqlite::Connection::open_with_flags(
        destination.join("office.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let value: String = c
        .query_row("select value from fixture", [], |row| row.get(0))
        .unwrap();
    assert_eq!(value, "before");
    drop(c);
    assert!(!run(&destination).status.success());
    std::fs::write(backup.join(executable), b"changed").unwrap();
    let rejected = fixture.0.join("rejected");
    assert!(!run(&rejected).status.success());
    assert!(!rejected.exists());

    std::fs::write(backup.join(executable), b"previous executable").unwrap();
    let mut bound = receipt;
    bound["format"] = serde_json::json!(2);
    let bytes = serde_json::to_vec_pretty(&bound).unwrap();
    let pin = hex::encode(Sha256::digest(&bytes));
    let path = backup.join("recovery.json");
    std::fs::write(&path, &bytes).unwrap();
    let bound_export = fixture.0.join("bound");
    for wrong in [None, Some("bad"), Some("0".repeat(64).as_str())] {
        assert!(!recover(&bound_export, wrong).status.success());
        assert!(!bound_export.exists());
    }
    // Even semantically identical JSON must match the captured bytes.
    std::fs::write(&path, bound.to_string()).unwrap();
    assert!(!recover(&bound_export, Some(&pin)).status.success());
    assert!(!bound_export.exists());
    std::fs::write(&path, &bytes).unwrap();
    let result = recover(&bound_export, Some(&pin));
    assert!(result.status.success(), "{:?}", result.stderr);
    assert_eq!(
        std::fs::read(bound_export.join("recovery.json")).unwrap(),
        bytes
    );
    assert_eq!(
        std::fs::read(bound_export.join("office.db")).unwrap(),
        std::fs::read(&database).unwrap()
    );
    assert_eq!(
        std::fs::read(live.join("office.db")).unwrap(),
        b"live sentinel"
    );
    assert!(!live.join("office.lock").exists());
}
