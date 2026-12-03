use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::json::{self, JsonValue};
use crate::protocol::{
    ActivationSummary, BenchStatus, CoverageReport, CoverageStatus, DetectedFlag, FileCoverage,
    PrSummary, RunReport,
};

pub fn resolve_pr(
    repo_root: &Path,
    pr_number: u64,
    pr_repo: &str,
    offline: bool,
) -> Result<PrSummary> {
    let (owner, name) = github_repo(pr_repo).context("expected a GitHub owner/repository")?;
    let repo = format!("{owner}/{name}").to_ascii_lowercase();
    let cache = repo_root
        .join("target/bench-prs")
        .join(&repo)
        .join(format!("{pr_number}.json"));
    let endpoint = format!("repos/{pr_repo}/pulls/{pr_number}");
    let metadata = if offline {
        std::fs::read_to_string(&cache).with_context(|| {
            format!("no verified metadata for {pr_repo} #{pr_number}; resolve once online first")
        })?
    } else {
        fetch_metadata(repo_root, &endpoint)?
    };
    let value = json::parse(&metadata)?;
    let obj = value
        .as_obj()
        .context("invalid GitHub pull request metadata")?;
    if obj.get("number").and_then(JsonValue::as_u64) != Some(pr_number) {
        bail!("GitHub metadata did not identify PR #{pr_number}");
    }
    let base = obj
        .get("base")
        .and_then(JsonValue::as_obj)
        .context("missing GitHub base")?;
    let head = obj
        .get("head")
        .and_then(JsonValue::as_obj)
        .context("missing GitHub head")?;
    let actual_repo = base
        .get("repo")
        .and_then(JsonValue::as_obj)
        .and_then(|r| r.get("full_name"))
        .and_then(JsonValue::as_str);
    if !actual_repo.is_some_and(|s| s.eq_ignore_ascii_case(&repo)) {
        bail!("GitHub metadata did not identify {pr_repo} as the base repository");
    }
    let base_branch = base
        .get("ref")
        .and_then(JsonValue::as_str)
        .context("missing GitHub base branch")?;
    let head_branch = head
        .get("ref")
        .and_then(JsonValue::as_str)
        .context("missing GitHub head branch")?;
    let oid = |r: &std::collections::BTreeMap<String, JsonValue>| {
        r.get("sha")
            .and_then(JsonValue::as_str)
            .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned)
            .context("missing or invalid GitHub commit SHA")
    };
    let base_oid = oid(base)?;
    let head_sha = oid(head)?;
    let head_ref = format!("refs/benchmark/pr/{repo}/{pr_number}/head");
    let base_ref = format!("refs/benchmark/pr/{repo}/{pr_number}/base");

    if !offline {
        let remotes = git_output(repo_root, &["remote", "-v"])?;
        let url = format!("https://github.com/{pr_repo}.git");
        let remote = matching_remote(&remotes, &repo).unwrap_or(&url);
        let fetch = [
            "fetch",
            "--atomic",
            "--no-tags",
            "--no-write-fetch-head",
            "--",
            remote,
        ];
        let fetch_refs = |base: &str, head: &str| {
            git_output(repo_root, &[fetch.as_slice(), &[base, head]].concat())
        };
        let fetched = fetch_refs(
            &format!("+refs/heads/{base_branch}:{base_ref}"),
            &format!("+refs/pull/{pr_number}/head:{head_ref}"),
        );
        let matches =
            |reference, sha: &str| rev_sha(repo_root, reference).is_ok_and(|oid| oid == sha);
        if fetched.is_err() || !matches(&head_ref, &head_sha) || !matches(&base_ref, &base_oid) {
            // Closed PR metadata can identify the historical target tip.
            // Fetch its exact objects from the same remote in that case.
            fetch_refs(
                &format!("+{base_oid}:{base_ref}"),
                &format!("+{head_sha}:{head_ref}"),
            )
            .context("could not fetch the exact commits identified by GitHub")?;
        }
        if !matches(&head_ref, &head_sha) || !matches(&base_ref, &base_oid) {
            bail!("fetched revisions do not match exact GitHub metadata");
        }
    }
    for sha in [&base_oid, &head_sha] {
        if rev_sha(repo_root, sha)? != *sha {
            bail!("verified PR commit {sha} is missing from this repository");
        }
    }
    let base_sha = merge_base(repo_root, &base_oid, &head_sha)?;
    let changed_files = diff_files(repo_root, &base_sha, &head_sha)?;
    let auto_flags = detect_pr_flags(repo_root, &base_sha, &head_sha)?;
    if !offline {
        use std::io::Write;
        let dir = cache.parent().context("invalid PR cache path")?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(metadata.as_bytes())?;
        file.persist(cache)?;
    }

    Ok(PrSummary {
        number: pr_number,
        repo: pr_repo.to_owned(),
        title: obj
            .get("title")
            .and_then(JsonValue::as_str)
            .unwrap_or("Pull request")
            .to_owned(),
        url: format!("https://github.com/{pr_repo}/pull/{pr_number}"),
        base_ref: base_branch.to_owned(),
        base_sha,
        head_ref: head_branch.to_owned(),
        head_sha,
        changed_files,
        auto_flags,
        offline_cached: offline,
    })
}

