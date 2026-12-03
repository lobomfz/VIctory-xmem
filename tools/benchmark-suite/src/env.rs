use std::path::Path;
use std::process::Command;

use crate::protocol::EnvInfo;

#[derive(Debug, Clone)]
pub struct GpuCapability {
    pub available: bool,
    pub backend: String,
    pub device_name: String,
    pub vendor: String,
    pub driver_info: String,
    pub reason: String,
    pub has_dxc: bool,
}

pub fn detect_environment(repo_root: &Path, cpu_only: bool) -> (EnvInfo, GpuCapability) {
    let gpu = detect_gpu(repo_root, cpu_only);
    let (git_commit, git_branch, git_dirty) = detect_git(repo_root);
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    let mut feature_flags = Vec::new();
    if cfg!(has_pub_bvh) {
        feature_flags.push("pub_bvh".to_owned());
    }
    if cpu_only {
        feature_flags.push("cpu_only".to_owned());
    }

    let build_profile = if cfg!(debug_assertions) {
        "debug".to_owned()
    } else {
        "release".to_owned()
    };

    let info = EnvInfo {
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        cpu_model: detect_cpu_model(),
        cpu_cores,
        total_ram_bytes: detect_total_ram(),
        gpu_available: gpu.available,
        gpu_backend: gpu.backend.clone(),
        gpu_device: gpu.device_name.clone(),
        gpu_vendor: gpu.vendor.clone(),
        driver_info: gpu.driver_info.clone(),
        rustc_version: env!("BENCH_RUSTC_VERSION").to_owned(),
        build_profile,
        feature_flags,
        git_commit,
        git_branch,
        git_dirty,
        cpu_only_flag: cpu_only,
    };
    (info, gpu)
}

fn detect_gpu(repo_root: &Path, cpu_only: bool) -> GpuCapability {
    let has_dxc = find_dxc(repo_root).is_some();
    if cpu_only {
        return GpuCapability {
            available: false,
            backend: "none (cpu-only)".to_owned(),
            device_name: "disabled".to_owned(),
            vendor: "none".to_owned(),
            driver_info: "disabled by --cpu-only".to_owned(),
            reason: "disabled by --cpu-only flag".to_owned(),
            has_dxc,
        };
    }

    #[cfg(target_os = "windows")]
    {
        return GpuCapability {
            available: true,
            backend: "D3D12 (Windows)".to_owned(),
            device_name: "Windows D3D12 adapter (probed per test)".to_owned(),
            vendor: "unknown".to_owned(),
            driver_info: "native D3D12".to_owned(),
            reason: "available".to_owned(),
            has_dxc,
        };
    }

    #[cfg(target_os = "linux")]
    {
        let (vendor, device_name) = detect_linux_drm_gpu();
        let has_radv = repo_root.join("deps/mesa-inst").exists();
        let has_vkd3d = repo_root.join("deps/vkd3d-inst").exists();
        let has_wine = find_wine_runner().is_some();
        let driver_info = format!(
            "radv_local={}, vkd3d_local={}, wine_runner={}",
            has_radv, has_vkd3d, has_wine
        );
        if vendor != "none" && has_wine && (has_radv || has_vkd3d) {
            return GpuCapability {
                available: true,
                backend: "Vulkan/RADV + Wine + vkd3d-proton".to_owned(),
                device_name,
                vendor,
                driver_info,
                reason: "available".to_owned(),
                has_dxc,
            };
        }
        let reason = if vendor == "none" {
            "no compatible DRM/Vulkan GPU device detected".to_owned()
        } else {
            format!(
                "GPU ({vendor}: {device_name}) found, but D3D12.X/vkd3d/Wine stack is not built ({driver_info})"
            )
        };
        return GpuCapability {
            available: false,
            backend: "unavailable".to_owned(),
            device_name,
            vendor,
            driver_info,
            reason,
            has_dxc,
        };
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        GpuCapability {
            available: false,
            backend: "unsupported".to_owned(),
            device_name: "non-D3D12/RADV host".to_owned(),
            vendor: std::env::consts::OS.to_owned(),
            driver_info: "no D3D12 / vkd3d-proton / RADV unified-memory backend on this OS"
                .to_owned(),
            reason: format!(
                "D3D12 / vkd3d-proton / RADV GPU benchmarks are not supported on {}",
                std::env::consts::OS
            ),
            has_dxc,
        }
    }
}

