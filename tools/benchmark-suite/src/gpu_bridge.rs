use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use crate::adapter::AdapterOutcome;
use crate::env::{GpuCapability, git_revision};

pub const RTBENCH_CASES: [&str; 8] = [
    "gpu_guest_access_rtbench",
    "gpu_guest_access_direct",
    "gpu_guest_access_nonuniform",
    "gpu_guest_access_wave_loop",
    "gpu_guest_access_wave_shared",
    "gpu_guest_access_nonuniform_two_copies",
    "gpu_guest_access_wave_loop_two_copies",
    "gpu_guest_access_nonuniform_eight_copies",
];

#[derive(Debug)]
pub struct RtbenchRun {
    pub mode: String,
    pub adapter: String,
    pub device_id: String,
    pub threads: u32,
    pub steps: u32,
    pub nodes: u32,
    pub digest: String,
    pub samples_ms: [Vec<f64>; RTBENCH_CASES.len()],
}

pub fn run_node_probe(repo: &Path, gpu: &GpuCapability) -> AdapterOutcome<Result<(f64, String)>> {
    if !gpu.available {
        return AdapterOutcome::Unsupported(gpu.reason.clone());
    }
    if gpu_mode() != "hardware" {
        return AdapterOutcome::Unsupported(
            "the RDNA node probe requires hardware mode".to_owned(),
        );
    }
    let exe = configured_path(
        repo,
        "BENCH_GPU_NODE_EXE",
        &[
            "target/x86_64-pc-windows-msvc/release/victory.exe",
            "target/release/victory.exe",
        ],
    );
    let Some(exe) = exe else {
        return AdapterOutcome::Unsupported(
            "victory.exe is missing (set BENCH_GPU_NODE_EXE)".to_owned(),
        );
    };
    AdapterOutcome::Ok((|| {
        let mut cmd = launch(repo, &exe)?;
        cmd.arg("node-probe");
        let start = Instant::now();
        let (status, output) = bounded_output(&mut cmd, Duration::from_secs(60))?;
        ensure!(
            status.success(),
            "node-probe exited with {status}: {output}"
        );
        Ok((
            start.elapsed().as_secs_f64() * 1e3,
            "standalone node probe matched guest results".to_owned(),
        ))
    })())
}

pub fn run_rtbench(repo: &Path, gpu: &GpuCapability) -> AdapterOutcome<Result<RtbenchRun>> {
    if !gpu.available {
        return AdapterOutcome::Unsupported(gpu.reason.clone());
    }
    let Some(exe) = configured_path(
        repo,
        "BENCH_RTBENCH_EXE",
        &["local/benchmarks/gpu/rtbench.exe"],
    ) else {
        return AdapterOutcome::Unsupported(
            "no rtbench executable; run tools/benchmark-suite/build-gpu.ps1 on Windows or tools/benchmark-suite/build-gpu.sh on Linux, or set BENCH_RTBENCH_EXE"
                .to_owned(),
        );
    };
    let mode = gpu_mode();
    let run = (|| {
        ensure!(
            matches!(mode.as_str(), "hardware" | "software"),
            "BENCH_GPU_MODE must be hardware or software"
        );
        let revision = git_revision(repo);
        ensure!(
            revision.len() == 40,
            "rtbench requires an exact git revision"
        );
        let mut cmd = launch(repo, &exe)?;
        cmd.args([
            "host::benchmark_rtbench::bench_title_memory_reads",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("BENCH_GPU_MODE", &mode)
        .env_remove("BENCH_RTBENCH_USE_WARP");
        if cfg!(windows) && mode == "software" {
            cmd.env("BENCH_RTBENCH_USE_WARP", "1");
        }
        if let Some(dxc) = configured_path(repo, "BENCH_DXC", &["deps/dxc/bin/x64/dxc.exe"]) {
            let dxc = if cfg!(target_os = "linux") {
                format!("Z:{}", dxc.to_string_lossy().replace('/', "\\"))
            } else {
                dxc.to_string_lossy().into_owned()
            };
            cmd.env("VICTORY_DXC", dxc);
        }
        let (status, output) = bounded_output(&mut cmd, Duration::from_secs(180))?;
        ensure!(status.success(), "rtbench failed ({status}): {output}");
        parse_rtbench(&output, &revision, &mode)
    })();
    match run {
        Ok(AdapterOutcome::Unsupported(reason)) => AdapterOutcome::Unsupported(reason),
        Ok(AdapterOutcome::Ok(data)) => AdapterOutcome::Ok(Ok(data)),
        Err(error) => AdapterOutcome::Ok(Err(error)),
    }
}

pub fn gpu_mode() -> String {
    std::env::var("BENCH_GPU_MODE").unwrap_or_else(|_| "hardware".to_owned())
}

#[cfg(target_os = "linux")]
pub fn wine_runner() -> Option<PathBuf> {
    if let Some(runner) = std::env::var_os("BENCH_GPU_RUNNER").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(runner));
    }
    if let Some(proton) = std::env::var_os("PROTON") {
        let wine = PathBuf::from(proton).join("files/bin/wine");
        if wine.is_file() {
            return Some(wine);
        }
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).find_map(|dir| {
        ["wine64", "wine"]
            .into_iter()
            .map(|name| dir.join(name))
            .find(|path| path.is_file())
    })
}

fn configured_path(repo: &Path, key: &str, candidates: &[&str]) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(key) {
        let path = repo.join(path);
        return path.canonicalize().ok().filter(|f| f.is_file());
    }
    candidates
        .iter()
        .map(|path| repo.join(path))
        .find_map(|path| path.canonicalize().ok().filter(|f| f.is_file()))
}