fn github_repo(repo: &str) -> Option<(&str, &str)> {
    let (owner, name) = repo.split_once('/')?;
    let valid = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    (valid(owner) && valid(name)).then_some((owner, name))
}

fn matching_remote<'a>(remotes: &'a str, repo: &str) -> Option<&'a str> {
    remotes.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let name = fields.next()?;
        let url = fields.next()?;
        if fields.next()? != "(fetch)" {
            return None;
        }
        let path = [
            "https://github.com/",
            "ssh://git@github.com/",
            "git@github.com:",
        ]
        .into_iter()
        .find_map(|prefix| url.strip_prefix(prefix))?;
        let path = path.trim_end_matches('/').trim_end_matches(".git");
        path.eq_ignore_ascii_case(repo).then_some(name)
    })
}

fn fetch_metadata(repo_root: &Path, endpoint: &str) -> Result<String> {
    if let Ok(out) = Command::new("gh")
        .args(["api", endpoint])
        .current_dir(repo_root)
        .output()
        && out.status.success()
    {
        return String::from_utf8(out.stdout).context("GitHub metadata was not UTF-8");
    }
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "20",
            &format!("https://api.github.com/{endpoint}"),
        ])
        .current_dir(repo_root)
        .output()
        .context("reading GitHub PR metadata using gh or curl")?;
    if !out.status.success() {
        bail!(
            "could not read GitHub PR metadata: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    String::from_utf8(out.stdout).context("GitHub metadata was not UTF-8")
}

fn git_output(repo_root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .with_context(|| format!("running git {}", args[0]))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn rev_sha(repo_root: &Path, rev: &str) -> Result<String> {
    git_output(
        repo_root,
        &["rev-parse", "--verify", &format!("{rev}^{{commit}}")],
    )
}

fn merge_base(repo_root: &Path, base: &str, head: &str) -> Result<String> {
    git_output(repo_root, &["merge-base", base, head])
        .context("PR revisions have no accessible common ancestor; fetch the full history")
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

/// Infer only recognizable activation expressions. An explicit candidate override
/// always wins, and benchmark coverage still requires independent execution evidence.
pub fn parse_opt_in_flags_from_diff(diff: &str) -> Vec<DetectedFlag> {
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    let mut file = "";
    let mut hunk = Vec::new();
    let mut doc_opt_in = BTreeSet::new();
    let mut hunks = Vec::new();

    for line in diff.lines().chain(std::iter::once("@@")) {
        if line.starts_with("@@") || line.starts_with("+++ ") || line.starts_with("diff --git ") {
            if !hunk.is_empty() {
                hunks.push((file, std::mem::take(&mut hunk)));
            }
            if let Some(path) = line.strip_prefix("+++ ") {
                file = path.strip_prefix("b/").unwrap_or("");
            }
            continue;
        }
        let Some((kind, content)) = line.split_at_checked(1) else {
            continue;
        };
        if file.ends_with(".md")
            && kind == "+"
            && (content.contains("| `0` |") || content.to_ascii_lowercase().contains("opt-in"))
        {
            doc_opt_in.extend(extract_victory_names(content));
        } else if file.ends_with(".rs")
            && !file.starts_with("xtask/")
            && matches!(kind, " " | "+")
            && !content.trim_start().starts_with("//")
        {
            hunk.push((kind == "+", content));
        }
    }

    for (file, lines) in hunks {
        for (index, &(_, line)) in lines.iter().enumerate() {
            let names = extract_victory_names(line);
            let [name] = names.as_slice() else { continue };
            let mut expr = String::new();
            let mut changed = false;
            for &(added, part) in lines[index..].iter().take(6) {
                if !expr.is_empty()
                    && (["fn ", "pub ", "let ", "}"]
                        .iter()
                        .any(|prefix| part.trim_start().starts_with(prefix))
                        || !extract_victory_names(part).is_empty())
                {
                    break;
                }
                expr.push_str(part.trim());
                changed |= added;
                if part.contains(';') {
                    break;
                }
            }
            if !changed || expr.contains("!= \"0\"") || expr.contains("is_none_or") {
                continue;
            }
            let value = if expr.contains("switch::on(")
                || expr.contains("== \"1\"")
                || expr.contains("Ok(\"1\")")
                || doc_opt_in.contains(name)
            {
                "1"
            } else if expr.contains("Ok(\"shadow\")") || expr.contains("== \"shadow\"") {
                "shadow"
            } else {
                continue;
            };
            if seen.insert(name.clone()) {
                found.push(DetectedFlag {
                    name: name.clone(),
                    value: value.to_owned(),
                    source_file: file.to_owned(),
                    reason: "changed opt-in expression detected in PR diff".to_owned(),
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

fn measure_activation(
    baseline: Option<&RunReport>,
    candidate: &RunReport,
) -> Option<ActivationSummary> {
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
                metric_deltas.push(format!(
                    "{}: rejected_digest CHANGED ({br} -> {cr})",
                    cand_r.name
                ));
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
    } else if code_files_verified == code_files_total
        && activation.as_ref().is_some_and(|a| a.verified)
    {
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
        let gap = if file.contains("emit/lower.rs")
            || file.contains("emit/bitcode")
            || file.contains("emit/mod.rs")
        {
            (!has("shaders/gpu_execute"))
                .then(|| "DXIL translation is exercised on CPU; GPU execution of lowered DXIL was skipped/unsupported".to_owned())
        } else {
            None
        };
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/um/residency_policy.rs" {
        let ex: Vec<_> = ["residency/migration_planning"]
            .into_iter()
            .filter(|name| has(name))
            .map(str::to_owned)
            .collect();
        let gap = ex.is_empty().then(|| {
            "portable residency planning was unavailable on at least one revision".to_owned()
        });
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/texture_policy.rs" {
        let ex: Vec<_> = [
            "textures/bake_candidate_policy",
            "residency/prefetch_admission_policy",
        ]
        .into_iter()
        .filter(|name| has(name))
        .map(str::to_owned)
        .collect();
        let gap = (ex.len() != 2).then(|| {
            "portable production policies were unavailable on at least one revision".to_owned()
        });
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
        let gap = ex.is_empty().then(|| {
            "Windows-target XTaskQueue/fence COM paths are unsupported on this host".to_owned()
        });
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
            harness_hash: env!("BENCH_HARNESS_HASH").to_owned(),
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
                    run_medians_ms: Vec::new(),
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

#[cfg(test)]
mod revision_tests {
    use super::*;

    #[test]
    fn only_uses_the_named_github_fetch_remote() {
        let remotes = "fork https://github.com/alice/repo.git (fetch)\n\
                       upstream git@github.com:Owner/Repo.git (fetch)\n\
                       evil https://github.com/owner/repo.git (push)";
        assert_eq!(matching_remote(remotes, "owner/repo"), Some("upstream"));
        assert_eq!(matching_remote(remotes, "owner/other"), None);
        assert!(github_repo("../repo").is_none());
    }

    #[test]
    fn detects_changed_default_and_shadow_without_enabling_default_on() {
        let diff = r#"
+++ b/crates/victory-gpu/src/switch.rs
@@
     match std::env::var("VICTORY_PROBE").as_deref() {
-        Ok("0") => false,
-        _ => true,
+        Ok("shadow") => true,
+        _ => false,
     }
@@
+    let active = switch::on("VICTORY_FLAG");
+    let default_on = std::env::var("VICTORY_DEFAULT").ok().is_none_or(|v| v != "0");
"#;
        let values: Vec<_> = parse_opt_in_flags_from_diff(diff)
            .into_iter()
            .map(|flag| (flag.name, flag.value))
            .collect();
        assert_eq!(
            values,
            [
                ("VICTORY_PROBE".into(), "shadow".into()),
                ("VICTORY_FLAG".into(), "1".into())
            ]
        );
    }
}
