use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::json::{self, JsonValue};
use crate::protocol::{
    ActivationSummary, BenchStatus, CoverageReport, CoverageStatus, DetectedFlag, FileCoverage,
    PrSummary, RunReport,
};

pub fn resolve_pr(repo_root: &Path, pr_number: u64, pr_repo: &str) -> Result<PrSummary> {
    let mut title = format!("PR #{pr_number}");
    let mut url = format!("https://github.com/{pr_repo}/pull/{pr_number}");
    let mut base_ref = "origin/main".to_owned();
    let mut gh_head_sha: Option<String> = None;

    if let Some(gh) = find_gh()
        && let Ok(out) = Command::new(gh)
            .args([
                "pr",
                "view",
                &pr_number.to_string(),
                "--repo",
                pr_repo,
                "--json",
                "title,url,baseRefName,headRefOid",
            ])
            .current_dir(repo_root)
            .output()
        && out.status.success()
        && let Ok(val) = json::parse(&String::from_utf8_lossy(&out.stdout))
        && let Some(obj) = val.as_obj()
    {
        if let Some(t) = obj.get("title").and_then(JsonValue::as_str) {
            title = t.to_owned();
        }
        if let Some(u) = obj.get("url").and_then(JsonValue::as_str) {
            url = u.to_owned();
        }
        if let Some(b) = obj.get("baseRefName").and_then(JsonValue::as_str) {
            let cand = format!("origin/{b}");
            if rev_exists(repo_root, &cand) {
                base_ref = cand;
            } else if rev_exists(repo_root, b) {
                base_ref = b.to_owned();
            }
        }
        if let Some(h) = obj.get("headRefOid").and_then(JsonValue::as_str) {
            gh_head_sha = Some(h.to_owned());
        }
    }

    let (head_ref, head_sha) = resolve_pr_head(repo_root, pr_number, gh_head_sha.as_deref())?;
    let base_target = if rev_exists(repo_root, &base_ref) {
        base_ref.clone()
    } else if rev_exists(repo_root, "main") {
        base_ref = "main".to_owned();
        "main".to_owned()
    } else {
        base_ref = "HEAD".to_owned();
        "HEAD".to_owned()
    };

    let base_sha = merge_base(repo_root, &base_target, &head_sha)?;
    let changed_files = diff_files(repo_root, &base_sha, &head_sha)?;
    let auto_flags = detect_pr_flags(repo_root, &base_sha, &head_sha)?;

    Ok(PrSummary {
        number: pr_number,
        repo: pr_repo.to_owned(),
        title,
        url,
        base_ref,
        base_sha,
        head_ref,
        head_sha,
        changed_files,
        auto_flags,
    })
}

