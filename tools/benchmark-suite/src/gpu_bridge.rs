use std::path::Path;
#[allow(unused_imports)]
use std::process::Command;
#[allow(unused_imports)]
use std::time::Instant;

use anyhow::{Result, bail};

use crate::adapter::AdapterOutcome;
use crate::env::GpuCapability;

/// Invokes the existing standalone hardware BVH node-test probe (`victory node-probe`).
pub fn run_node_probe(
    repo_root: &Path,
    gpu: &GpuCapability,
) -> AdapterOutcome<Result<(f64, String)>> {
    if !gpu.available {
        return AdapterOutcome::Unsupported(gpu.reason.clone());
    }
    let res = (|| -> Result<(f64, String)> {
        #[cfg(target_os = "windows")]
        let mut cmd = {
            let bin = repo_root.join("target/release/victory.exe");
            if !bin.exists() {
                bail!("victory.exe not built at {}; run build first", bin.display());
            }
            let mut c = Command::new(bin);
            c.arg("node-probe");
            c
        };
        #[cfg(target_os = "linux")]
        let mut cmd = {
            let bin = repo_root.join("target/x86_64-pc-windows-msvc/release/victory.exe");
            if !bin.exists() {
                bail!(
                    "Windows target victory.exe not found at {}; run ./build.sh first",
                    bin.display()
                );
            }
            let runner = std::env::var("PROTON").unwrap_or_else(|_| "wine64".to_owned());
            let mut c = Command::new(runner);
            c.arg(bin).arg("node-probe");
            c
        };
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            let _ = repo_root;
            bail!("unsupported OS for GPU node-probe");
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            let start = Instant::now();
            let out = cmd.output()?;
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            if !out.status.success() {
                bail!(
                    "victory node-probe exited with {:?}: {}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Ok((ms, "victory node-probe passed (exit 0)".to_owned()))
        }
    })();
    AdapterOutcome::Ok(res)
}

/// Invokes the existing standalone `victory-gpu` `host::rtbench` test when GPU & DXC are present.
pub fn run_rtbench(
    repo_root: &Path,
    gpu: &GpuCapability,
) -> AdapterOutcome<Result<(f64, String)>> {
    if !gpu.available {
        return AdapterOutcome::Unsupported(gpu.reason.clone());
    }
    if !gpu.has_dxc {
        return AdapterOutcome::Unsupported(
            "GPU detected, but dxc.exe is missing (set VICTORY_DXC or run ./setup.sh)".to_owned(),
        );
    }
    let res = (|| -> Result<(f64, String)> {
        #[cfg(target_os = "windows")]
        let mut cmd = {
            let mut c = Command::new("cargo");
            c.current_dir(repo_root).args([
                "test",
                "-p",
                "victory-gpu",
                "--release",
                "--lib",
                "host::rtbench",
                "--",
                "--ignored",
                "--nocapture",
            ]);
            c
        };
        #[cfg(not(target_os = "windows"))]
        {
            let _ = repo_root;
            bail!("rtbench requires Windows or configured Wine+x86_64-pc-windows-msvc test runner");
        }
        #[cfg(target_os = "windows")]
        {
            let start = Instant::now();
            let out = cmd.output()?;
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let stdout = String::from_utf8_lossy(&out.stdout);
            if !out.status.success() || stdout.contains("no host GPU") || stdout.contains("no dxc.exe") {
                bail!("rtbench failed or skipped: {stdout}");
            }
            Ok((ms, stdout.trim().to_owned()))
        }
    })();
    AdapterOutcome::Ok(res)
}
