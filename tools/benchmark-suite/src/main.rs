use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use victory_benchmark_suite::adapters::xmem::XmemAdapter;
use victory_benchmark_suite::compare::{
    CompareOptions, compare_forks, compare_reports, compare_revisions,
};
use victory_benchmark_suite::env::{detect_environment, timestamp_utc_now};
use victory_benchmark_suite::protocol::{
    BenchStatus, PROTOCOL_VERSION, Profile, RunReport, SuiteId, workload_version,
};
use victory_benchmark_suite::report::{
    print_comparison_summary, print_run_summary, write_comparison_artifacts, write_run_artifacts,
};
use victory_benchmark_suite::{RunOptions, run_all};

#[derive(Parser)]
#[command(
    name = "victory-bench",
    about = "Standalone synthetic benchmark suite for VIctory-xmem and compatible forks."
)]
struct Cli {
    /// Repository root path (supplied automatically by `./tools/benchmark-suite/run`).
    #[arg(long, global = true)]
    repo_root: Option<PathBuf>,

    /// Comma-separated list of suites to execute (default: all).
    #[arg(long, global = true, value_name = "SUITES")]
    suite: Option<String>,

    /// Disable GPU benchmarks and explicitly mark them unsupported.
    #[arg(long, global = true)]
    cpu_only: bool,

    /// Fast smoke-sized profile.
    #[arg(long, global = true, conflicts_with = "full")]
    quick: bool,

    /// Extended stress profile.
    #[arg(long, global = true, conflicts_with = "quick")]
    full: bool,

    /// Explicit profile name: quick | standard | full.
    #[arg(long, global = true)]
    profile: Option<String>,

    /// Deterministic seed.
    #[arg(long, global = true, default_value_t = 0x5649_4354_4f52_5901)]
    seed: u64,

    /// Override warm-up iteration count.
    #[arg(long, global = true)]
    warmup: Option<usize>,

    /// Output directory for summary.md, results.json, frametimes.csv, analysis.md, report.html.
    #[arg(long, global = true)]
    out: Option<PathBuf>,

    /// List available suites and workload versions.
    #[arg(long)]
    list: bool,

    /// Internal: write raw RunReport JSON to path and suppress report directory creation.
    #[arg(long, hide = true)]
    emit_json: Option<PathBuf>,

    /// Internal: round index for interleaved multi-round comparison.
    #[arg(long, hide = true, default_value_t = 0)]
    round: usize,

    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Compare two git revisions using isolated worktrees and interleaved runs.
    Compare(CompareArgs),
    /// Compare two local fork checkouts implementing the benchmark protocol.
    CompareForks(CompareForksArgs),
    /// Compare two previously generated results.json reports offline.
    CompareJson(CompareJsonArgs),
    /// Print detected host CPU/GPU/driver/toolchain environment.
    Env,
    /// List available suites and workload versions.
    List,
}

#[derive(Args)]
struct CompareArgs {
    baseline: String,
    candidate: String,
    #[arg(long, default_value_t = 2)]
    rounds: usize,
    #[arg(long)]
    keep_worktrees: bool,
}

#[derive(Args)]
struct CompareForksArgs {
    fork_a: PathBuf,
    fork_b: PathBuf,
    #[arg(long, default_value_t = 2)]
    rounds: usize,
}

#[derive(Args)]
struct CompareJsonArgs {
    baseline_json: PathBuf,
    candidate_json: PathBuf,
}

fn parse_suites(raw: Option<&str>) -> Result<Vec<SuiteId>> {
    let Some(raw) = raw else {
        return Ok(SuiteId::ALL.to_vec());
    };
    let mut out = Vec::new();
    for tok in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let Some(id) = SuiteId::parse(tok) else {
            bail!(
                "unknown suite `{tok}`; valid suites: {}",
                SuiteId::ALL
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        };
        if !out.contains(&id) {
            out.push(id);
        }
    }
    if out.is_empty() {
        bail!("empty --suite selection");
    }
    Ok(out)
}

fn resolve_profile(cli: &Cli) -> Result<Profile> {
    if cli.quick {
        return Ok(Profile::Quick);
    }
    if cli.full {
        return Ok(Profile::Full);
    }
    if let Some(p) = &cli.profile {
        return Profile::parse(p)
            .ok_or_else(|| anyhow::anyhow!("invalid profile `{p}` (expected quick|standard|full)"));
    }
    Ok(Profile::Standard)
}

fn resolve_repo_root(arg: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = arg {
        return Ok(std::fs::canonicalize(p)?);
    }
    let cwd = std::env::current_dir()?;
    for anc in cwd.ancestors() {
        if anc.join(".victory-root").exists() || anc.join("Cargo.toml").exists() {
            return Ok(anc.to_path_buf());
        }
    }
    Ok(cwd)
}

fn default_out_dir(repo_root: &Path, label: &str) -> PathBuf {
    repo_root
        .join("local/benchmarks")
        .join(format!("{}-{label}", timestamp_utc_now()))
}

