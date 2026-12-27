//! Native helper and disposable permission changes shared by launch tests.
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) fn build(root: &Path) -> PathBuf {
    let bin = root.join("tools").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join(format!("docker{}", std::env::consts::EXE_SUFFIX));
    assert!(Command::new("rustc")
        .args([
            "--edition=2021",
            "-Dwarnings",
            "--crate-name",
            "inventory_engine"
        ])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/inventory-engine.rs"
        ))
        .arg("-o")
        .arg(&exe)
        .current_dir(&bin)
        .status()
        .unwrap()
        .success());
    exe
}

#[cfg(windows)]
pub(super) fn grant(path: &Path, permission: Option<&str>) {
    // Use only the null SID. No other user receives access to the fixture.
    let tool = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/icacls.exe");
    let mut command = Command::new(tool);
    command.arg(path);
    if let Some(permission) = permission {
        command
            .arg("/grant:r")
            .arg(format!("*S-1-0-0:({permission})"));
    } else {
        command.args(["/remove:g", "*S-1-0-0"]);
    }
    let out = command.output().unwrap();
    assert!(out.status.success(), "{:?}", out.status);
}

#[cfg(target_os = "linux")]
pub(super) fn grant(path: &Path, permission: Option<u32>) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(permission.unwrap_or(0o700)),
    )
    .unwrap();
}
