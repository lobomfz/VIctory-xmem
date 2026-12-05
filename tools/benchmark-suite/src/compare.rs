use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::pr::{self, analyze_coverage};
use crate::protocol::{
    BenchStatus, BenchmarkDelta, BenchmarkResult, ComparisonClass, ComparisonReport,
    FrameComparisonSummary, MetricPair, MicroMetrics, OutputEquivalence, PROTOCOL_VERSION,
    PrSummary, Profile, RunReport, SuiteId,
};
use crate::stats::{
    TimingComparison, classify_comparison, classify_paired_blocks, mean, median, summarize_frames,
    summarize_micro,
};

#[derive(Debug, Clone)]
pub struct CompareOptions {
    pub suites: Vec<SuiteId>,
    pub select_pr_suites: bool,
    pub deadline: Option<Instant>,
    pub checkpoint_root: Option<PathBuf>,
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
    let harness = tempfile::tempdir()?;
    copy_dir_filtered(&repo_root.join("tools/benchmark-suite"), harness.path())?;

    let base_target = prepare_revision_target(
        repo_root,
        "base",
        baseline_ref,
        &base_sha,
        harness.path(),
        &opts.base_features,
        opts,
    )?;
    let cand_target = match prepare_revision_target(
        repo_root,
        "cand",
        candidate_ref,
        &cand_sha,
        harness.path(),
        &opts.cand_features,
        opts,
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
    opts: CompareOptions,
) -> Result<ComparisonReport> {
    compare_pr_with_base(repo_root, pr_number, pr_repo, auto_flags, opts, None)
}

pub fn compare_pr_with_base(
    repo_root: &Path,
    pr_number: u64,
    pr_repo: &str,
    auto_flags: bool,
    mut opts: CompareOptions,
    base_override: Option<&str>,
) -> Result<ComparisonReport> {
    let pr_info: PrSummary =
        pr::resolve_pr_with_base(repo_root, pr_number, pr_repo, opts.offline, base_override)?;
    if opts.select_pr_suites {
        if pr::documentation_only(&pr_info.changed_files) {
            let mut baseline = crate::run_all(
                repo_root,
                &crate::adapters::xmem::XmemAdapter,
                &crate::RunOptions {
                    suites: Vec::new(),
                    cpu_only: true,
                    profile: opts.profile,
                    seed: opts.seed,
                    warmup_override: opts.warmup_override,
                    ..crate::RunOptions::default()
                },
            );
            let mut candidate = baseline.clone();
            for (report, sha) in [
                (&mut baseline, &pr_info.base_sha),
                (&mut candidate, &pr_info.head_sha),
            ] {
                report.environment.git_commit = sha.clone();
                if let Some(fingerprints) = &mut report.fingerprints {
                    fingerprints.production_revision = sha.clone();
                }
            }
            let mut report = compare_reports(baseline, candidate, 0, false);
            report.coverage = Some(analyze_coverage(
                &pr_info.changed_files,
                &pr_info.changed_functions,
                None,
                &report.candidate,
            ));
            report.pr_info = Some(pr_info);
            return Ok(report);
        }
        let selected = pr::select_suites(&pr_info.changed_files, &pr_info.changed_functions);
        if !selected.is_empty() {
            eprintln!(
                "PR workloads selected by changed paths: {}",
                selected
                    .iter()
                    .map(|suite| suite.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            opts.suites = selected;
        } else {
            bail!("no benchmark suite maps to the changed files; choose a workload with --suite");
        }
    }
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
        &pr_info.changed_functions,
        comp.compatible.then_some(&comp.baseline),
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
        opts,
    )?;
    let cand_bin = if opts.base_features == opts.cand_features {
        base_bin.clone()
    } else {
        build_target_binary(
            repo_root,
            &cache_root.join(format!("flags-cand-{short_sha}")),
            &opts.cand_features,
            opts,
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
    let bin_a = build_target_binary(&a, &cache_root.join("fork-a"), &opts.base_features, opts)?;
    let bin_b = build_target_binary(&b, &cache_root.join("fork-b"), &opts.cand_features, opts)?;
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
    harness: &Path,
    features: &[String],
    opts: &CompareOptions,
) -> Result<PreparedTarget> {
    let short_sha = &sha[..12.min(sha.len())];
    let feature_key = blake3::hash(features.join("\0").as_bytes()).to_hex();
    let artifact_suffix = if features.is_empty() {
        short_sha.to_owned()
    } else {
        format!("{short_sha}-{}", &feature_key[..12])
    };
    let target_dir = repo_root.join("target/bench-cache").join(artifact_suffix);
    if opts.cpu_only && !opts.keep_worktrees {
        let worktree = cached_cpu_snapshot(repo_root, sha, harness)?;
        let target_dir =
            target_dir.join(worktree.file_name().context("missing CPU snapshot name")?);
        let binary = build_target_binary(&worktree, &target_dir, features, opts)?;
        return Ok(PreparedTarget {
            worktree,
            binary,
            commit_sha: sha.to_owned(),
            rev_label: rev_label.to_owned(),
            owns_worktree: false,
            git_worktree: false,
        });
    }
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
        archive_snapshot(repo_root, sha, &wt_dir)?;
    }

    overlay_harness(&wt_dir, harness)?;
    let binary = build_target_binary(&wt_dir, &target_dir, features, opts)?;

    Ok(PreparedTarget {
        worktree: wt_dir,
        binary,
        commit_sha: sha.to_owned(),
        rev_label: rev_label.to_owned(),
        owns_worktree: true,
        git_worktree,
    })
}

fn archive_snapshot(repo: &Path, revision: &str, destination: &Path) -> Result<()> {
    let mut archive = Command::new("git")
        .args(["archive", "--format=tar", revision])
        .current_dir(repo)
        .stdout(Stdio::piped())
        .spawn()
        .context("spawning git archive")?;
    let tar_status = Command::new("tar")
        .args(["-xf", "-", "-C"])
        .arg(destination)
        .stdin(Stdio::from(
            archive.stdout.take().context("missing archive stream")?,
        ))
        .status();
    if !archive.wait()?.success() || !tar_status.context("extracting revision archive")?.success() {
        bail!("failed to materialize clean snapshot for {revision}");
    }
    Ok(())
}

fn overlay_harness(snapshot: &Path, harness: &Path) -> Result<()> {
    let destination = snapshot.join("tools/benchmark-suite");
    if destination.exists() {
        std::fs::remove_dir_all(&destination)?;
    }
    copy_dir_filtered(harness, &destination)?;
    let manifest = snapshot.join("Cargo.toml");
    let contents = std::fs::read_to_string(&manifest).context("reading workspace Cargo.toml")?;
    if !contents.contains("tools/benchmark-suite") {
        let patched = contents.replacen("\"xtask\"", "\"xtask\", \"tools/benchmark-suite\"", 1);
        if patched == contents {
            bail!("cannot add the harness to {}", manifest.display());
        }
        std::fs::write(manifest, patched)?;
    }
    Ok(())
}

fn cached_cpu_snapshot(repo: &Path, revision: &str, harness: &Path) -> Result<PathBuf> {
    let root = repo.join("target/bench-snapshots");
    std::fs::create_dir_all(&root)?;
    let mut hash = blake3::Hasher::new();
    hash.update(b"victory-cpu-snapshot-v1");
    for path in [
        "Cargo.toml",
        "build.rs",
        "historical.rs",
        "historical_gpu_written_fixture.rs",
        "historical_span_fixture.rs",
        "historical_queue_fixture.rs",
        "src",
    ] {
        hash_snapshot_inputs(harness, &harness.join(path), &mut hash)?;
    }
    // The snapshot name also appears inside the Cargo target path. MASM
    // rejects long object-file arguments on Windows.
    #[cfg(windows)]
    let destination = {
        hash.update(revision.as_bytes());
        root.join(&hash.finalize().to_hex()[..24])
    };
    #[cfg(not(windows))]
    let destination = root.join(format!("{revision}-{}", hash.finalize().to_hex()));
    if destination.is_dir() {
        eprintln!("Reusing verification snapshot for {}", &revision[..12]);
        return Ok(destination);
    }
    let staging = tempfile::tempdir_in(&root)?;
    archive_snapshot(repo, revision, staging.path())?;
    overlay_harness(staging.path(), harness)?;
    if let Err(error) = std::fs::rename(staging.path(), &destination)
        && !destination.is_dir()
    {
        return Err(error).context("publishing CPU revision snapshot");
    }
    Ok(destination)
}

fn hash_snapshot_inputs(root: &Path, path: &Path, hash: &mut blake3::Hasher) -> Result<()> {
    if path.is_dir() {
        let mut entries = std::fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            hash_snapshot_inputs(root, &entry.path(), hash)?;
        }
    } else {
        let name = path.strip_prefix(root)?.to_string_lossy();
        let contents = std::fs::read(path)?;
        for field in [name.as_bytes(), contents.as_slice()] {
            hash.update(&(field.len() as u64).to_le_bytes())
                .update(field);
        }
    }
    Ok(())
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
    opts: &CompareOptions,
) -> Result<PathBuf> {
    std::fs::create_dir_all(target_dir)?;
    let mut cmd = Command::new("cargo");
    cmd.current_dir(repo_dir);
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
    if opts.offline {
        cmd.env("CARGO_NET_OFFLINE", "true");
    }
    if !features.is_empty() {
        cmd.arg("--features").arg(features.join(","));
    }
    let status = run_bounded(&mut cmd, opts.deadline)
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

#[cfg(windows)]
mod windows_child;

fn run_bounded(cmd: &mut Command, deadline: Option<Instant>) -> Result<std::process::ExitStatus> {
    let Some(deadline) = deadline else {
        return Ok(cmd.status()?);
    };
    if Instant::now() >= deadline {
        bail!(
            "comparison time limit reached before starting {}",
            cmd.get_program().to_string_lossy()
        );
    }
    run_bounded_until(cmd, || Instant::now() >= deadline)
}

fn run_bounded_until(
    cmd: &mut Command,
    mut should_stop: impl FnMut() -> bool,
) -> Result<std::process::ExitStatus> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    #[cfg(windows)]
    let (mut child, job) = windows_child::spawn(cmd)?;
    #[cfg(not(windows))]
    let mut child = cmd.spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if should_stop() {
            #[cfg(unix)]
            {
                let _ = Command::new("/bin/kill")
                    .args(["-KILL", "--", &format!("-{}", child.id())])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            #[cfg(windows)]
            drop(job);
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "comparison time limit reached while running {}",
                cmd.get_program().to_string_lossy()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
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
    let temporary;
    let checkpoint = if let Some(root) = &opts.checkpoint_root {
        std::fs::create_dir_all(root)?;
        let path = tempfile::Builder::new()
            .prefix("attempt-")
            .tempdir_in(root)?
            .keep();
        eprintln!("Completed runs will be saved in {}", path.display());
        path
    } else {
        temporary = tempfile::tempdir()?;
        temporary.path().to_path_buf()
    };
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
            let out_json = checkpoint.join(format!("b{b}_s{slot_idx}_{label}.json"));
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
    cmd.current_dir(repo_dir);
    isolate_switches(&mut cmd);
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    for key in ["BENCH_GIT_COMMIT", "BENCH_GIT_BRANCH", "BENCH_GIT_DIRTY"] {
        cmd.env_remove(key);
    }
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

    let log_file = tempfile::NamedTempFile::new()?;
    cmd.stdout(Stdio::null())
        .stderr(Stdio::from(log_file.reopen()?));
    let status = run_bounded(&mut cmd, opts.deadline)
        .with_context(|| format!("executing round {round} with {}", bin.display()))?;
    if !status.success() {
        bail!(
            "benchmark runner {} failed ({}): {}",
            bin.display(),
            status,
            std::fs::read_to_string(log_file.path())
                .unwrap_or_default()
                .trim()
        );
    }
    let raw = std::fs::read_to_string(out_json)?;
    RunReport::from_json_str(&raw)
}

pub fn merge_rounds(rounds: Vec<RunReport>) -> Result<RunReport> {
    let runs = rounds.len();
    let mut rounds = rounds.into_iter();
    let mut first = rounds.next().context("no benchmark rounds executed")?;
    let mut workloads = BTreeMap::new();
    let mut secondary = vec![Vec::new(); first.benchmarks.len()];
    for (index, bench) in first.benchmarks.iter_mut().enumerate() {
        let key = (bench.suite.clone(), bench.name.clone());
        if workloads
            .insert(key, (index, bench.measured_iters))
            .is_some()
        {
            bail!("duplicate benchmark {}", bench.name);
        }
        if bench.status == BenchStatus::Passed && bench.samples_ms.len() != bench.measured_iters {
            bail!("inconsistent sample count for {}", bench.name);
        }
        bench.run_medians_ms = median(&bench.samples_ms).into_iter().collect();
        secondary[index].extend(bench.micro_metrics.clone());
    }

    for (number, round) in rounds.enumerate() {
        if first.protocol_version != round.protocol_version
            || first.profile != round.profile
            || first.seed != round.seed
            || first.harness_hash != round.harness_hash
            || first.fingerprints != round.fingerprints
            || first.benchmarks.len() != round.benchmarks.len()
        {
            bail!("incompatible benchmark configuration in run {}", number + 2);
        }
        let mut seen = BTreeSet::new();
        for other in round.benchmarks {
            let key = (other.suite.clone(), other.name.clone());
            let &(index, iterations) = workloads.get(&key).with_context(|| {
                format!("unexpected benchmark {} in run {}", other.name, number + 2)
            })?;
            if !seen.insert(index) {
                bail!("duplicate benchmark {} in run {}", other.name, number + 2);
            }
            let bench = &mut first.benchmarks[index];
            if bench.workload_version != other.workload_version
                || bench.seed != other.seed
                || bench.is_gpu != other.is_gpu
                || bench.warmup_iters != other.warmup_iters
                || !same_gpu_workload(bench, &other)
                || !same_frame_workload(bench, &other)
                || (bench.status == BenchStatus::Passed
                    && other.status == BenchStatus::Passed
                    && (iterations != other.measured_iters || other.samples_ms.len() != iterations))
            {
                bail!("incompatible workload {} in run {}", other.name, number + 2);
            }
            if other.status == BenchStatus::FailedCorrectness
                || (other.status == BenchStatus::Passed && !other.correctness_ok)
            {
                bench.status = BenchStatus::FailedCorrectness;
                bench.reason = other
                    .reason
                    .or_else(|| Some(format!("correctness failed in run {}", number + 2)));
            } else if bench.status != BenchStatus::FailedCorrectness && bench.status != other.status
            {
                bench.status = BenchStatus::Error;
                bench.reason = Some(format!("execution status changed in run {}", number + 2));
            } else if bench.status == BenchStatus::Passed
                && (bench.correctness_digest != other.correctness_digest
                    || bench.extra.get("rejected_digest") != other.extra.get("rejected_digest"))
            {
                bench.status = BenchStatus::FailedCorrectness;
                bench.reason = Some(format!("digest diverged in round {}", number + 2));
            }
            bench.correctness_ok &= other.correctness_ok && bench.status == BenchStatus::Passed;
            bench.run_medians_ms.extend(median(&other.samples_ms));
            bench.measured_iters += other.measured_iters;
            bench.samples_ms.extend(other.samples_ms);
            bench.frame_samples.extend(other.frame_samples);
            secondary[index].extend(other.micro_metrics);
        }
    }

    for (bench, metrics) in first.benchmarks.iter_mut().zip(secondary) {
        if bench.run_medians_ms.len() != runs {
            bench.run_medians_ms.clear();
        }
        if bench.status != BenchStatus::Passed {
            continue;
        }
        if !bench.frame_samples.is_empty() {
            bench.frame_metrics = Some(summarize_frames(&bench.frame_samples));
        } else if let Some(first) = metrics.first() {
            bench.micro_metrics = Some(merge_micro(&bench.samples_ms, first, &metrics));
        }
    }
    Ok(first)
}

fn merge_micro(samples: &[f64], first: &MicroMetrics, metrics: &[MicroMetrics]) -> MicroMetrics {
    let ops = (first.ops_per_sec * (first.latency_median_us / 1_000_000.0))
        .round()
        .max(1.0) as u64;
    let bytes = first
        .throughput_mb_s
        .map(|mb| (mb * 1024.0 * 1024.0 * (first.latency_median_us / 1_000_000.0)).round() as u64);
    let average = |get: fn(&MicroMetrics) -> Option<f64>| {
        let mut sum = 0.0;
        for metric in metrics {
            sum += get(metric)?;
        }
        Some(sum / metrics.len() as f64)
    };
    let peak = |get: fn(&MicroMetrics) -> Option<u64>| metrics.iter().filter_map(get).max();
    summarize_micro(
        samples,
        ops,
        bytes,
        mean(&metrics.iter().map(|m| m.cpu_time_ms).collect::<Vec<_>>()),
        average(|m| m.gpu_time_ms),
        average(|m| m.sync_time_ms),
        average(|m| m.compile_time_ms),
        average(|m| m.bvh_build_ms),
        average(|m| m.bvh_traverse_ms),
        peak(|m| m.queue_depth),
        peak(|m| m.ram_peak_bytes),
        peak(|m| m.vram_peak_bytes),
    )
}

fn compare_timings(
    b: &BenchmarkResult,
    c: &BenchmarkResult,
    interleaved: bool,
) -> TimingComparison {
    if b.status != BenchStatus::Passed
        || c.status != BenchStatus::Passed
        || !b.correctness_ok
        || !c.correctness_ok
    {
        let (class, change_pct, p_value, note) = classify_comparison(
            b.status,
            c.status,
            b.correctness_ok,
            c.correctness_ok,
            &[],
            &[],
        );
        return TimingComparison {
            class,
            change_pct,
            p_value,
            confidence: None,
            note,
        };
    }
    if interleaved {
        classify_paired_blocks(&b.run_medians_ms, &c.run_medians_ms)
    } else {
        TimingComparison {
            class: ComparisonClass::Inconclusive,
            change_pct: median(&b.samples_ms)
                .zip(median(&c.samples_ms))
                .map(|(a, b)| (b - a) / a * 100.0),
            p_value: None,
            confidence: None,
            note: "descriptive timing; independent paired blocks are unavailable".to_owned(),
        }
    }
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
        // Keep the rejection gate. An independently enabled optimization can
        // change a case rejected by a different optimization; identify the cases
        // instead of treating changed code as proven semantically equivalent.
        let names: std::collections::BTreeSet<&str> = b.extra.keys().chain(c.extra.keys())
            .map(String::as_str).filter(|key| key.starts_with("rejected_case/")).collect();
        let changed: Vec<&str> = names.into_iter().filter(|key| b.extra.get(*key) != c.extra.get(*key))
            .map(|key| key.trim_start_matches("rejected_case/")).collect();
        let detail = if changed.is_empty() { String::new() } else { format!("; changed cases: {}", changed.join(", ")) };
        return (
            OutputEquivalence::Diverged,
            Some(format!("rejected fallback DXIL changed ({br} vs {cr}){detail}; isolate switches and verify affected fixtures")),
        );
    }
    if b.correctness_digest == c.correctness_digest {
        return (OutputEquivalence::DeterministicIdentical, None);
    }

    let decision_oracle = match b.name.as_str() {
        "residency/promotion_ranking" => Some("promotion_weight_and_budget"),
        "residency/promotion_ranking_shadow" => Some("promotion_weight_and_shadow_diff"),
        "residency/vram_pressure_budget" => Some("vram_pressure_hysteresis_bounds"),
        "textures/gpu_written_staging_policy" => Some("staging_coverage_and_refresh"),
        "textures/stream_queue_policy" => Some("due_queue_membership_and_budget"),
        "textures/stream_queue_lifecycle" => Some("due_queue_lifecycle_fairness"),
        _ => None,
    };
    if let Some(oracle) = decision_oracle
        && [b, c].iter().all(|result| {
            result
                .extra
                .get("decision_oracle")
                .is_some_and(|value| value == oracle)
        })
    {
        return (OutputEquivalence::StructurallyValidUnverified,
            Some("different policy decisions matched their independent fixture oracles; runtime parity is unverified".to_owned()));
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
            | "shaders/guest_load_clusters_extended"
            | "shaders/uniform_guest_loads"
            | "shaders/uniform_smem_and_wide_loads"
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
    let compatible_contract = match (&baseline.fingerprints, &candidate.fingerprints) {
        (Some(base), Some(cand)) => base.compatible_with(cand),
        (None, None) => {
            !baseline.harness_hash.is_empty() && baseline.harness_hash == candidate.harness_hash
        }
        _ => false,
    };
    let mut incompatibility_reason = if !compatible_contract {
        Some(
            "missing or different protocol, workload, measurement, or toolchain fingerprint"
                .to_owned(),
        )
    } else if baseline.profile != candidate.profile
        || baseline.seed != candidate.seed
        || baseline.environment.build_profile != candidate.environment.build_profile
        || baseline.adapter.protocol_version != candidate.adapter.protocol_version
    {
        Some("workload profile, build profile, or seed mismatch".to_owned())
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
            incompatibility_reason
                .get_or_insert_with(|| format!("missing baseline workload {name}"));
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
                confidence: None,
                baseline_cv_pct: None,
                candidate_cv_pct: None,
                equivalence: OutputEquivalence::NotApplicable,
                classification: ComparisonClass::Unsupported,
                note: "missing from baseline report".to_owned(),
            });
            continue;
        };
        let Some(c) = cand_map.get(k) else {
            incompatibility_reason
                .get_or_insert_with(|| format!("missing candidate workload {name}"));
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
                confidence: None,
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
                confidence: None,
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

        let frame_mismatch = !same_frame_workload(b, c);
        let (equiv, equiv_note) = if frame_mismatch {
            (
                OutputEquivalence::NotApplicable,
                Some("different frame execution plans or fixtures".to_owned()),
            )
        } else {
            check_equivalence(b, c)
        };
        if b.status == BenchStatus::Passed
            && c.status == BenchStatus::Passed
            && (b.measured_iters != c.measured_iters
                || b.warmup_iters != c.warmup_iters
                || b.seed != c.seed
                || b.is_gpu != c.is_gpu
                || !same_gpu_workload(b, c)
                || frame_mismatch)
        {
            incompatibility_reason
                .get_or_insert_with(|| format!("workload configuration mismatch for {name}"));
        }
        let TimingComparison {
            mut class,
            change_pct,
            p_value,
            confidence,
            mut note,
        } = compare_timings(b, c, interleaved);

        if equiv == OutputEquivalence::Diverged {
            class = ComparisonClass::FailedCorrectnessValidation;
            if let Some(en) = equiv_note {
                note = en;
            }
        } else if let Some(en) = equiv_note {
            note = format!("{note}; {en}");
        }
        let different_adapter = baseline
            .fingerprints
            .as_ref()
            .zip(candidate.fingerprints.as_ref())
            .is_some_and(|(base, cand)| base.adapter != cand.adapter);
        if different_adapter && equiv == OutputEquivalence::StructurallyValidUnverified {
            class = ComparisonClass::Inconclusive;
            note.push_str("; cross-adapter output parity remains unverified");
        }

        let med = |r: &BenchmarkResult| median(&r.samples_ms);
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
            p_value,
            confidence,
            baseline_cv_pct: cv(b),
            candidate_cv_pct: cv(c),
            equivalence: equiv,
            classification: class,
            note,
        });
    }