fn launch(repo: &Path, exe: &Path) -> Result<Command> {
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let runner = wine_runner()
            .context("set BENCH_GPU_RUNNER to a Wine/Proton wrapper or install Wine")?;
        let mut cmd = Command::new(runner);
        cmd.arg(exe);
        cmd
    };
    #[cfg(not(target_os = "linux"))]
    let mut cmd = Command::new(exe);
    cmd.current_dir(repo);
    Ok(cmd)
}

fn bounded_output(cmd: &mut Command, timeout: Duration) -> Result<(ExitStatus, String)> {
    let mut log = tempfile::tempfile()?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log.try_clone()?))
        .spawn()
        .with_context(|| format!("starting {}", cmd.get_program().to_string_lossy()))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "benchmark subprocess exceeded {} seconds",
                timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    const LIMIT: u64 = 256 * 1024;
    let len = log.metadata()?.len();
    ensure!(
        len <= LIMIT,
        "benchmark subprocess exceeded the {LIMIT}-byte output limit"
    );
    log.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    log.take(LIMIT).read_to_end(&mut bytes)?;
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
}

fn parse_rtbench(
    output: &str,
    revision: &str,
    expected_mode: &str,
) -> Result<AdapterOutcome<RtbenchRun>> {
    let mut header = None;
    let mut skip = None;
    let mut ticks: [Vec<u64>; RTBENCH_CASES.len()] = Default::default();
    for line in output.lines() {
        if let Some(reason) = line.strip_prefix("VICTORY_RTBENCH_SKIP ") {
            ensure!(
                skip.replace(reason).is_none(),
                "multiple rtbench skip records"
            );
        } else if let Some(record) = line.strip_prefix("VICTORY_RTBENCH_V1\t") {
            ensure!(header.replace(record).is_none(), "multiple rtbench headers");
        } else if let Some(record) = line.strip_prefix("VICTORY_RTBENCH_TICK\t") {
            let (index, tick) = record.split_once('\t').context("invalid rtbench sample")?;
            let index: usize = index.parse()?;
            let tick: u64 = tick.parse()?;
            ensure!(
                header.is_some() && index < ticks.len() && tick > 0,
                "invalid rtbench timestamp"
            );
            ticks[index].push(tick);
        }
    }
    if let Some(reason) = skip {
        ensure!(
            header.is_none(),
            "rtbench emitted both a skip and measurement records"
        );
        return Ok(AdapterOutcome::Unsupported(reason.to_owned()));
    }
    let columns: Vec<_> = header
        .context("rtbench emitted no structured result; rebuild the probe for this revision")?
        .split('\t')
        .collect();
    let [
        sha,
        mode,
        frequency,
        threads,
        steps,
        nodes,
        digest,
        device_id,
        adapter,
    ] = columns.as_slice()
    else {
        bail!("invalid rtbench header");
    };
    let frequency: u64 = frequency.parse()?;
    let (threads, steps, nodes) = (threads.parse()?, steps.parse()?, nodes.parse()?);
    let shape = match *mode {
        "hardware" => (2560 * 1440, 48, 1 << 19),
        "software" => (2048, 12, 8192),
        _ => bail!("invalid rtbench backend"),
    };
    ensure!(
        *sha == revision,
        "rtbench executable revision {sha} does not match {revision}"
    );
    ensure!(
        *mode == expected_mode,
        "rtbench backend {mode} does not match {expected_mode}"
    );
    ensure!(
        (threads, steps, nodes) == shape && frequency > 0,
        "invalid rtbench workload or clock"
    );
    ensure!(
        digest.len() == 16 && digest.bytes().all(|b| b.is_ascii_hexdigit()) && !adapter.is_empty(),
        "rtbench result lacks output verification or adapter identity"
    );
    ensure!(
        ticks.iter().all(|samples| samples.len() == 5),
        "incomplete rtbench timestamp samples"
    );
    Ok(AdapterOutcome::Ok(RtbenchRun {
        mode: (*mode).to_owned(),
        adapter: (*adapter).to_owned(),
        device_id: (*device_id).to_owned(),
        threads,
        steps,
        nodes,
        digest: (*digest).to_owned(),
        samples_ms: ticks.map(|samples| {
            samples
                .into_iter()
                .map(|t| t as f64 * 1e3 / frequency as f64)
                .collect()
        }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(mode: &str) -> String {
        let mut output = format!(
            "test harness\nVICTORY_RTBENCH_V1\tcommit\t{mode}\t1000000\t2048\t12\t8192\t1234567890abcdef\t1002:0001\tllvmpipe\n"
        );
        for case in 0..RTBENCH_CASES.len() {
            for tick in 1..=5 {
                output.push_str(&format!("VICTORY_RTBENCH_TICK\t{case}\t{tick}\n"));
            }
        }
        output
    }

    #[test]
    fn reads_only_complete_verified_gpu_timestamp_runs() {
        let output = report("software");
        let AdapterOutcome::Ok(result) = parse_rtbench(&output, "commit", "software").unwrap()
        else {
            panic!("expected measurements");
        };
        assert_eq!(result.samples_ms[0], [0.001, 0.002, 0.003, 0.004, 0.005]);
        assert!(parse_rtbench(&output, "stale", "software").is_err());
        assert!(parse_rtbench(&output, "commit", "hardware").is_err());
        assert!(
            parse_rtbench(
                output.trim_end_matches("VICTORY_RTBENCH_TICK\t7\t5\n"),
                "commit",
                "software"
            )
            .is_err()
        );
        assert!(parse_rtbench("test result: ok; 0 passed", "commit", "software").is_err());
        assert!(matches!(
            parse_rtbench("VICTORY_RTBENCH_SKIP no D3D12 device", "commit", "software").unwrap(),
            AdapterOutcome::Unsupported(_)
        ));
    }
}
