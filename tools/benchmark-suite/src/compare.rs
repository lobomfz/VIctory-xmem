use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::json::JsonValue;
use crate::protocol::{
    BenchStatus, BenchmarkDelta, BenchmarkResult, ComparisonClass, ComparisonReport,
    FrameComparisonSummary, MetricPair, PROTOCOL_VERSION, Profile, RunReport, SuiteId,
};
use crate::stats::{
    classify_comparison, percentile_sorted, summarize_frames, summarize_micro, welch_t_test,
};

#[derive(Debug, Clone)]
pub struct CompareOptions {
    pub suites: Vec<SuiteId>,
    pub profile: Profile,
    pub cpu_only: bool,
    pub rounds: usize,
    pub seed: u64,
    pub warmup_override: Option<usize>,
    pub keep_worktrees: bool,
}

struct PreparedTarget {
    worktree: PathBuf,
    binary: PathBuf,
    commit_sha: String,
    rev_label: String,
    owns_worktree: bool,
    git_worktree: bool,
}

impl PreparedTarget {
    fn cleanup(&self, repo_root: &Path) {
        if !self.owns_worktree {
            return;
        }
        if self.git_worktree {
            let _ = Command::new("git")
                .args(["worktree", "remove", "--force"])
                .arg(&self.worktree)
                .current_dir(repo_root)
                .output();
        }
        let _ = std::fs::remove_dir_all(&self.worktree);
    }
}

pub fn compare_revisions(
    repo_root: &Path,
    baseline_ref: &str,
    candidate_ref: &str,
    opts: &CompareOptions,
) -> Result<ComparisonReport> {
    let base_sha = resolve_commit(repo_root, baseline_ref)?;
    let cand_sha = resolve_commit(repo_root, candidate_ref)?;
    let base_short = &base_sha[..12.min(base_sha.len())];
    let cand_short = &cand_sha[..12.min(cand_sha.len())];

    let base_target = prepare_revision_target(repo_root, "base", baseline_ref, &base_sha, base_short)?;
    let cand_target = match prepare_revision_target(repo_root, "cand", candidate_ref, &cand_sha, cand_short) {
        Ok(t) => t,
        Err(e) => {
            if !opts.keep_worktrees {
                base_target.cleanup(repo_root);
            }
            return Err(e);
        }
    };

    let run_res = run_interleaved_targets(
        &base_target.worktree,
        &base_target.binary,
        Some((&base_target.commit_sha, &base_target.rev_label)),
        &cand_target.worktree,
        &cand_target.binary,
        Some((&cand_target.commit_sha, &cand_target.rev_label)),
        opts,
    );

    if !opts.keep_worktrees {
        base_target.cleanup(repo_root);
        cand_target.cleanup(repo_root);
    }
    run_res
}

pub fn compare_forks(
    repo_root: &Path,
    fork_a: &Path,
    fork_b: &Path,
    opts: &CompareOptions,
) -> Result<ComparisonReport> {
    let a = std::fs::canonicalize(fork_a)
        .with_context(|| format!("resolving fork A {}", fork_a.display()))?;
    let b = std::fs::canonicalize(fork_b)
        .with_context(|| format!("resolving fork B {}", fork_b.display()))?;
    if !a.join("tools/benchmark-suite/Cargo.toml").exists() {
        bail!(
            "fork {} does not implement tools/benchmark-suite/Cargo.toml",
            a.display()
        );
    }
    if !b.join("tools/benchmark-suite/Cargo.toml").exists() {
        bail!(
            "fork {} does not implement tools/benchmark-suite/Cargo.toml",
            b.display()
        );
    }
    let cache_root = repo_root.join("target/bench-cache");
    let bin_a = build_target_binary(&a, &cache_root.join("fork-a"))?;
    let bin_b = build_target_binary(&b, &cache_root.join("fork-b"))?;
    run_interleaved_targets(&a, &bin_a, None, &b, &bin_b, None, opts)
}

