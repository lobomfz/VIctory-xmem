use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use victory_benchmark_suite::adapter::BenchmarkAdapter;
use victory_benchmark_suite::adapters::xmem::XmemAdapter;
use victory_benchmark_suite::compare::{
    CompareOptions, compare_flags, compare_forks, compare_pr, compare_reports, compare_revisions,
};
use victory_benchmark_suite::env::{detect_environment, timestamp_utc_now};
use victory_benchmark_suite::protocol::{
    BenchStatus, ComparisonClass, ComparisonReport, CoverageStatus, PROTOCOL_VERSION, Profile,
    RunReport, SuiteId, workload_version,
};
use victory_benchmark_suite::report::{
    print_comparison_summary, print_run_summary, write_comparison_artifacts, write_run_artifacts,
};
use victory_benchmark_suite::sensitivity::run_sensitivity_suite;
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

    /// Benchmark a pull request against its merge-base (e.g. `--pr 305`).
    #[arg(long, value_name = "NUMBER")]
    pr: Option<u64>,

    /// Override PR merge-base with an explicitly pinned ancestor (stacked PRs).
    #[arg(long, requires = "pr")]
    base_commit: Option<String>,

    /// GitHub repository for PR metadata lookup (`owner/repo`).
    #[arg(long, default_value = "lobomfz/VIctory-xmem")]
    pr_repo: String,

    /// Disable automatic activation of opt-in flags detected in a PR diff.
    #[arg(long)]
    no_auto_flags: bool,

    /// Use only previously verified PR metadata and locally cached dependencies.
    #[arg(long, global = true)]
    offline: bool,

    /// Fail on statistically supported regressions over the allowed percentage.
    #[arg(long, global = true)]
    strict: bool,

    /// Maximum regression percentage in strict mode.
    #[arg(long, global = true, default_value_t = 5.0)]
    max_regression_pct: f64,

    /// Require benchmark coverage of all changed code in a PR.
    #[arg(long, requires = "pr")]
    require_coverage: bool,

    /// Comma-separated list of suites to execute (default: all).
    #[arg(long, global = true, value_name = "SUITES")]
    suite: Option<String>,

    /// Disable GPU benchmarks and explicitly mark them unsupported.
    #[arg(long, global = true)]
    cpu_only: bool,

    /// Require at least one successful workload backed by GPU timestamps.
    #[arg(long, global = true, conflicts_with = "cpu_only")]
    require_gpu: bool,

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

    /// Number of A/B/B/A blocks for comparisons (default: 1 in quick, 4 otherwise).
    #[arg(long, global = true)]
    blocks: Option<usize>,

    /// Limit a comparison's build and execution time in seconds.
    #[arg(long, global = true)]
    time_limit: Option<std::num::NonZeroU64>,

    /// Extra environment variable (`KEY=VAL`) passed to baseline runs.
    #[arg(long = "base-env", global = true, value_name = "KEY=VAL")]
    base_env: Vec<String>,

    /// Extra environment variable (`KEY=VAL`) passed to candidate runs.
    #[arg(long = "cand-env", global = true, value_name = "KEY=VAL")]
    cand_env: Vec<String>,

    /// Cargo feature flags for baseline build.
    #[arg(long, global = true)]
    base_features: Option<String>,

    /// Cargo feature flags for candidate build.
    #[arg(long, global = true)]
    cand_features: Option<String>,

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
    /// Compare two git revisions using isolated worktrees and A/B/B/A execution.
    Compare(CompareArgs),
    /// Compare feature/env flags on the current revision (A/B/B/A).
    CompareFlags,
    /// Compare two local fork checkouts implementing the benchmark protocol.
    CompareForks(CompareForksArgs),
    /// Compare two previously generated results.json reports offline.
    CompareJson(CompareJsonArgs),
    /// Verify benchmark sensitivity using controlled real-code regressions/improvements.
    VerifySensitivity,
    /// Print detected host CPU/GPU/driver/toolchain environment.
    Env,
    /// List available suites and workload versions.
    List,
    /// Print the adapter capabilities and compatibility fingerprints as JSON.
    Capabilities,
}

#[derive(Args)]
struct CompareArgs {
    baseline: String,
    candidate: String,
    #[arg(long)]
    rounds: Option<usize>,
    #[arg(long)]
    keep_worktrees: bool,
}

