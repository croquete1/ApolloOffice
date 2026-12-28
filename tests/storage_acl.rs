#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Root(PathBuf);
impl Root {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "storage-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn invoke(data: &Path, op: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_apollo-office"))
        .env_clear()
        .env("USERNAME", "untrusted-identity")
        .arg("--data")
        .arg(data)
        .arg(op)
        .output()
        .unwrap()
}

fn allow_other_users_read(path: &Path) {
    // Change only a throwaway fixture using the documented numeric Everyone SID.
    let tool = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/icacls.exe");
    let result = Command::new(tool)
        .arg(path)
        .args(["/grant", "*S-1-1-0:R"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
}

fn ok(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn shared_data_root_is_rejected_before_lock_or_database() {
    let dir = Root::new();
    allow_other_users_read(&dir.0);
    let status = invoke(&dir.0, "status");
    assert!(!status.status.success());
    assert!(dir.0.read_dir().unwrap().next().is_none());
}

#[test]
fn child_acl_and_hardlinks_are_checked_before_reopening() {
    for name in ["office.db", "office-update.lock", "vault.key"] {
        let dir = Root::new();
        let data = dir.0.join("data");
        ok(invoke(&data, "init-storage"));
        assert!(!invoke(&data, "init-storage").status.success());
        assert!(data.read_dir().unwrap().next().is_none());
        ok(invoke(&data, "status"));
        let target = data.join(name);
        if name == "vault.key" {
            std::fs::write(&target, b"sentinel").unwrap();
        }
        let alias = dir.0.join("alias");
        std::fs::hard_link(&target, &alias).unwrap();
        assert!(!invoke(&data, "status").status.success(), "{name}");
        std::fs::remove_file(alias).unwrap();
        ok(invoke(&data, "status"));
        allow_other_users_read(&target);
        let before = std::fs::read(&target).unwrap();
        assert!(!invoke(&data, "status").status.success(), "{name}");
        assert_eq!(std::fs::read(&target).unwrap(), before);
    }
}