fn resolve_commit(repo_root: &Path, rev: &str) -> Result<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--verify", &format!("{rev}^{{commit}}")])
        .current_dir(repo_root)
        .output()
        .context("running git rev-parse")?;
    if !out.status.success() {
        bail!(
            "cannot resolve git revision `{rev}`: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn prepare_revision_target(
    repo_root: &Path,
    tag: &str,
    rev_label: &str,
    sha: &str,
    short_sha: &str,
) -> Result<PreparedTarget> {
    let wt_dir = repo_root
        .join("target/bench-worktrees")
        .join(format!("{tag}-{short_sha}-{}", std::process::id()));
    if wt_dir.exists() {
        let _ = std::fs::remove_dir_all(&wt_dir);
    }
    if let Some(parent) = wt_dir.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut git_worktree = false;
    let wt_attempt = Command::new("git")
        .args(["worktree", "add", "--detach"])
        .arg(&wt_dir)
        .arg(sha)
        .current_dir(repo_root)
        .output();

    if let Ok(out) = wt_attempt
        && out.status.success()
    {
        git_worktree = true;
    } else {
        // Fallback if `.git/worktrees` cannot be written (e.g., restricted sandbox):
        // materialize an exact clean snapshot via `git archive`.
        let _ = std::fs::remove_dir_all(&wt_dir);
        std::fs::create_dir_all(&wt_dir)?;
        let mut arch = Command::new("git")
            .args(["archive", "--format=tar", sha])
            .current_dir(repo_root)
            .stdout(Stdio::piped())
            .spawn()
            .context("spawning git archive")?;
        let arch_out = arch
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("missing git archive stdout"))?;
        let tar_status = Command::new("tar")
            .args(["-xf", "-"])
            .arg("-C")
            .arg(&wt_dir)
            .stdin(Stdio::from(arch_out))
            .status()
            .context("extracting git archive")?;
        let arch_status = arch.wait()?;
        if !arch_status.success() || !tar_status.success() {
            bail!("failed to materialize clean snapshot for {sha}");
        }
    }

    // If the target revision predates `tools/benchmark-suite/`, overlay our harness
    // inside the isolated worktree only so identical workloads can still run.
    let suite_cargo = wt_dir.join("tools/benchmark-suite/Cargo.toml");
    if !suite_cargo.exists() {
        let src_suite = repo_root.join("tools/benchmark-suite");
        let dst_suite = wt_dir.join("tools/benchmark-suite");
        copy_dir_filtered(&src_suite, &dst_suite)?;
        let root_toml_path = wt_dir.join("Cargo.toml");
        let root_toml = std::fs::read_to_string(&root_toml_path)
            .context("reading worktree Cargo.toml for overlay")?;
        if !root_toml.contains("tools/benchmark-suite") {
            let patched = root_toml.replacen(
                "\"xtask\"",
                "\"xtask\", \"tools/benchmark-suite\"",
                1,
            );
            std::fs::write(&root_toml_path, patched)?;
        }
    }

    let target_dir = repo_root.join("target/bench-cache").join(short_sha);
    let binary = build_target_binary(&wt_dir, &target_dir)?;

    Ok(PreparedTarget {
        worktree: wt_dir,
        binary,
        commit_sha: short_sha.to_owned(),
        rev_label: rev_label.to_owned(),
        owns_worktree: true,
        git_worktree,
    })
}

fn copy_dir_filtered(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(name_str.as_ref(), "target" | ".git") {
            continue;
        }
        let s = entry.path();
        let d = dst.join(&name);
        if entry.file_type()?.is_dir() {
            copy_dir_filtered(&s, &d)?;
        } else {
            std::fs::copy(&s, &d)?;
        }
    }
    Ok(())
}

