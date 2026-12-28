//! Minimal executable for inspect-host. Observe entry before parsing anything.
use std::io::Write;

fn main() {
    let path = std::env::current_exe().unwrap();
    let marker = path.parent().unwrap().join("calls");
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(marker)
        .unwrap()
        .write_all(b"1")
        .unwrap();
    assert!(std::env::var_os("GH_TOKEN").is_none());
    assert!(std::env::var_os("APOLLO_OFFICE_COORDINATION_TOKEN_FILE").is_none());
    assert!(std::env::var_os("APOLLO_OFFICE_VPN_ADDR").is_none());
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--version"] {
        println!("fixture");
        return;
    }
    assert_eq!(args.len(), 5);
    assert_eq!(
        args[0],
        if cfg!(windows) {
            "--host=npipe:////./pipe/docker_engine"
        } else {
            "--host=unix:///var/run/docker.sock"
        }
    );
    assert!(args[1].starts_with("--config="));
    assert_eq!(&args[2..4], ["info", "--format"]);
    println!(
        r#"["linux","x86_64",2,8589934592,"2",["name=seccomp,profile=builtin"],"6.18.1","29.10.2"]"#
    );
}