#[cfg(target_os = "linux")]
fn detect_linux_drm_gpu() -> (String, String) {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return ("none".to_owned(), "none".to_owned());
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let dev = entry.path().join("device");
        let Ok(vendor_raw) = std::fs::read_to_string(dev.join("vendor")) else {
            continue;
        };
        let vendor = match vendor_raw.trim() {
            "0x1002" => "AMD",
            "0x10de" => "NVIDIA",
            "0x8086" => "Intel",
            other => other,
        };
        let device = std::fs::read_to_string(dev.join("device"))
            .map(|s| s.trim().to_owned())
            .unwrap_or_else(|_| "unknown".to_owned());
        return (vendor.to_owned(), format!("{name} ({device})"));
    }
    ("none".to_owned(), "none".to_owned())
}

#[cfg(target_os = "linux")]
fn find_wine_runner() -> Option<String> {
    if let Ok(p) = std::env::var("PROTON")
        && !p.is_empty()
    {
        return Some(p);
    }
    for bin in ["wine64", "wine"] {
        if Command::new("which")
            .arg(bin)
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return Some(bin.to_owned());
        }
    }
    None
}

pub fn find_dxc(repo_root: &Path) -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("VICTORY_DXC") {
        let pb = std::path::PathBuf::from(p);
        if pb.exists() {
            return Some(pb);
        }
    }
    let dep = repo_root.join("deps/dxc/bin/x64/dxc.exe");
    if dep.exists() {
        return Some(dep);
    }
    None
}

fn detect_cpu_model() -> String {
    #[cfg(target_os = "linux")]
    if let Ok(cpuinfo) = std::fs::read_to_string("/proc/cpuinfo") {
        for line in cpuinfo.lines() {
            if let Some((_, rhs)) = line.split_once(':')
                && line.starts_with("model name")
            {
                return rhs.trim().to_owned();
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(out) = Command::new("sysctl")
        .args(["-n", "machdep.cpu.brand_string"])
        .output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return s;
        }
    }
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn detect_total_ram() -> Option<u64> {
    #[cfg(target_os = "linux")]
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return Some(kb * 1024);
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(out) = Command::new("sysctl").args(["-n", "hw.memsize"]).output()
        && out.status.success()
    {
        return String::from_utf8_lossy(&out.stdout).trim().parse().ok();
    }
    None
}

/// Current process resident set size in bytes (best-effort, no external deps).
pub fn current_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return Some(kb * 1024);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        // Use `ps -o rss= -p <pid>`? No, avoid spawning ps inside frame loops!
        // Instead use libc getrusage via tiny FFI only on Unix if needed, or
        // parse /proc on Linux; on macOS, rusage via raw extern "C" is standard
        // libSystem.
        return macos_maxrss_bytes();
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(target_os = "macos")]
fn macos_maxrss_bytes() -> Option<u64> {
    #[repr(C)]
    struct Rusage {
        ru_utime: [i64; 2],
        ru_stime: [i64; 2],
        ru_maxrss: i64,
        _rest: [i64; 13],
    }
    unsafe extern "C" {
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }
    let mut r = std::mem::MaybeUninit::<Rusage>::zeroed();
    // RUSAGE_SELF == 0 on macOS
    // SAFETY: valid pointer to initialized MaybeUninit buffer of macOS struct rusage.
    let rc = unsafe { getrusage(0, r.as_mut_ptr()) };
    if rc == 0 {
        // SAFETY: getrusage succeeded.
        let r = unsafe { r.assume_init() };
        (r.ru_maxrss > 0).then_some(r.ru_maxrss as u64)
    } else {
        None
    }
}

fn detect_git(repo_root: &Path) -> (String, String, bool) {
    if let Ok(commit) = std::env::var("BENCH_GIT_COMMIT")
        && !commit.is_empty()
    {
        let branch = std::env::var("BENCH_GIT_BRANCH").unwrap_or_else(|_| "detached".to_owned());
        let dirty = std::env::var("BENCH_GIT_DIRTY").is_ok_and(|v| v == "1");
        return (commit, branch, dirty);
    }
    let run = |args: &[&str]| -> Option<String> {
        Command::new("git")
            .args(args)
            .current_dir(repo_root)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let commit = run(&["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let branch = run(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let dirty = run(&["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
    (commit, branch, dirty)
}

pub fn timestamp_utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix-{secs}")
}