fn build_target_binary(repo_dir: &Path, target_dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(target_dir)?;
    let status = Command::new("cargo")
        .args(["build", "--release", "-p", "victory-benchmark-suite", "--manifest-path"])
        .arg(repo_dir.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", target_dir)
        .status()
        .with_context(|| format!("building benchmark-suite in {}", repo_dir.display()))?;
    if !status.success() {
        bail!("cargo build --release failed in {}", repo_dir.display());
    }
    let bin = target_dir.join("release/victory-bench");
    if bin.exists() {
        return Ok(bin);
    }
    let exe = target_dir.join("release/victory-bench.exe");
    if exe.exists() {
        return Ok(exe);
    }
    bail!("built binary not found in {}", target_dir.display());
}

fn run_interleaved_targets(
    base_dir: &Path,
    base_bin: &Path,
    base_git: Option<(&str, &str)>,
    cand_dir: &Path,
    cand_bin: &Path,
    cand_git: Option<(&str, &str)>,
    opts: &CompareOptions,
) -> Result<ComparisonReport> {
    let tmp = tempfile::tempdir()?;
    let rounds = opts.rounds.max(1);
    let mut base_rounds = Vec::with_capacity(rounds);
    let mut cand_rounds = Vec::with_capacity(rounds);

    for r in 0..rounds {
        let b_json = tmp.path().join(format!("base_r{r}.json"));
        let c_json = tmp.path().join(format!("cand_r{r}.json"));
        if r % 2 == 0 {
            base_rounds.push(exec_round(base_bin, base_dir, base_git, opts, r, &b_json)?);
            cand_rounds.push(exec_round(cand_bin, cand_dir, cand_git, opts, r, &c_json)?);
        } else {
            cand_rounds.push(exec_round(cand_bin, cand_dir, cand_git, opts, r, &c_json)?);
            base_rounds.push(exec_round(base_bin, base_dir, base_git, opts, r, &b_json)?);
        }
    }

    let base_merged = merge_rounds(base_rounds)?;
    let cand_merged = merge_rounds(cand_rounds)?;
    Ok(compare_reports(base_merged, cand_merged, rounds, rounds > 1))
}

fn exec_round(
    bin: &Path,
    repo_dir: &Path,
    git_meta: Option<(&str, &str)>,
    opts: &CompareOptions,
    round: usize,
    out_json: &Path,
) -> Result<RunReport> {
    let mut cmd = Command::new(bin);
    if let Some((sha, branch)) = git_meta {
        cmd.env("BENCH_GIT_COMMIT", sha)
            .env("BENCH_GIT_BRANCH", branch)
            .env("BENCH_GIT_DIRTY", "0");
    }
    cmd.arg("--repo-root")
        .arg(repo_dir)
        .arg("--emit-json")
        .arg(out_json)
        .arg("--profile")
        .arg(opts.profile.as_str())
        .arg("--seed")
        .arg(opts.seed.to_string())
        .arg("--round")
        .arg(round.to_string());
    if opts.cpu_only {
        cmd.arg("--cpu-only");
    }
    if let Some(w) = opts.warmup_override {
        cmd.arg("--warmup").arg(w.to_string());
    }
    if !opts.suites.is_empty() && opts.suites.len() < SuiteId::ALL.len() {
        let list: Vec<&str> = opts.suites.iter().map(|s| s.as_str()).collect();
        cmd.arg("--suite").arg(list.join(","));
    }

    let out = cmd
        .output()
        .with_context(|| format!("executing {}", bin.display()))?;
    if !out.status.success() {
        bail!(
            "benchmark runner {} failed ({}): {}",
            bin.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let raw = std::fs::read_to_string(out_json)?;
    RunReport::from_json_str(&raw)
}

fn merge_rounds(mut rounds: Vec<RunReport>) -> Result<RunReport> {
    if rounds.is_empty() {
        bail!("no benchmark rounds executed");
    }
    if rounds.len() == 1 {
        return Ok(rounds.remove(0));
    }
    let mut first = rounds.remove(0);
    for other in rounds {
        for b_other in other.benchmarks {
            if let Some(b_first) = first
                .benchmarks
                .iter_mut()
                .find(|b| b.suite == b_other.suite && b.name == b_other.name)
            {
                if b_other.status != BenchStatus::Passed {
                    b_first.status = b_other.status;
                }
                b_first.correctness_ok &= b_other.correctness_ok;
                b_first.measured_iters += b_other.measured_iters;
                b_first.samples_ms.extend(b_other.samples_ms);
                b_first.frame_samples.extend(b_other.frame_samples);
            }
        }
    }
    for b in &mut first.benchmarks {
        if b.status != BenchStatus::Passed {
            continue;
        }
        if !b.frame_samples.is_empty() {
            b.frame_metrics = Some(summarize_frames(&b.frame_samples));
        } else if let Some(prev) = &b.micro_metrics {
            let ops_per_iter = (prev.ops_per_sec * (prev.latency_median_us / 1_000_000.0))
                .round()
                .max(1.0) as u64;
            let bytes_per_iter = prev.throughput_mb_s.map(|mb| {
                (mb * 1024.0 * 1024.0 * (prev.latency_median_us / 1_000_000.0))
                    .round() as u64
            });
            let cpu_avg = b.samples_ms.iter().sum::<f64>() / b.samples_ms.len().max(1) as f64;
            b.micro_metrics = Some(summarize_micro(
                &b.samples_ms,
                ops_per_iter,
                bytes_per_iter,
                cpu_avg,
                prev.gpu_time_ms,
                prev.sync_time_ms,
                prev.compile_time_ms,
                prev.bvh_build_ms,
                prev.bvh_traverse_ms,
                prev.queue_depth,
                prev.ram_peak_bytes,
                prev.vram_peak_bytes,
            ));
        }
    }
    Ok(first)
}

pub fn compare_reports(
    baseline: RunReport,
    candidate: RunReport,
    rounds: usize,
    interleaved: bool,
) -> ComparisonReport {
    let mut incompatibility_reason = None;
    if baseline.protocol_version != candidate.protocol_version {
        incompatibility_reason = Some(format!(
            "protocol mismatch: baseline={} vs candidate={}",
            baseline.protocol_version, candidate.protocol_version
        ));
    }

    let mut base_map: BTreeMap<(String, String), &BenchmarkResult> = BTreeMap::new();
    let mut cand_map: BTreeMap<(String, String), &BenchmarkResult> = BTreeMap::new();
    let mut keys: BTreeSet<(String, String)> = BTreeSet::new();

    for b in &baseline.benchmarks {
        let k = (b.suite.clone(), b.name.clone());
        keys.insert(k.clone());
        base_map.insert(k, b);
    }
    for c in &candidate.benchmarks {
        let k = (c.suite.clone(), c.name.clone());
        keys.insert(k.clone());
        cand_map.insert(k, c);
    }

    let mut deltas = Vec::new();
    for k in &keys {
        let (suite, name) = k;
        let Some(b) = base_map.get(k) else {
            deltas.push(BenchmarkDelta {
                suite: suite.clone(),
                name: name.clone(),
                is_gpu: cand_map[k].is_gpu,
                baseline_status: BenchStatus::Unsupported,
                candidate_status: cand_map[k].status,
                baseline_median_ms: None,
                candidate_median_ms: None,
                change_pct: None,
                p_value: None,
                baseline_cv_pct: None,
                candidate_cv_pct: None,
                classification: ComparisonClass::Unsupported,
                note: "missing from baseline report".to_owned(),
            });
            continue;
        };
        let Some(c) = cand_map.get(k) else {
            deltas.push(BenchmarkDelta {
                suite: suite.clone(),
                name: name.clone(),
                is_gpu: b.is_gpu,
                baseline_status: b.status,
                candidate_status: BenchStatus::Unsupported,
                baseline_median_ms: None,
                candidate_median_ms: None,
                change_pct: None,
                p_value: None,
                baseline_cv_pct: None,
                candidate_cv_pct: None,
                classification: ComparisonClass::Unsupported,
                note: "missing from candidate report".to_owned(),
            });
            continue;
        };

        if b.workload_version != c.workload_version {
            incompatibility_reason.get_or_insert_with(|| {
                format!(
                    "workload version mismatch for {name}: baseline v{} vs candidate v{}",
                    b.workload_version, c.workload_version
                )
            });
            deltas.push(BenchmarkDelta {
                suite: suite.clone(),
                name: name.clone(),
                is_gpu: b.is_gpu || c.is_gpu,
                baseline_status: b.status,
                candidate_status: c.status,
                baseline_median_ms: None,
                candidate_median_ms: None,
                change_pct: None,
                p_value: None,
                baseline_cv_pct: None,
                candidate_cv_pct: None,
                classification: ComparisonClass::Inconclusive,
                note: format!(
                    "incompatible workload version (v{} vs v{})",
                    b.workload_version, c.workload_version
                ),
            });
            continue;
        }

        let (class, change_pct, p_val, note) = classify_comparison(
            b.status,
            c.status,
            b.correctness_ok,
            c.correctness_ok,
            &b.samples_ms,
            &c.samples_ms,
        );

        let med = |r: &BenchmarkResult| -> Option<f64> {
            if r.samples_ms.is_empty() {
                return None;
            }
            let mut s = r.samples_ms.clone();
            s.sort_by(f64::total_cmp);
            Some(percentile_sorted(&s, 0.50))
        };
        let cv = |r: &BenchmarkResult| -> Option<f64> {
            r.frame_metrics
                .as_ref()
                .map(|m| m.cv_pct)
                .or_else(|| r.micro_metrics.as_ref().map(|m| m.cv_pct))
        };

        deltas.push(BenchmarkDelta {
            suite: suite.clone(),
            name: name.clone(),
            is_gpu: b.is_gpu || c.is_gpu,
            baseline_status: b.status,
            candidate_status: c.status,
            baseline_median_ms: med(b),
            candidate_median_ms: med(c),
            change_pct,
            p_value: p_val,
            baseline_cv_pct: cv(b),
            candidate_cv_pct: cv(c),
            classification: class,
            note,
        });
    }

    let frame_summary = build_frame_summary(&baseline, &candidate);

    ComparisonReport {
        protocol_version: PROTOCOL_VERSION,
        compatible: incompatibility_reason.is_none(),
        incompatibility_reason,
        baseline,
        candidate,
        rounds,
        interleaved,
        deltas,
        frame_summary,
    }
}

fn build_frame_summary(base: &RunReport, cand: &RunReport) -> Option<FrameComparisonSummary> {
    let bf = base
        .benchmarks
        .iter()
        .find(|b| b.suite == "frame" && b.frame_metrics.is_some())?;
    let cf = cand
        .benchmarks
        .iter()
        .find(|b| b.suite == "frame" && b.frame_metrics.is_some())?;
    let bm = bf.frame_metrics.as_ref()?;
    let cm = cf.frame_metrics.as_ref()?;

    let (class, _, p_val, _) = classify_comparison(
        bf.status,
        cf.status,
        bf.correctness_ok,
        cf.correctness_ok,
        &bf.samples_ms,
        &cf.samples_ms,
    );

    let pct = |a: f64, b: f64| -> String {
        if a.abs() <= 1e-12 {
            "n/a".to_owned()
        } else {
            format!("{:+.2}%", (b - a) / a * 100.0)
        }
    };
    let opt_ms = |o: Option<f64>| match o {
        Some(v) => format!("{v:.3} ms"),
        None => "unsupported".to_owned(),
    };
    let opt_mb = |o: Option<u64>| match o {
        Some(v) => format!("{:.1} MiB", v as f64 / (1024.0 * 1024.0)),
        None => "unsupported".to_owned(),
    };
    let opt_pct = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(x), Some(y)) => pct(x, y),
        _ => "unsupported".to_owned(),
    };
    let opt_u64_pct = |a: Option<u64>, b: Option<u64>| match (a, b) {
        (Some(x), Some(y)) => pct(x as f64, y as f64),
        _ => "unsupported".to_owned(),
    };

    let rows = vec![
        MetricPair {
            label: "Synthetic average FPS".to_owned(),
            baseline: format!("{:.1}", bm.synthetic_avg_fps),
            candidate: format!("{:.1}", cm.synthetic_avg_fps),
            change: pct(bm.synthetic_avg_fps, cm.synthetic_avg_fps),
        },
        MetricPair {
            label: "1% low".to_owned(),
            baseline: format!("{:.1} fps", bm.low_1pct_fps),
            candidate: format!("{:.1} fps", cm.low_1pct_fps),
            change: pct(bm.low_1pct_fps, cm.low_1pct_fps),
        },
        MetricPair {
            label: "P99 frame time".to_owned(),
            baseline: format!("{:.3} ms", bm.p99_frame_ms),
            candidate: format!("{:.3} ms", cm.p99_frame_ms),
            change: pct(bm.p99_frame_ms, cm.p99_frame_ms),
        },
        MetricPair {
            label: "CPU time".to_owned(),
            baseline: format!("{:.3} ms", bm.cpu_avg_ms),
            candidate: format!("{:.3} ms", cm.cpu_avg_ms),
            change: pct(bm.cpu_avg_ms, cm.cpu_avg_ms),
        },
        MetricPair {
            label: "GPU time".to_owned(),
            baseline: opt_ms(bm.gpu_avg_ms),
            candidate: opt_ms(cm.gpu_avg_ms),
            change: opt_pct(bm.gpu_avg_ms, cm.gpu_avg_ms),
        },
        MetricPair {
            label: "VRAM usage".to_owned(),
            baseline: opt_mb(bm.vram_peak_bytes),
            candidate: opt_mb(cm.vram_peak_bytes),
            change: opt_u64_pct(bm.vram_peak_bytes, cm.vram_peak_bytes),
        },
    ];

    let _ = JsonValue::Null;
    let _ = welch_t_test(&bf.samples_ms, &cf.samples_ms);
    Some(FrameComparisonSummary {
        rows,
        classification: class,
        p_value: p_val,
    })
}
