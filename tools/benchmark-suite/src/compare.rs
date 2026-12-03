use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::pr::{self, analyze_coverage};
use crate::protocol::{
    BenchStatus, BenchmarkDelta, BenchmarkResult, ComparisonClass, ComparisonReport,
    FrameComparisonSummary, MetricPair, OutputEquivalence, PROTOCOL_VERSION, PrSummary, Profile,
    RunReport, SuiteId,
};
use crate::stats::{classify_comparison, percentile_sorted, summarize_frames, summarize_micro};

#[derive(Debug, Clone)]
pub struct CompareOptions {
    pub suites: Vec<SuiteId>,
    pub profile: Profile,
    pub cpu_only: bool,
    /// Number of A/B/B/A blocks (each block executes Baseline, Candidate, Candidate, Baseline).
    pub rounds: usize,
    pub seed: u64,
    pub warmup_override: Option<usize>,
    pub keep_worktrees: bool,
    pub offline: bool,
    pub base_env: Vec<(String, String)>,
    pub cand_env: Vec<(String, String)>,
    pub base_features: Vec<String>,
    pub cand_features: Vec<String>,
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

    let base_target = prepare_revision_target(
        repo_root,
        "base",
        baseline_ref,
        &base_sha,
        base_short,
        &opts.base_features,
        opts.offline,
    )?;
    let cand_target = match prepare_revision_target(
        repo_root,
        "cand",
        candidate_ref,
        &cand_sha,
        cand_short,
        &opts.cand_features,
        opts.offline,
    ) {
        Ok(t) => t,
        Err(e) => {
            if !opts.keep_worktrees {
                base_target.cleanup(repo_root);
            }
            return Err(e);
        }
    };

    let run_res = run_abba_targets(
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

pub fn compare_pr(
    repo_root: &Path,
    pr_number: u64,
    pr_repo: &str,
    auto_flags: bool,
    mut opts: CompareOptions,
) -> Result<ComparisonReport> {
    let pr_info: PrSummary = pr::resolve_pr(repo_root, pr_number, pr_repo, opts.offline)?;
    if auto_flags {
        for flag in &pr_info.auto_flags {
            if !opts.cand_env.iter().any(|(k, _)| k == &flag.name) {
                opts.cand_env.push((flag.name.clone(), flag.value.clone()));
            }
        }
    }
    let mut comp = compare_revisions(repo_root, &pr_info.base_sha, &pr_info.head_sha, &opts)?;
    let coverage = analyze_coverage(
        &pr_info.changed_files,
        Some(&comp.baseline),
        &comp.candidate,
    );
    comp.pr_info = Some(pr_info);
    comp.coverage = Some(coverage);
    Ok(comp)
}

pub fn compare_flags(repo_root: &Path, opts: &CompareOptions) -> Result<ComparisonReport> {
    let sha = resolve_commit(repo_root, "HEAD")?;
    let short_sha = &sha[..12.min(sha.len())];
    let cache_root = repo_root.join("target/bench-cache");
    let base_bin = build_target_binary(
        repo_root,
        &cache_root.join(format!("flags-base-{short_sha}")),
        &opts.base_features,
        opts.offline,
    )?;
    let cand_bin = if opts.base_features == opts.cand_features {
        base_bin.clone()
    } else {
        build_target_binary(
            repo_root,
            &cache_root.join(format!("flags-cand-{short_sha}")),
            &opts.cand_features,
            opts.offline,
        )?
    };
    run_abba_targets(repo_root, &base_bin, None, repo_root, &cand_bin, None, opts)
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
    let bin_a = build_target_binary(
        &a,
        &cache_root.join("fork-a"),
        &opts.base_features,
        opts.offline,
    )?;
    let bin_b = build_target_binary(
        &b,
        &cache_root.join("fork-b"),
        &opts.cand_features,
        opts.offline,
    )?;
    run_abba_targets(&a, &bin_a, None, &b, &bin_b, None, opts)
}

fn resolve_commit(repo_root: &Path, rev: &str) -> Result<String> {
    let out = Command::new("git")
        .args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ])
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
    features: &[String],
    offline: bool,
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