fn find_gh() -> Option<&'static str> {
    ["gh", "/opt/homebrew/bin/gh", "/usr/local/bin/gh"]
        .into_iter()
        .find(|&bin| {
            Command::new(bin)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
}

fn rev_exists(repo_root: &Path, rev: &str) -> bool {
    Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")])
        .current_dir(repo_root)
        .output()
        .is_ok_and(|o| o.status.success())
}

fn rev_sha(repo_root: &Path, rev: &str) -> Result<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--verify", &format!("{rev}^{{commit}}")])
        .current_dir(repo_root)
        .output()
        .context("running git rev-parse")?;
    if !out.status.success() {
        bail!(
            "failed to resolve `{rev}`: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn resolve_pr_head(
    repo_root: &Path,
    pr_number: u64,
    gh_head_sha: Option<&str>,
) -> Result<(String, String)> {
    let candidates = [
        format!("refs/remotes/origin/pr/{pr_number}"),
        format!("refs/remotes/upstream/pr/{pr_number}"),
        format!("refs/pull/{pr_number}/head"),
        format!("origin/pr/{pr_number}"),
    ];
    for c in &candidates {
        if rev_exists(repo_root, c) {
            return Ok((c.clone(), rev_sha(repo_root, c)?));
        }
    }
    if let Some(sha) = gh_head_sha
        && rev_exists(repo_root, sha)
    {
        return Ok((format!("pr/{pr_number}"), sha.to_owned()));
    }
    // Attempt fetching from origin or upstream into a local ref.
    for remote in ["origin", "upstream"] {
        let refspec = format!("pull/{pr_number}/head:refs/remotes/{remote}/pr/{pr_number}");
        let fetch = Command::new("git")
            .args(["fetch", remote, &refspec])
            .current_dir(repo_root)
            .output();
        if let Ok(o) = fetch
            && o.status.success()
        {
            let r = format!("refs/remotes/{remote}/pr/{pr_number}");
            return Ok((r.clone(), rev_sha(repo_root, &r)?));
        }
    }
    bail!(
        "cannot resolve PR #{pr_number} locally (`origin/pr/{pr_number}` missing and `git fetch` failed)"
    )
}

fn merge_base(repo_root: &Path, base: &str, head: &str) -> Result<String> {
    let out = Command::new("git")
        .args(["merge-base", base, head])
        .current_dir(repo_root)
        .output()
        .context("running git merge-base")?;
    if out.status.success() {
        let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !sha.is_empty() {
            return Ok(sha);
        }
    }
    rev_sha(repo_root, base)
}

fn diff_files(repo_root: &Path, base_sha: &str, head_sha: &str) -> Result<Vec<String>> {
    let out = Command::new("git")
        .args(["diff", "--name-only", base_sha, head_sha])
        .current_dir(repo_root)
        .output()
        .context("running git diff --name-only")?;
    if !out.status.success() {
        bail!(
            "git diff --name-only failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
}

pub fn detect_pr_flags(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
) -> Result<Vec<DetectedFlag>> {
    let out = Command::new("git")
        .args(["diff", "-U2", base_sha, head_sha, "--", "*.rs", "*.md"])
        .current_dir(repo_root)
        .output()
        .context("running git diff for flag detection")?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(parse_opt_in_flags_from_diff(&text))
}

/// Scans unified diff text for newly introduced opt-in `VICTORY_*` env switches
/// (checking `== "1"` / `is_some_and` / default `0` in `.rs` and `.md` hunks).
pub fn parse_opt_in_flags_from_diff(diff: &str) -> Vec<DetectedFlag> {
    let mut current_file = String::new();
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();
    let mut removed_switches = BTreeSet::new();
    let mut added_rs_lines: Vec<(String, String)> = Vec::new();
    let mut added_md_optin = BTreeSet::new();

    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            current_file = rest.trim().to_owned();
            continue;
        }
        if line.starts_with("---") || line.starts_with("@@") {
            continue;
        }
        if let Some(rem) = line.strip_prefix('-') {
            for name in extract_victory_names(rem) {
                removed_switches.insert(name);
            }
            continue;
        }
        if let Some(add) = line.strip_prefix('+') {
            if current_file.ends_with(".rs") && !current_file.starts_with("xtask/") {
                added_rs_lines.push((current_file.clone(), add.to_owned()));
            } else if current_file.ends_with(".md")
                && (add.contains("| `0` |") || add.contains("Opt in") || add.contains("opt-in"))
            {
                for name in extract_victory_names(add) {
                    added_md_optin.insert(name);
                }
            }
        }
    }

    for (file, line) in &added_rs_lines {
        for name in extract_victory_names(line) {
            if removed_switches.contains(&name) || seen.contains(&name) {
                continue;
            }
            let is_opt_in_rs = line.contains("== \"1\"")
                || line.contains("switch::on")
                || added_md_optin.contains(&name);
            let is_default_on = line.contains("!= \"0\"") || line.contains("is_none_or");
            if is_opt_in_rs && !is_default_on {
                seen.insert(name.clone());
                found.push(DetectedFlag {
                    name,
                    value: "1".to_owned(),
                    source_file: file.clone(),
                    reason: "newly introduced opt-in PR switch detected in diff".to_owned(),
                });
            }
        }
    }

    found
}

fn extract_victory_names(text: &str) -> Vec<String> {
    const PREFIX: &str = "VICTORY_";
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(PREFIX) {
        let tail = &rest[at + PREFIX.len()..];
        let len = tail
            .bytes()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
            .count();
        let suffix = tail[..len].trim_end_matches('_');
        if !suffix.is_empty() && !suffix.starts_with("TEST_") {
            names.push(format!("{PREFIX}{suffix}"));
        }
        rest = &tail[len..];
    }
    names
}

fn parse_u64_extra(extra: &std::collections::BTreeMap<String, String>, key: &str) -> Option<u64> {
    extra.get(key).and_then(|s| s.parse::<u64>().ok())
}

fn measure_activation(baseline: Option<&RunReport>, candidate: &RunReport) -> Option<ActivationSummary> {
    let base_map: std::collections::BTreeMap<&str, &crate::protocol::BenchmarkResult> = baseline
        .map(|b| b.benchmarks.iter().map(|r| (r.name.as_str(), r)).collect())
        .unwrap_or_default();

    let mut eligible_total = 0u64;
    let mut rejected_total = 0u64;
    let mut rejected_unchanged: Option<bool> = None;
    let mut activated_benchmarks = Vec::new();
    let mut metric_deltas = Vec::new();

    for cand_r in &candidate.benchmarks {
        if cand_r.status != BenchStatus::Passed {
            continue;
        }
        let el = parse_u64_extra(&cand_r.extra, "eligible_cases").unwrap_or(0);
        let rej = parse_u64_extra(&cand_r.extra, "rejected_cases").unwrap_or(0);
        if el == 0 && rej == 0 {
            continue;
        }
        eligible_total += el;
        rejected_total += rej;

        let Some(base_r) = base_map.get(cand_r.name.as_str()) else {
            continue;
        };
        if let (Some(br), Some(cr)) = (
            base_r.extra.get("rejected_digest"),
            cand_r.extra.get("rejected_digest"),
        ) {
            let ok = br == cr;
            rejected_unchanged = Some(rejected_unchanged.map_or(ok, |prev| prev && ok));
            if !ok {
                metric_deltas.push(format!("{}: rejected_digest CHANGED ({br} -> {cr})", cand_r.name));
            }
        }

        let mut changed = false;
        for (key, label) in [
            ("handle_from_heap_total", "heap_handles"),
            ("handle_from_heap_uniform", "uniform_handles"),
            ("handle_from_heap_nonuniform", "nonuniform_handles"),
            ("directory_loads", "dir_loads"),
            ("guest_raw_buffer_loads", "guest_raw_loads"),
            ("dxil_instructions", "dxil_insts"),
            ("dxil_bytes", "dxil_bytes"),
        ] {
            if let (Some(bv), Some(cv)) = (
                parse_u64_extra(&base_r.extra, key),
                parse_u64_extra(&cand_r.extra, key),
            ) && bv != cv
            {
                changed = true;
                let diff = cv as i64 - bv as i64;
                metric_deltas.push(format!("{}: {label} {bv} -> {cv} ({diff:+})", cand_r.name));
            }
        }
        if changed {
            activated_benchmarks.push(cand_r.name.clone());
        }
    }

    if eligible_total == 0 && rejected_total == 0 && metric_deltas.is_empty() {
        return None;
    }

    let verified = !activated_benchmarks.is_empty() && rejected_unchanged != Some(false);
    Some(ActivationSummary {
        verified,
        eligible_cases: eligible_total,
        activated_benchmarks,
        rejected_cases: rejected_total,
        rejected_unchanged,
        metric_deltas,
    })
}

pub fn analyze_coverage(
    changed_files: &[String],
    baseline: Option<&RunReport>,
    candidate: &RunReport,
) -> CoverageReport {
    let passed: BTreeSet<&str> = candidate
        .benchmarks
        .iter()
        .filter(|b| b.status == BenchStatus::Passed)
        .map(|b| b.name.as_str())
        .collect();
    let activation = measure_activation(baseline, candidate);
    let activated_set: BTreeSet<&str> = activation
        .as_ref()
        .map(|a| a.activated_benchmarks.iter().map(String::as_str).collect())
        .unwrap_or_default();

    let mut files = Vec::new();
    let mut doc_files_ignored = 0usize;
    let mut code_files_total = 0usize;
    let mut code_files_covered = 0usize;
    let mut code_files_verified = 0usize;
    let mut any_partial_gpu_gap = false;

    for file in changed_files {
        if is_non_runtime_file(file) {
            doc_files_ignored += 1;
            continue;
        }
        code_files_total += 1;
        let (exercised_by, gap) = classify_file_coverage(file, &passed);
        let covered = !exercised_by.is_empty();
        let has_verified_activation = exercised_by
            .iter()
            .any(|b| activated_set.contains(b.as_str()));
        let verification = if !covered {
            "uncovered".to_owned()
        } else if has_verified_activation {
            code_files_verified += 1;
            "verified".to_owned()
        } else {
            "inferred".to_owned()
        };
        if covered {
            code_files_covered += 1;
        }
        if gap.is_some() {
            any_partial_gpu_gap = true;
        }
        files.push(FileCoverage {
            file: file.clone(),
            covered,
            verification,
            exercised_by,
            gap_reason: gap,
        });
    }

    let status = if code_files_total == 0 {
        CoverageStatus::Inferred
    } else if code_files_covered == 0 {
        CoverageStatus::Missing
    } else if code_files_covered < code_files_total || any_partial_gpu_gap {
        CoverageStatus::Partial
    } else if code_files_verified == code_files_total && activation.as_ref().is_some_and(|a| a.verified) {
        CoverageStatus::Verified
    } else {
        CoverageStatus::Inferred
    };

    let act_note = match &activation {
        Some(a) if a.verified => format!(
            " Verified activation on {} ({}; rejected fallback unchanged: {}).",
            a.activated_benchmarks.join(", "),
            a.metric_deltas.join(", "),
            a.rejected_unchanged
                .map_or("n/a", |ok| if ok { "yes" } else { "NO" })
        ),
        Some(a) if a.rejected_unchanged == Some(false) => {
            " WARNING: rejected fallback DXIL changed unexpectedly.".to_owned()
        }
        Some(_) => " No activation delta observed between baseline and candidate.".to_owned(),
        None => String::new(),
    };

    let summary = match status {
        CoverageStatus::Verified => format!(
            "All {code_files_total} changed code file(s) executed with verified activation ({doc_files_ignored} doc/tooling file(s) ignored).{act_note}"
        ),
        CoverageStatus::Inferred => format!(
            "{code_files_covered}/{code_files_total} changed code file(s) mapped to passing CPU benchmarks (inferred; {doc_files_ignored} doc/tooling file(s) ignored).{act_note}"
        ),
        CoverageStatus::Partial => format!(
            "{code_files_covered}/{code_files_total} changed code file(s) exercised on CPU ({code_files_verified} with verified codegen activation); remaining file(s) or GPU execution paths are uncovered.{act_note}"
        ),
        CoverageStatus::Missing => format!(
            "MISSING COVERAGE: 0/{code_files_total} changed code file(s) are exercised by passing benchmarks on this host/profile. Do not interpret unrelated passing CPU suites as neutral PR performance."
        ),
    };

    CoverageReport {
        status,
        code_files_total,
        code_files_covered,
        code_files_verified,
        doc_files_ignored,
        activation,
        files,
        summary,
    }
}

fn is_non_runtime_file(path: &str) -> bool {
    path.ends_with(".md")
        || path.starts_with("docs/")
        || path.starts_with(".github/")
        || path.starts_with("tools/benchmark-suite/")
        || matches!(path, "LICENSE" | ".gitignore" | ".gitattributes")
}

fn classify_file_coverage(file: &str, passed: &BTreeSet<&str>) -> (Vec<String>, Option<String>) {
    let has = |name: &str| passed.contains(name);

    if file.starts_with("crates/victory-shader/src/bvh.rs") {
        let mut ex = Vec::new();
        if has("raytracing/bvh_build_and_traverse") {
            ex.push("raytracing/bvh_build_and_traverse".to_owned());
        }
        if has("frame/synthetic_workload") {
            ex.push("frame/synthetic_workload".to_owned());
        }
        let gap = (!has("raytracing/gpu_hw_node_probe"))
            .then(|| "GPU BVH hardware execution not run on this host".to_owned());
        return (ex, gap);
    }

    if file.starts_with("crates/victory-shader/src/") {
        let mut ex = Vec::new();
        for name in [
            "shaders/translate_corpus",
            "shaders/guest_load_clusters",
            "shaders/uniform_guest_loads",
            "shaders/structurise_guard_runs",
            "shaders/node_probe_emit",
            "descriptors/shader_resource_tracking",
            "frame/synthetic_workload",
        ] {
            if has(name) {
                ex.push(name.to_owned());
            }
        }
        let gap = if file.contains("emit/lower.rs") || file.contains("emit/bitcode") || file.contains("emit/mod.rs") {
            (!has("shaders/gpu_execute"))
                .then(|| "DXIL translation is exercised on CPU; GPU execution of lowered DXIL was skipped/unsupported".to_owned())
        } else {
            None
        };
        return (ex, gap);
    }

    if file.starts_with("crates/victory-formats/src/texture") {
        let mut ex = Vec::new();
        for name in [
            "textures/layout_thousands",
            "textures/tile_detile_streaming",
            "frame/synthetic_workload",
        ] {
            if has(name) {
                ex.push(name.to_owned());
            }
        }
        return (ex, None);
    }

    if file.starts_with("crates/victory-pipeline/src/") {
        let mut ex = Vec::new();
        for name in ["memory/pipeline_cache_blake3", "frame/synthetic_workload"] {
            if has(name) {
                ex.push(name.to_owned());
            }
        }
        return (ex, None);
    }

    if matches!(
        file,
        "crates/victory-gpu/src/descriptor.rs" | "crates/victory-gpu/src/device.rs"
    ) {
        let mut ex = Vec::new();
        if has("descriptors/d3d12x_heap_and_copy") {
            ex.push("descriptors/d3d12x_heap_and_copy".to_owned());
        }
        let gap = ex
            .is_empty()
            .then(|| "Windows-target COM descriptor paths are unsupported on this host".to_owned());
        return (ex, gap);
    }

    if matches!(
        file,
        "crates/victory-gpu/src/fence.rs" | "crates/victory-hle/src/modules/xasync.rs"
    ) {
        let mut ex = Vec::new();
        if has("sync/xasync_and_d3d12x_fence") {
            ex.push("sync/xasync_and_d3d12x_fence".to_owned());
        }
        let gap = ex
            .is_empty()
            .then(|| "Windows-target XTaskQueue/fence COM paths are unsupported on this host".to_owned());
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/host/rtbench.rs" {
        let mut ex = Vec::new();
        if has("memory/gpu_guest_access_rtbench") {
            ex.push("memory/gpu_guest_access_rtbench".to_owned());
        }
        let gap = ex
            .is_empty()
            .then(|| "D3D12/DXC host GPU rtbench did not run on this host".to_owned());
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/host/node_test.rs" {
        let mut ex = Vec::new();
        if has("raytracing/gpu_hw_node_probe") {
            ex.push("raytracing/gpu_hw_node_probe".to_owned());
        }
        let gap = ex
            .is_empty()
            .then(|| "GPU node-probe did not run on this host".to_owned());
        return (ex, gap);
    }

    (
        Vec::new(),
        Some(format!(
            "no synthetic benchmark exercises `{file}` on this host/profile"
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{AdapterInfo, BenchmarkResult, EnvInfo, PROTOCOL_VERSION};
    use std::collections::BTreeMap;

    #[test]
    fn detects_opt_in_pr_flags_from_diff() {
        let diff = r#"
+++ b/crates/victory-shader/src/emit/mod.rs
+pub fn cluster_guest_loads() -> bool {
+    *ON.get_or_init(|| crate::envs::var_os("VICTORY_CLUSTER_GUEST_LOADS").is_some_and(|v| v == "1"))
+}
+pub fn always_on_feature() -> bool {
+    crate::envs::var_os("VICTORY_ALWAYS_ON").is_none_or(|v| v != "0")
+}
"#;
        let flags = parse_opt_in_flags_from_diff(diff);
        assert_eq!(flags.len(), 1);
        assert_eq!(flags[0].name, "VICTORY_CLUSTER_GUEST_LOADS");
        assert_eq!(flags[0].value, "1");
    }

    #[test]
    fn coverage_distinguishes_partial_and_missing() {
        let dummy_report = |names: &[&str]| RunReport {
            protocol_version: PROTOCOL_VERSION,
            adapter: AdapterInfo {
                name: "xmem".into(),
                fork: "VIctory-xmem".into(),
                protocol_version: PROTOCOL_VERSION,
                capabilities: vec![],
            },
            environment: EnvInfo {
                os: "linux".into(),
                arch: "x86_64".into(),
                cpu_model: "test".into(),
                cpu_cores: 4,
                total_ram_bytes: None,
                gpu_available: false,
                gpu_backend: "none".into(),
                gpu_device: "none".into(),
                gpu_vendor: "none".into(),
                driver_info: "none".into(),
                rustc_version: "rustc".into(),
                build_profile: "release".into(),
                feature_flags: vec![],
                git_commit: "abc".into(),
                git_branch: "main".into(),
                git_dirty: false,
                cpu_only_flag: true,
            },
            profile: "quick".into(),
            seed: 1,
            timestamp_utc: "unix-0".into(),
            benchmarks: names
                .iter()
                .map(|n| BenchmarkResult {
                    suite: "shaders".into(),
                    name: (*n).into(),
                    workload_version: 1,
                    seed: 1,
                    is_gpu: false,
                    status: BenchStatus::Passed,
                    reason: None,
                    correctness_ok: true,
                    correctness_digest: "ok".into(),
                    init_ms: 0.0,
                    compile_ms: 0.0,
                    warmup_iters: 1,
                    measured_iters: 3,
                    samples_ms: vec![1.0, 1.0, 1.0],
                    frame_metrics: None,
                    micro_metrics: None,
                    frame_samples: vec![],
                    extra: BTreeMap::new(),
                })
                .collect(),
        };

        let rep = dummy_report(&["shaders/translate_corpus", "shaders/guest_load_clusters"]);
        let partial = analyze_coverage(
            &[
                "crates/victory-shader/src/emit/lower.rs".into(),
                "crates/victory-gpu/src/shader_cache.rs".into(),
                "docs/SETTINGS.md".into(),
            ],
            None,
            &rep,
        );
        assert_eq!(partial.status, CoverageStatus::Partial);
        assert_eq!(partial.code_files_total, 2);
        assert_eq!(partial.code_files_covered, 1);

        let missing = analyze_coverage(
            &["crates/victory-gpu/src/um/residency.rs".into()],
            None,
            &rep,
        );
        assert_eq!(missing.status, CoverageStatus::Missing);
        assert_eq!(missing.code_files_covered, 0);
    }
}