fn print_suites() {
    println!("VIctory Benchmark Suite — Protocol v{PROTOCOL_VERSION}");
    println!("{:<14} {:<8} Description", "Suite", "Version");
    println!("{}", "-".repeat(78));
    for s in SuiteId::ALL {
        println!(
            "{:<14} v{:<7} {}",
            s.as_str(),
            workload_version(s),
            s.description()
        );
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.list || matches!(cli.cmd, Some(Cmd::List)) {
        print_suites();
        return Ok(());
    }

    let repo_root = resolve_repo_root(cli.repo_root.clone())?;
    let suites = parse_suites(cli.suite.as_deref())?;
    let profile = resolve_profile(&cli)?;

    match &cli.cmd {
        Some(Cmd::Env) => {
            let (env, gpu) = detect_environment(&repo_root, cli.cpu_only);
            println!("OS/Arch:    {} {}", env.os, env.arch);
            println!("CPU:        {} ({} cores)", env.cpu_model, env.cpu_cores);
            if let Some(ram) = env.total_ram_bytes {
                println!("RAM:        {:.1} GiB", ram as f64 / (1024.0 * 1024.0 * 1024.0));
            }
            println!(
                "GPU:        {} ({} / {}, available={})",
                env.gpu_device, env.gpu_vendor, env.gpu_backend, gpu.available
            );
            println!("Driver:     {}", env.driver_info);
            println!("GPU reason: {}", gpu.reason);
            println!("Compiler:   {} ({})", env.rustc_version, env.build_profile);
            println!("Git:        {} ({}, dirty={})", env.git_commit, env.git_branch, env.git_dirty);
            Ok(())
        }
        Some(Cmd::Compare(args)) => {
            let copts = CompareOptions {
                suites,
                profile,
                cpu_only: cli.cpu_only,
                rounds: args.rounds.max(1),
                seed: cli.seed,
                warmup_override: cli.warmup,
                keep_worktrees: args.keep_worktrees,
            };
            let comp = compare_revisions(&repo_root, &args.baseline, &args.candidate, &copts)?;
            print_comparison_summary(&comp);
            let out_dir = cli
                .out
                .clone()
                .unwrap_or_else(|| default_out_dir(&repo_root, "compare"));
            write_comparison_artifacts(&out_dir, &comp)?;
            println!("\nArtifacts written to {}", out_dir.display());
            if !comp.compatible {
                bail!("incompatible comparison: {:?}", comp.incompatibility_reason);
            }
            Ok(())
        }
        Some(Cmd::CompareForks(args)) => {
            let copts = CompareOptions {
                suites,
                profile,
                cpu_only: cli.cpu_only,
                rounds: args.rounds.max(1),
                seed: cli.seed,
                warmup_override: cli.warmup,
                keep_worktrees: false,
            };
            let comp = compare_forks(&repo_root, &args.fork_a, &args.fork_b, &copts)?;
            print_comparison_summary(&comp);
            let out_dir = cli
                .out
                .clone()
                .unwrap_or_else(|| default_out_dir(&repo_root, "compare-forks"));
            write_comparison_artifacts(&out_dir, &comp)?;
            println!("\nArtifacts written to {}", out_dir.display());
            if !comp.compatible {
                bail!("incompatible fork comparison: {:?}", comp.incompatibility_reason);
            }
            Ok(())
        }
        Some(Cmd::CompareJson(args)) => {
            let base = RunReport::from_json_str(&std::fs::read_to_string(&args.baseline_json)?)?;
            let cand = RunReport::from_json_str(&std::fs::read_to_string(&args.candidate_json)?)?;
            let comp = compare_reports(base, cand, 1, false);
            print_comparison_summary(&comp);
            let out_dir = cli
                .out
                .clone()
                .unwrap_or_else(|| default_out_dir(&repo_root, "compare-json"));
            write_comparison_artifacts(&out_dir, &comp)?;
            println!("\nArtifacts written to {}", out_dir.display());
            Ok(())
        }
        Some(Cmd::List) => unreachable!(),
        None => {
            let adapter = XmemAdapter;
            let opts = RunOptions {
                suites,
                profile,
                cpu_only: cli.cpu_only,
                seed: cli.seed,
                round: cli.round,
                warmup_override: cli.warmup,
            };
            let report = run_all(&repo_root, &adapter, &opts);
            if let Some(json_path) = &cli.emit_json {
                if let Some(parent) = json_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(json_path, report.to_json().to_pretty_string())?;
                return Ok(());
            }
            print_run_summary(&report);
            let out_dir = cli
                .out
                .clone()
                .unwrap_or_else(|| default_out_dir(&repo_root, profile.as_str()));
            write_run_artifacts(&out_dir, &report)?;
            println!("\nArtifacts written to {}", out_dir.display());
            let failed = report
                .benchmarks
                .iter()
                .filter(|b| matches!(b.status, BenchStatus::FailedCorrectness | BenchStatus::Error))
                .count();
            if failed > 0 {
                bail!("{failed} benchmark(s) failed execution or correctness validation");
            }
            Ok(())
        }
    }
}