    if let Some(reason) = &incompatibility_reason {
        for delta in &mut deltas {
            delta.change_pct = None;
            delta.p_value = None;
            delta.confidence = None;
            if matches!(
                delta.classification,
                ComparisonClass::Improvement
                    | ComparisonClass::Regression
                    | ComparisonClass::NoSignificantDifference
            ) {
                delta.classification = ComparisonClass::Inconclusive;
                delta.note = format!("incompatible comparison: {reason}");
            }
        }
    }

    let frame_summary = if incompatibility_reason.is_none() {
        build_frame_summary(&baseline, &candidate, &deltas)
    } else {
        None
    };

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

fn build_frame_summary(
    base: &RunReport,
    cand: &RunReport,
    deltas: &[BenchmarkDelta],
) -> Option<FrameComparisonSummary> {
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

    let result = deltas
        .iter()
        .find(|delta| delta.suite == bf.suite && delta.name == bf.name)?;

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
        classification: result.classification,
        p_value: result.p_value,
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

fn same_gpu_workload(a: &BenchmarkResult, b: &BenchmarkResult) -> bool {
    ["gpu_mode", "gpu_device_id", "gpu_adapter", "gpu_workload"]
        .iter()
        .all(|key| a.extra.get(*key) == b.extra.get(*key))
}

fn same_frame_workload(a: &BenchmarkResult, b: &BenchmarkResult) -> bool {
    a.name != "frame/synthetic_workload"
        || a.status != BenchStatus::Passed
        || b.status != BenchStatus::Passed
        || [
            "active_stages",
            "unsupported_stages",
            "fixture_hash",
            "operation_counts",
        ]
        .iter()
        .all(|key| {
            a.extra
                .get(*key)
                .is_some_and(|value| !value.is_empty() && Some(value) == b.extra.get(*key))
        })
}

#[cfg(all(test, unix))]
mod execution_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn time_budget_terminates_an_active_subprocess() {
        let scratch = tempfile::tempdir().unwrap();
        let ready_path = scratch.path().join("ready.pid");
        let tmp_path = scratch.path().join("ready.pid.tmp");
        let failsafe = Instant::now() + Duration::from_secs(15);
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "printf '%s' \"$$\" > \"$BENCH_TEST_TMP_PID\" && mv \"$BENCH_TEST_TMP_PID\" \"$BENCH_TEST_READY_PID\" && exec /bin/sleep 30",
        ])
        .env("BENCH_TEST_TMP_PID", &tmp_path)
        .env("BENCH_TEST_READY_PID", &ready_path);

