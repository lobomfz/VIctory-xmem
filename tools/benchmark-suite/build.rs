use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_pub_bvh)");

    let shader_lib = Path::new("../../crates/victory-shader/src/lib.rs");
    println!("cargo:rerun-if-changed={}", shader_lib.display());
    if let Ok(text) = std::fs::read_to_string(shader_lib)
        && text.lines().any(|line| line.trim() == "pub mod bvh;")
    {
        println!("cargo:rustc-cfg=has_pub_bvh");
    }

    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let rustc_version = Command::new(rustc)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=BENCH_RUSTC_VERSION={rustc_version}");
}
