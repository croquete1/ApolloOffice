//! Test the actual engine command under the service account's path policy.
use super::{inspect, result};
use std::path::PathBuf;
use std::process::Command;

#[path = "../fixtures/private-helper.rs"]
mod helper;
use helper::grant;

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn program() -> (Fixture, PathBuf) {
    #[cfg(windows)]
    let base = dirs::data_local_dir().unwrap();
    #[cfg(target_os = "linux")]
    let base = std::env::temp_dir().canonicalize().unwrap();
    let path = base.join(format!(
        "apollo-engine-check-{:032x}",
        rand::random::<u128>()
    ));
    assert!(Command::new(env!("CARGO_BIN_EXE_apollo-office"))
        .arg("--data")
        .arg(&path)
        .arg("init-storage")
        .status()
        .unwrap()
        .success());
    let fixture = Fixture(path);
    let exe = helper::build(&fixture.0);
    (fixture, exe)
}

#[test]
fn engine_permissions_are_rechecked_before_launch() {
    let (fixture, exe) = program();
    let bin = exe.parent().unwrap();
    let tools = bin.parent().unwrap();
    let marker = bin.join("calls");
    let data = fixture.0.join("unused");
    let run = |search, valid| {
        let mut cmd = inspect(&data);
        cmd.arg("--docker").current_dir(&fixture.0);
        if search {
            cmd.env_remove("APOLLO_OFFICE_DOCKER").env("PATH", bin);
        } else {
            cmd.env("APOLLO_OFFICE_DOCKER", &exe);
        }
        let report = result(&mut cmd, valid);
        if valid {
            assert_eq!(report["docker"]["docker_server"], "29.10.2");
        }
        assert!(!data.exists());
    };
    #[cfg(windows)]
    grant(&exe, Some("RX"));
    run(false, true);
    #[cfg(target_os = "linux")]
    grant(tools, Some(0o1777));
    run(true, true);
    #[cfg(target_os = "linux")]
    grant(tools, None);
    assert_eq!(std::fs::read(&marker).unwrap(), b"11");
    #[cfg(windows)]
    let cases = [
        (tools, "DC"),
        (tools, "DE"),
        (bin, "WD"),
        (bin, "AD"),
        (bin, "DC"),
        (exe.as_path(), "WD"),
        (&exe, "WDAC"),
        (&exe, "WO"),
    ];
    #[cfg(target_os = "linux")]
    let cases = [
        (tools, 0o720),
        (bin, 0o702),
        (bin, 0o1777),
        (exe.as_path(), 0o720),
        (&exe, 0o702),
    ];
    for (path, right) in cases {
        grant(path, Some(right));
        run(false, false);
        run(true, false);
        assert_eq!(std::fs::read(&marker).unwrap(), b"11");
        grant(path, None);
    }
    run(false, true);
    assert_eq!(std::fs::read(marker).unwrap(), b"111");
}