#[derive(Args)]
struct CompareForksArgs {
    fork_a: PathBuf,
    fork_b: PathBuf,
    #[arg(long)]
    rounds: Option<usize>,
}

#[derive(Args)]
struct CompareJsonArgs {
    baseline_json: PathBuf,
    candidate_json: PathBuf,
}

fn parse_kv_pairs(raw: &[String]) -> Result<Vec<(String, String)>> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let Some((k, v)) = item.split_once('=') else {
            bail!("invalid KEY=VAL pair `{item}`");
        };
        if k.trim().is_empty() {
            bail!("empty key in `{item}`");
        }
        out.push((k.trim().to_owned(), v.to_owned()));
    }
    Ok(out)
}

fn parse_features(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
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
        return Profile::parse(p).ok_or_else(|| {
            anyhow::anyhow!("invalid profile `{p}` (expected quick|standard|full)")
        });
    }
    Ok(Profile::Standard)
}

fn resolve_repo_root(arg: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = arg {
        #[cfg(windows)]
        {
            // Canonicalization adds a verbatim prefix even for ordinary paths.
            // Keep the native path form for Cargo and the MSVC linker.
            let root = std::path::absolute(p)?;
            std::fs::metadata(&root)?;
            return Ok(root);
        }
        #[cfg(not(windows))]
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

fn build_compare_opts(
    cli: &Cli,
    suites: Vec<SuiteId>,
    profile: Profile,
    rounds_override: Option<usize>,
    keep_worktrees: bool,
    out: &Path,
) -> Result<CompareOptions> {
    let default_blocks = if profile == Profile::Quick { 1 } else { 4 };
    let blocks = rounds_override
        .or(cli.blocks)
        .unwrap_or(default_blocks)
        .max(1);
    Ok(CompareOptions {
        suites,
        select_pr_suites: cli.pr.is_some() && cli.suite.is_none(),
        deadline: cli
            .time_limit
            .map(|seconds| {
                std::time::Instant::now()
                    .checked_add(std::time::Duration::from_secs(seconds.get()))
                    .ok_or_else(|| anyhow::anyhow!("--time-limit is too large"))
            })
            .transpose()?,
        checkpoint_root: Some(std::path::absolute(out)?.join("checkpoints")),
        profile,
        cpu_only: cli.cpu_only,
        rounds: blocks,
        seed: cli.seed,
        warmup_override: cli.warmup,
        keep_worktrees,
        offline: cli.offline,
        base_env: parse_kv_pairs(&cli.base_env)?,
        cand_env: parse_kv_pairs(&cli.cand_env)?,
        base_features: parse_features(cli.base_features.as_deref()),
        cand_features: parse_features(cli.cand_features.as_deref()),
    })
}

mod portable_gpu;

fn main() -> Result<()> {
    let cli = Cli::parse();
    if !cli.max_regression_pct.is_finite() || cli.max_regression_pct < 0.0 {
        bail!("--max-regression-pct must be a finite nonnegative percentage");
    }
    if cli.list || matches!(cli.cmd, Some(Cmd::List)) {
        print_suites();
        return Ok(());
    }

    let repo_root = resolve_repo_root(cli.repo_root.clone())?;
    let suites = parse_suites(cli.suite.as_deref())?;
    let profile = resolve_profile(&cli)?;

    if let Some(pr_num) = cli.pr {
        if !cli.cpu_only
            && let Some(status) = portable_gpu::run_with_cache(
                &repo_root,
                cli.time_limit.map(std::num::NonZeroU64::get),
            )?
        {
            std::process::exit(status);
        }
        let out_dir = cli
            .out
            .clone()
            .unwrap_or_else(|| default_out_dir(&repo_root, &format!("pr-{pr_num}")));
        let mut copts = build_compare_opts(&cli, suites, profile, None, false, &out_dir)?;
        let guest_pages = pr_num == 467 && cli.pr_repo.eq_ignore_ascii_case("lobomfz/VIctory-xmem");
        let portable = portable_gpu::Plan::configure(&repo_root, &out_dir, &mut copts, guest_pages)?;
        let comp = if let Some(base) = cli.base_commit.as_deref() {
            victory_benchmark_suite::compare::compare_pr_with_base(
                &repo_root,
                pr_num,
                &cli.pr_repo,
                !cli.no_auto_flags,
                copts,
                Some(base),
            )?
        } else {
            compare_pr(&repo_root, pr_num, &cli.pr_repo, !cli.no_auto_flags, copts)?
        };
        print_comparison_summary(&comp);
        write_comparison_artifacts(&out_dir, &comp)?;
        if let Some(portable) = portable {
            portable.report(&comp)?;
        }
        println!("\nArtifacts written to {}", out_dir.display());
        enforce_comparison_status(&comp, &cli);
        return Ok(());
    }

    match &cli.cmd {
        Some(Cmd::Capabilities) => {
            use victory_benchmark_suite::json::JsonValue;
            use victory_benchmark_suite::protocol::BenchmarkFingerprints;
            let adapter = XmemAdapter.info();
            let manifest = BenchmarkFingerprints::current(
                victory_benchmark_suite::env::git_revision(&repo_root),
            );
            let suites = SuiteId::ALL
                .into_iter()
                .map(|suite| {
                    JsonValue::obj([
                        ("id", JsonValue::String(suite.as_str().to_owned())),
                        (
                            "version",
                            JsonValue::Number(f64::from(workload_version(suite))),
                        ),
                    ])
                })
                .collect();
            let capabilities = JsonValue::obj([
                (
                    "protocol_version",
                    JsonValue::Number(f64::from(adapter.protocol_version)),
                ),
                ("adapter", JsonValue::String(adapter.name)),
                ("fork", JsonValue::String(adapter.fork)),
                (
                    "capabilities",
                    JsonValue::Array(
                        adapter
                            .capabilities
                            .into_iter()
                            .map(JsonValue::String)
                            .collect(),
                    ),
                ),
                ("workloads", JsonValue::Array(suites)),
                ("fingerprints", manifest.to_json()),
            ]);
            println!("{}", capabilities.to_pretty_string());
            Ok(())
        }
        Some(Cmd::Env) => {
            let (env, gpu) = detect_environment(&repo_root, cli.cpu_only);
            println!("OS/Arch:    {} {}", env.os, env.arch);
            println!("CPU:        {} ({} cores)", env.cpu_model, env.cpu_cores);
            if let Some(ram) = env.total_ram_bytes {
                println!(
                    "RAM:        {:.1} GiB",
                    ram as f64 / (1024.0 * 1024.0 * 1024.0)
                );
            }
            println!(
                "GPU:        {} ({} / {}, available={})",
                env.gpu_device, env.gpu_vendor, env.gpu_backend, gpu.available
            );
            println!("Driver:     {}", env.driver_info);
            println!("GPU reason: {}", gpu.reason);
            println!("Compiler:   {} ({})", env.rustc_version, env.build_profile);
            println!(
                "Git:        {} ({}, dirty={})",
                env.git_commit, env.git_branch, env.git_dirty
            );
            Ok(())
        }
        Some(Cmd::VerifySensitivity) => {
            let cases = run_sensitivity_suite()?;
            println!(
                "{:<42} {:>10} {:>10} {:>10} {:<26} Result",
                "Sensitivity Case", "Change", "p-value", "80% MDE", "Observed"
            );
            println!("{}", "-".repeat(100));
            let mut all_ok = true;
            for c in &cases {
                all_ok &= c.passed;
                println!(
                    "{:<42} {:>9} {:>10} {:>10} {:<26} {}",
                    c.name,
                    c.change_pct
                        .map_or_else(|| "-".to_owned(), |v| format!("{v:+.2}%")),
                    c.p_value
                        .map_or_else(|| "-".to_owned(), |v| format!("{v:.4}")),
                    c.mde_pct
                        .map_or_else(|| "-".to_owned(), |v| format!("{v:.2}%")),
                    c.observed.as_str(),
                    if c.passed { "PASS" } else { "FAIL" }
                );
            }
            if !all_ok {
                bail!("one or more controlled sensitivity checks failed");
            }
            Ok(())
        }
        Some(Cmd::CompareFlags) => {
            let out_dir = cli
                .out
                .clone()
                .unwrap_or_else(|| default_out_dir(&repo_root, "compare-flags"));
            let copts = build_compare_opts(&cli, suites, profile, None, false, &out_dir)?;
            if copts.base_env == copts.cand_env && copts.base_features == copts.cand_features {
                bail!(
                    "compare-flags requires --base-env/--cand-env or --base-features/--cand-features"
                );
            }
            let comp = compare_flags(&repo_root, &copts)?;
            print_comparison_summary(&comp);
            write_comparison_artifacts(&out_dir, &comp)?;
            println!("\nArtifacts written to {}", out_dir.display());
            enforce_comparison_status(&comp, &cli);
            Ok(())
        }
        Some(Cmd::Compare(args)) => {
            let out_dir = cli
                .out
                .clone()
                .unwrap_or_else(|| default_out_dir(&repo_root, "compare"));
            let copts = build_compare_opts(
                &cli,
                suites,
                profile,
                args.rounds,
                args.keep_worktrees,
                &out_dir,
            )?;
            let comp = compare_revisions(&repo_root, &args.baseline, &args.candidate, &copts)?;
            print_comparison_summary(&comp);
            write_comparison_artifacts(&out_dir, &comp)?;
            println!("\nArtifacts written to {}", out_dir.display());
            enforce_comparison_status(&comp, &cli);
            Ok(())
        }
        Some(Cmd::CompareForks(args)) => {
            let out_dir = cli
                .out
                .clone()
                .unwrap_or_else(|| default_out_dir(&repo_root, "compare-forks"));
            let copts = build_compare_opts(&cli, suites, profile, args.rounds, false, &out_dir)?;
            let comp = compare_forks(&repo_root, &args.fork_a, &args.fork_b, &copts)?;
            print_comparison_summary(&comp);
            write_comparison_artifacts(&out_dir, &comp)?;
            println!("\nArtifacts written to {}", out_dir.display());
            enforce_comparison_status(&comp, &cli);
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
            enforce_comparison_status(&comp, &cli);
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
                use std::io::Write;
                let parent = json_path
                    .parent()
                    .filter(|path| !path.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                std::fs::create_dir_all(parent)?;
                let mut file = tempfile::NamedTempFile::new_in(parent)?;
                file.write_all(report.to_json().to_pretty_string().as_bytes())?;
                file.persist(json_path)?;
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
                .filter(|b| {
                    matches!(
                        b.status,
                        BenchStatus::FailedCorrectness | BenchStatus::Error
                    )
                })
                .count();
            if failed > 0 {
                bail!("{failed} benchmark(s) failed execution or correctness validation");
            }
            if cli.require_gpu && !has_gpu_samples(&report) {
                eprintln!("no timestamped GPU workload completed");
                std::process::exit(5);
            }
            Ok(())
        }
    }
}

fn enforce_comparison_status(report: &ComparisonReport, cli: &Cli) {
    let (status, reason) = if report
        .deltas
        .iter()
        .any(|d| d.classification == ComparisonClass::FailedCorrectnessValidation)
    {
        (2, "benchmark correctness validation failed")
    } else if !report.compatible {
        (
            3,
            report
                .incompatibility_reason
                .as_deref()
                .unwrap_or("incompatible benchmark reports"),
        )
    } else if report.deltas.iter().any(|d| {
        d.baseline_status == BenchStatus::Error || d.candidate_status == BenchStatus::Error
    }) {
        (1, "benchmark execution failed")
    } else if cli.strict
        && report.deltas.iter().any(|d| {
            d.classification == ComparisonClass::Regression
                && d.change_pct.is_some_and(|pct| pct > cli.max_regression_pct)
        })
    {
        (4, "significant regression exceeded --max-regression-pct")
    } else if cli.require_gpu
        && (!has_gpu_samples(&report.baseline) || !has_gpu_samples(&report.candidate))
    {
        (
            5,
            "a comparison side has no completed timestamped GPU workload",
        )
    } else if cli.require_coverage
        && report.coverage.as_ref().is_none_or(|coverage| {
            matches!(
                coverage.status,
                CoverageStatus::Missing | CoverageStatus::Partial | CoverageStatus::Inferred
            )
        })
    {
        (5, "benchmark coverage is incomplete")
    } else {
        return;
    };
    eprintln!("{reason}");
    std::process::exit(status);
}

fn has_gpu_samples(report: &RunReport) -> bool {
    report.benchmarks.iter().any(|b| {
        b.is_gpu
            && b.status == BenchStatus::Passed
            && b.micro_metrics
                .as_ref()
                .is_some_and(|metrics| metrics.gpu_time_ms.is_some())
    })
}