        let mut observed_pid: Option<u32> = None;
        let result = run_bounded_until(&mut cmd, || {
            if let Ok(text) = std::fs::read_to_string(&ready_path)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                observed_pid = Some(pid);
                return true;
            }
            Instant::now() >= failsafe
        });
        assert!(result.unwrap_err().to_string().contains("time limit"));
        let pid = observed_pid.expect("child process did not write readiness PID within failsafe");
        let alive = Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        assert!(!alive, "timed-out child process {pid} survived termination");

        let pre_expired = run_bounded(Command::new("/bin/sleep").arg("1"), Some(Instant::now()));
        assert!(pre_expired
            .unwrap_err()
            .to_string()
            .contains("before starting"));
    }

    #[test]
    fn a_failed_round_preserves_completed_run_reports() {
        let scratch = tempfile::tempdir().unwrap();
        let directory = scratch.path();
        let runner = directory.join("runner");
        std::fs::write(
            &runner,
            r#"#!/bin/sh
while [ "$#" -gt 0 ]; do
    case "$1" in
        --emit-json) dest="$2"; shift ;;
        --round) round="$2"; shift ;;
    esac
    shift
done
[ "$round" = 0 ] || exit 13
cp fixture.json "$dest"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fixture = crate::run_all(
            directory,
            &crate::adapters::xmem::XmemAdapter,
            &crate::RunOptions {
                suites: Vec::new(),
                cpu_only: true,
                ..crate::RunOptions::default()
            },
        );
        std::fs::write(
            directory.join("fixture.json"),
            fixture.to_json().to_pretty_string(),
        )
        .unwrap();
        let checkpoints = directory.join("checkpoints");
        let opts = CompareOptions {
            suites: vec![SuiteId::Memory],
            select_pr_suites: false,
            deadline: None,
            checkpoint_root: Some(checkpoints.clone()),
            profile: Profile::Quick,
            cpu_only: true,
            rounds: 1,
            seed: 1,
            warmup_override: None,
            keep_worktrees: false,
            offline: true,
            base_env: Vec::new(),
            cand_env: Vec::new(),
            base_features: Vec::new(),
            cand_features: Vec::new(),
        };
        assert!(
            run_abba_targets(directory, &runner, None, directory, &runner, None, &opts).is_err()
        );
        let attempt = std::fs::read_dir(checkpoints)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let saved = std::fs::read_to_string(attempt.join("b0_s0_A.json")).unwrap();
        assert!(RunReport::from_json_str(&saved).is_ok());
        assert!(!attempt.join("b0_s1_B.json").exists());
    }
}
