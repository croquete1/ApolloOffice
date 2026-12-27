use std::env;

fn main() {
    println!("cargo::rerun-if-changed=src/release_build.rs");
    // rust-embed enumerates directories during compilation. A new entry must
    // also invalidate the executable when no previously known file changed.
    for directory in ["prompts", "ui"] {
        println!("cargo::rerun-if-changed={directory}");
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && env::var("PROFILE").as_deref() == Ok("release")
    {
        println!("cargo::rustc-link-arg-bin=apollo-office=/Brepro");
    }
}