    {
        let src_suite = repo_root.join("tools/benchmark-suite");
        let dst_suite = wt_dir.join("tools/benchmark-suite");
        if dst_suite.exists() {
            let _ = std::fs::remove_dir_all(&dst_suite);
        }
        copy_dir_filtered(&src_suite, &dst_suite)?;
        let root_toml_path = wt_dir.join("Cargo.toml");
        let root_toml = std::fs::read_to_string(&root_toml_path)
            .context("reading worktree Cargo.toml for overlay")?;
        if !root_toml.contains("tools/benchmark-suite") {
            let patched =
                root_toml.replacen("\"xtask\"", "\"xtask\", \"tools/benchmark-suite\"", 1);
            std::fs::write(&root_toml_path, patched)?;
        }
    }

    let feat_suffix = if features.is_empty() {
        String::new()
    } else {
        format!("-{}", features.join("_"))
    };
    let target_dir = repo_root
        .join("target/bench-cache")
        .join(format!("{short_sha}{feat_suffix}"));
    let binary = build_target_binary(&wt_dir, &target_dir, features, offline)?;

    Ok(PreparedTarget {
        worktree: wt_dir,
        binary,
        commit_sha: sha.to_owned(),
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

fn build_target_binary(
    repo_dir: &Path,
    target_dir: &Path,
    features: &[String],
    offline: bool,
) -> Result<PathBuf> {
    std::fs::create_dir_all(target_dir)?;
    let mut cmd = Command::new("cargo");
    cmd.args([
        "build",
        "--release",
        "-p",
        "victory-benchmark-suite",
        "--manifest-path",
    ])
    .arg(repo_dir.join("Cargo.toml"))
    .env("CARGO_TARGET_DIR", target_dir);
    isolate_switches(&mut cmd);
    if offline {
        cmd.env("CARGO_NET_OFFLINE", "true");
    }
    if !features.is_empty() {
        cmd.arg("--features").arg(features.join(","));
    }
    let status = cmd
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

/// Executes `blocks` of **A/B/B/A** (Baseline, Candidate, Candidate, Baseline)
/// so thermal drift and host noise are symmetrically cancelled across pairs.
fn run_abba_targets(
    base_dir: &Path,
    base_bin: &Path,
    base_git: Option<(&str, &str)>,
    cand_dir: &Path,
    cand_bin: &Path,
    cand_git: Option<(&str, &str)>,
    opts: &CompareOptions,
) -> Result<ComparisonReport> {
    let tmp = tempfile::tempdir()?;
    let blocks = opts.rounds.max(1);
    let mut base_runs = Vec::with_capacity(blocks * 2);
    let mut cand_runs = Vec::with_capacity(blocks * 2);
    let mut schedule = Vec::with_capacity(blocks * 4);
    let mut run_idx = 0usize;

    for b in 0..blocks {
        // Order within each block: A, B, B, A
        let steps = [("A", true), ("B", false), ("B", false), ("A", true)];
        for (slot_idx, (label, is_base)) in steps.into_iter().enumerate() {
            schedule.push(label.to_owned());
            let out_json = tmp.path().join(format!("b{b}_s{slot_idx}_{label}.json"));
            if is_base {
                base_runs.push(exec_round(
                    base_bin,
                    base_dir,
                    base_git,
                    &opts.base_env,
                    opts,
                    run_idx,
                    &out_json,
                )?);
            } else {
                cand_runs.push(exec_round(
                    cand_bin,
                    cand_dir,
                    cand_git,
                    &opts.cand_env,
                    opts,
                    run_idx,
                    &out_json,
                )?);
            }
            run_idx += 1;
        }
    }

    let base_merged = merge_rounds(base_runs)?;
    let cand_merged = merge_rounds(cand_runs)?;
    let mut report = compare_reports(base_merged, cand_merged, blocks * 2, true);
    report.schedule = schedule;
    report.baseline_env = opts.base_env.clone();
    report.candidate_env = opts.cand_env.clone();
    Ok(report)
}

fn exec_round(
    bin: &Path,
    repo_dir: &Path,
    git_meta: Option<(&str, &str)>,
    extra_env: &[(String, String)],
    opts: &CompareOptions,
    round: usize,
    out_json: &Path,
) -> Result<RunReport> {
    let mut cmd = Command::new(bin);
    isolate_switches(&mut cmd);
    if let Some((sha, branch)) = git_meta {
        cmd.env("BENCH_GIT_COMMIT", sha)
            .env("BENCH_GIT_BRANCH", branch)
            .env("BENCH_GIT_DIRTY", "0");
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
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

pub fn merge_rounds(mut rounds: Vec<RunReport>) -> Result<RunReport> {
    if rounds.is_empty() {
        bail!("no benchmark rounds executed");
    }
    if rounds.len() == 1 {
        return Ok(rounds.remove(0));
    }
    let mut first = rounds.remove(0);
    for (r_idx, other) in rounds.into_iter().enumerate() {
        let round_num = r_idx + 1;
        for b_other in other.benchmarks {
            if let Some(b_first) = first
                .benchmarks
                .iter_mut()
                .find(|b| b.suite == b_other.suite && b.name == b_other.name)
            {
                if b_other.status != BenchStatus::Passed {
                    b_first.status = b_other.status;
                    if b_first.reason.is_none() {
                        b_first.reason = b_other.reason.clone();
                    }
                } else if b_first.status == BenchStatus::Passed {
                    if !b_other.correctness_ok {
                        b_first.correctness_ok = false;
                        b_first.status = BenchStatus::FailedCorrectness;
                        b_first.reason = b_other.reason.clone().or_else(|| {
                            Some(format!("correctness failed in A/B/B/A round {round_num}"))
                        });
                    } else if b_other.correctness_digest != b_first.correctness_digest {
                        b_first.correctness_ok = false;
                        b_first.status = BenchStatus::FailedCorrectness;
                        b_first.reason = Some(format!(
                            "digest diverged in round {round_num}: {} vs {}",
                            b_first.correctness_digest, b_other.correctness_digest
                        ));
                    } else if b_first.extra.contains_key("rejected_digest")
                        && b_other.extra.get("rejected_digest")
                            != b_first.extra.get("rejected_digest")
                    {
                        b_first.correctness_ok = false;
                        b_first.status = BenchStatus::FailedCorrectness;
                        b_first.reason = Some(format!(
                            "rejected fallback digest diverged in round {round_num}"
                        ));
                    }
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
                (mb * 1024.0 * 1024.0 * (prev.latency_median_us / 1_000_000.0)).round() as u64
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

pub fn check_equivalence(
    b: &BenchmarkResult,
    c: &BenchmarkResult,
) -> (OutputEquivalence, Option<String>) {
    if b.status != BenchStatus::Passed || c.status != BenchStatus::Passed {
        if b.status == BenchStatus::FailedCorrectness || c.status == BenchStatus::FailedCorrectness
        {
            return (
                OutputEquivalence::Diverged,
                Some("benchmark failed correctness validation".to_owned()),
            );
        }
        return (OutputEquivalence::NotApplicable, None);
    }
    if !b.correctness_ok || !c.correctness_ok {
        return (
            OutputEquivalence::Diverged,
            Some("output failed correctness validation".to_owned()),
        );
    }
    if let (Some(br), Some(cr)) = (
        b.extra.get("rejected_digest"),
        c.extra.get("rejected_digest"),
    ) && br != cr
    {
        return (
            OutputEquivalence::Diverged,
            Some(format!("rejected fallback DXIL changed ({br} vs {cr})")),
        );
    }
    if b.correctness_digest == c.correctness_digest {
        return (OutputEquivalence::DeterministicIdentical, None);
    }

    // Never auto-classify differing DXIL hashes as SemanticallyVerified without
    // GPU/interpreter execution; distinguish StructurallyValidUnverified vs Diverged.
    let base_valid = b.extra.get("structural_valid").is_some_and(|s| s == "true");
    let cand_valid = c.extra.get("structural_valid").is_some_and(|s| s == "true");

    if b.name == "frame/synthetic_workload" {
        let non_shader_same = b.extra.contains_key("non_shader_digest")
            && b.extra.get("non_shader_digest") == c.extra.get("non_shader_digest");
        if non_shader_same && base_valid && cand_valid {
            return (
                OutputEquivalence::StructurallyValidUnverified,
                Some(
                    "non-shader stages identical; shader DXIL structurally valid, semantic equivalence UNVERIFIED on CPU"
                        .to_owned(),
                ),
            );
        }
        return (
            OutputEquivalence::Diverged,
            Some(format!(
                "frame non-shader stages or structural validation diverged ({} vs {})",
                b.correctness_digest, c.correctness_digest
            )),
        );
    }

    if matches!(
        b.name.as_str(),
        "shaders/translate_corpus"
            | "shaders/guest_load_clusters"
            | "shaders/uniform_guest_loads"
            | "shaders/node_probe_emit"
    ) && base_valid
        && cand_valid
    {
        let dxil_note = match (
            b.extra
                .get("dxil_bytes")
                .and_then(|s| s.parse::<isize>().ok()),
            c.extra
                .get("dxil_bytes")
                .and_then(|s| s.parse::<isize>().ok()),
        ) {
            (Some(bb), Some(cb)) => {
                let diff = cb - bb;
                format!(
                    "structurally valid DXIL transform ({bb} -> {cb} B, {diff:+} B); semantic equivalence UNVERIFIED on CPU"
                )
            }
            _ => "structurally valid DXIL transform; semantic equivalence UNVERIFIED on CPU"
                .to_owned(),
        };
        return (
            OutputEquivalence::StructurallyValidUnverified,
            Some(dxil_note),
        );
    }

    (
        OutputEquivalence::Diverged,
        Some(format!(
            "output digest mismatch ({} vs {})",
            b.correctness_digest, c.correctness_digest
        )),
    )
}

pub fn compare_reports(
    baseline: RunReport,
    candidate: RunReport,
    rounds: usize,
    interleaved: bool,
) -> ComparisonReport {
    let mut incompatibility_reason =
        if baseline.harness_hash.is_empty() || baseline.harness_hash != candidate.harness_hash {
            Some("missing or different benchmark harness fingerprint".to_owned())
        } else if baseline.profile != candidate.profile || baseline.seed != candidate.seed {
            Some("profile or seed mismatch".to_owned())
        } else {
            None
        };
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
                equivalence: OutputEquivalence::NotApplicable,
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
                equivalence: OutputEquivalence::NotApplicable,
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
                equivalence: OutputEquivalence::NotApplicable,
                classification: ComparisonClass::Inconclusive,
                note: format!(
                    "incompatible workload version (v{} vs v{})",
                    b.workload_version, c.workload_version
                ),
            });
            continue;
        }

        let (equiv, equiv_note) = check_equivalence(b, c);
        let (mut class, change_pct, p_val, mut note) = classify_comparison(
            b.status,
            c.status,
            b.correctness_ok,
            c.correctness_ok,
            &b.samples_ms,
            &c.samples_ms,
        );

        if equiv == OutputEquivalence::Diverged {
            class = ComparisonClass::FailedCorrectnessValidation;
            if let Some(en) = equiv_note {
                note = en;
            }
        } else if let Some(en) = equiv_note {
            note = format!("{note}; {en}");
        }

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
            equivalence: equiv,
            classification: class,
            note,
        });
    }

    let frame_summary = build_frame_summary(&baseline, &candidate);

    ComparisonReport {
        protocol_version: PROTOCOL_VERSION,
        compatible: incompatibility_reason.is_none(),
        incompatibility_reason,
        pr_info: None,
        coverage: None,
        baseline,
        candidate,
        rounds,
        interleaved,
        schedule: Vec::new(),
        baseline_env: Vec::new(),
        candidate_env: Vec::new(),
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

    let tp_label = if bm.gpu_avg_ms.is_some() && cm.gpu_avg_ms.is_some() {
        "Synthetic workload FPS eq"
    } else {
        "CPU synthetic FPS eq"
    };
    let rows = vec![
        MetricPair {
            label: tp_label.to_owned(),
            baseline: format!("{:.1}", bm.synthetic_avg_fps),
            candidate: format!("{:.1}", cm.synthetic_avg_fps),
            change: pct(bm.synthetic_avg_fps, cm.synthetic_avg_fps),
        },
        MetricPair {
            label: "1% low (P99 eq)".to_owned(),
            baseline: format!("{:.1} fps", bm.low_1pct_fps),
            candidate: format!("{:.1} fps", cm.low_1pct_fps),
            change: pct(bm.low_1pct_fps, cm.low_1pct_fps),
        },
        MetricPair {
            label: "1% low (slowest 1% avg)".to_owned(),
            baseline: format!("{:.1} fps", bm.low_1pct_avg_fps),
            candidate: format!("{:.1} fps", cm.low_1pct_avg_fps),
            change: pct(bm.low_1pct_avg_fps, cm.low_1pct_avg_fps),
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

    Some(FrameComparisonSummary {
        rows,
        classification: class,
        p_value: p_val,
    })
}

fn isolate_switches(cmd: &mut Command) {
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("VICTORY_")
        {
            cmd.env_remove(name);
        }
    }
}
