use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::json::{self, JsonValue};
use crate::protocol::{
    ActivationSummary, BenchStatus, CoverageReport, CoverageStatus, DetectedFlag, FileCoverage,
    PrSummary, RunReport, SuiteId,
};

pub fn resolve_pr(
    repo_root: &Path,
    pr_number: u64,
    pr_repo: &str,
    offline: bool,
) -> Result<PrSummary> {
    resolve_pr_with_base(repo_root, pr_number, pr_repo, offline, None)
}

pub fn resolve_pr_with_base(
    repo_root: &Path,
    pr_number: u64,
    pr_repo: &str,
    offline: bool,
    base_override: Option<&str>,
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
    let base_sha = if let Some(sha) = base_override {
        pinned_base(repo_root, sha, &head_sha)?
    } else {
        merge_base(repo_root, &base_oid, &head_sha)?
    };
    let changed_files = diff_files(repo_root, &base_sha, &head_sha)?;
    let changed_functions =
        changed_rust_functions(repo_root, &base_sha, &head_sha, &changed_files)?;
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
        base_ref: base_override.map_or_else(
            || base_branch.to_owned(),
            |_| format!("explicit ancestor {base_sha}"),
        ),
        base_sha,
        head_ref: head_branch.to_owned(),
        head_sha,
        changed_files,
        changed_functions,
        auto_flags,
        offline_cached: offline,
    })
}

const OUTSIDE_FUNCTION: &str = "<outside a uniquely identifiable function>";

fn changed_rust_functions(
    repo: &Path,
    base: &str,
    head: &str,
    files: &[String],
) -> Result<BTreeMap<String, Vec<String>>> {
    let mut result = BTreeMap::new();
    for file in files
        .iter()
        .filter(|file| file.ends_with(".rs") && !is_non_runtime_file(file))
    {
        let diff = git_output(
            repo,
            &[
                "diff",
                "--no-ext-diff",
                "--no-renames",
                "-U0",
                base,
                head,
                "--",
                file,
            ],
        )?;
        let spans: Vec<_> = diff.lines().filter_map(hunk_ranges).collect();
        let mut changed = BTreeSet::new();
        for (index, revision) in [base, head].into_iter().enumerate() {
            let lines = spans.iter().flat_map(|span| span[index].clone());
            let source = Command::new("git")
                .args(["show", &format!("{revision}:{file}")])
                .current_dir(repo)
                .output()
                .ok()
                .filter(|output| output.status.success())
                .and_then(|output| String::from_utf8(output.stdout).ok());
            if let Some(source) = source {
                changed.extend(functions_on_lines(&source, lines));
            } else if lines.count() != 0 {
                changed.insert(OUTSIDE_FUNCTION.to_owned());
            }
        }
        if changed.is_empty() {
            changed.insert(OUTSIDE_FUNCTION.to_owned());
        }
        result.insert(file.clone(), changed.into_iter().collect());
    }
    Ok(result)
}

fn hunk_ranges(line: &str) -> Option<[std::ops::Range<usize>; 2]> {
    let mut header = line.strip_prefix("@@ -")?.split_whitespace();
    let range = |field: &str| {
        let (start, count) = field.split_once(',').unwrap_or((field, "1"));
        let start = start.parse::<usize>().ok()?;
        Some(start..start.checked_add(count.parse().ok()?)?)
    };
    Some([
        range(header.next()?)?,
        range(header.next()?.strip_prefix('+')?)?,
    ])
}

fn functions_on_lines(source: &str, changed: impl Iterator<Item = usize>) -> BTreeSet<String> {
    let lines: Vec<_> = source.lines().collect();
    let mut spans = Vec::new();
    let mut counts = BTreeMap::new();
    for (start, line) in lines.iter().enumerate() {
        let text = line.trim_start();
        let Some((prefix, signature)) = text.split_once("fn ") else {
            continue;
        };
        if !prefix.split_whitespace().all(|word| {
            word == "pub"
                || word.starts_with("pub(")
                || matches!(
                    word,
                    "async" | "const" | "unsafe" | "extern" | "\"C\"" | "\"system\""
                )
        }) {
            continue;
        }
        let name = signature.split(['(', '<']).next().unwrap_or("").trim_end();
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || text.ends_with(';')
        {
            continue;
        }
        let indent = line.len() - text.len();
        let end = if text.contains('{') && text.ends_with('}') {
            Some(start)
        } else {
            lines
                .iter()
                .enumerate()
                .skip(start + 1)
                .find_map(|(i, line)| {
                    (line.trim_end().len() == indent + 1 && line.trim() == "}").then_some(i)
                })
        };
        if let Some(end) = end {
            spans.push((start + 1, end + 1, name));
            *counts.entry(name).or_insert(0_u32) += 1;
        }
    }
    changed
        .map(|line| {
            spans
                .iter()
                .rev()
                .find(|&&(start, end, _)| (start..=end).contains(&line))
                .filter(|&&(_, _, name)| counts[name] == 1)
                .map_or(OUTSIDE_FUNCTION, |&(_, _, name)| name)
                .to_owned()
        })
        .collect()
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

fn pinned_base(repo_root: &Path, sha: &str, head: &str) -> Result<String> {
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("--base-commit requires a full 40-character commit SHA");
    }
    let resolved = rev_sha(repo_root, sha)?;
    if !resolved.eq_ignore_ascii_case(sha)
        || resolved == head
        || merge_base(repo_root, &resolved, head)? != resolved
    {
        bail!("--base-commit must be a strict ancestor of the verified PR head");
    }
    Ok(resolved)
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
        if cand_r.status != BenchStatus::Passed || !cand_r.correctness_ok {
            continue;
        }
        let el = parse_u64_extra(&cand_r.extra, "eligible_cases").unwrap_or(0);
        let rej = parse_u64_extra(&cand_r.extra, "rejected_cases").unwrap_or(0);
        if el == 0 || rej == 0 {
            continue;
        }

        let Some(base_r) = base_map.get(cand_r.name.as_str()) else {
            continue;
        };
        if base_r.status != BenchStatus::Passed
            || !base_r.correctness_ok
            || base_r.workload_version != cand_r.workload_version
            || base_r.seed != cand_r.seed
            || parse_u64_extra(&base_r.extra, "eligible_cases") != Some(el)
            || parse_u64_extra(&base_r.extra, "rejected_cases") != Some(rej)
        {
            continue;
        }
        eligible_total += el;
        rejected_total += rej;
        let rejects_match = if let (Some(br), Some(cr)) = (
            base_r.extra.get("rejected_digest"),
            cand_r.extra.get("rejected_digest"),
        ) {
            let ok = !br.is_empty() && br == cr;
            if !ok {
                metric_deltas.push(format!(
                    "{}: rejected_digest CHANGED ({br} -> {cr})",
                    cand_r.name
                ));
            }
            ok
        } else {
            false
        };
        rejected_unchanged = Some(rejected_unchanged.unwrap_or(true) && rejects_match);

        for (key, label) in [
            ("handle_from_heap_total", "heap_handles"),
            ("handle_from_heap_uniform", "uniform_handles"),
            ("handle_from_heap_nonuniform", "nonuniform_handles"),
            ("directory_loads", "dir_loads"),
            ("guest_raw_buffer_loads", "guest_raw_loads"),
            ("dxil_instructions", "dxil_insts"),
            ("dxil_bytes", "dxil_bytes"),
            ("affected_scores", "affected_scores"),
            ("shadow_diffs", "shadow_diffs"),
            ("controller_adjustments", "budget_adjustments"),
            ("cache_hits", "front_cache_hits"),
            ("list_scans", "front_list_scans"),
            ("zero_due_visits", "zero_due_visits"),
            ("false_backlog_avoided", "false_backlog_avoided"),
            ("slots_inspected", "slots_inspected"),
            ("fresh_burst_within_2_frames", "fresh_burst_in_2"),
            ("skipped_pass_fresh_delay", "skipped_fresh_delay"),
            ("oldest_backlog_drained", "backlog_drained"),
            ("index_mutations", "index_mutations"),
            ("disjoint_blocks", "disjoint_blocks"),
            ("tree_lookups", "tree_lookups"),
            ("sorts_executed", "sorts_executed"),
            ("sorts_skipped", "sorts_skipped"),
        ] {
            if let (Some(bv), Some(cv)) = (
                parse_u64_extra(&base_r.extra, key),
                parse_u64_extra(&cand_r.extra, key),
            ) && bv != cv
            {
                let diff = i128::from(cv) - i128::from(bv);
                metric_deltas.push(format!("{}: {label} {bv} -> {cv} ({diff:+})", cand_r.name));
            }
        }
        let less = |key| {
            parse_u64_extra(&cand_r.extra, key)
                .zip(parse_u64_extra(&base_r.extra, key))
                .is_some_and(|(cand, base)| cand < base)
        };
        let more = |key| {
            parse_u64_extra(&cand_r.extra, key)
                .zip(parse_u64_extra(&base_r.extra, key))
                .is_some_and(|(cand, base)| cand > base)
        };
        let signature = match cand_r.name.as_str() {
            "shaders/guest_load_clusters" | "shaders/guest_load_clusters_extended" => {
                less("directory_loads") && less("guest_raw_buffer_loads")
            }
            "shaders/uniform_guest_loads" => {
                more("handle_from_heap_uniform") && less("handle_from_heap_nonuniform")
            }
            "shaders/uniform_smem_and_wide_loads" => {
                (more("handle_from_heap_uniform") && less("handle_from_heap_nonuniform"))
                    || (less("directory_loads") && less("handle_from_heap_total"))
            }
            "residency/promotion_ranking" => {
                base_r
                    .extra
                    .get("ranking_enabled")
                    .is_some_and(|value| value == "false")
                    && cand_r
                        .extra
                        .get("ranking_enabled")
                        .is_some_and(|value| value == "true")
                    && more("affected_scores")
            }
            "residency/promotion_ranking_shadow" => {
                base_r
                    .extra
                    .get("ranking_mode")
                    .is_some_and(|value| value == "off")
                    && cand_r
                        .extra
                        .get("ranking_mode")
                        .is_some_and(|value| value == "on" || value == "shadow")
                    && (more("affected_scores") || more("shadow_diffs"))
            }
            "residency/vram_pressure_budget" => {
                base_r
                    .extra
                    .get("pressure_budget_enabled")
                    .is_some_and(|value| value == "false")
                    && cand_r
                        .extra
                        .get("pressure_budget_enabled")
                        .is_some_and(|value| value == "true")
                    && more("controller_adjustments")
            }
            "memory/submission_front_plan" => {
                base_r
                    .extra
                    .get("front_cache_enabled")
                    .is_some_and(|value| value == "false")
                    && cand_r
                        .extra
                        .get("front_cache_enabled")
                        .is_some_and(|value| value == "true")
                    && (more("cache_hits") || less("list_scans"))
            }
            "textures/stream_queue_policy" | "textures/stream_queue_lifecycle" => {
                let budget_act = base_r
                    .extra
                    .get("budgeted")
                    .is_some_and(|value| value == "false")
                    && cand_r
                        .extra
                        .get("budgeted")
                        .is_some_and(|value| value == "true")
                    && (more("spent_budget_passes") || less("slots_inspected"));
                let cursor_act = cand_r
                    .extra
                    .get("indexed_due_cursor")
                    .is_some_and(|value| value == "true")
                    && (less("zero_due_visits")
                        || more("false_backlog_avoided")
                        || more("fresh_burst_within_2_frames")
                        || less("skipped_pass_fresh_delay")
                        || less("slots_inspected"));
                budget_act || cursor_act
            }
            "sync/write_watch_asking_ranges" => {
                let added = base_r
                    .extra
                    .get("has_asking_ranges")
                    .is_some_and(|value| value == "false")
                    && cand_r
                        .extra
                        .get("has_asking_ranges")
                        .is_some_and(|value| value == "true");
                let scoped = base_r
                    .extra
                    .get("scoped_ahead_enabled")
                    .is_some_and(|value| value == "false")
                    && cand_r
                        .extra
                        .get("scoped_ahead_enabled")
                        .is_some_and(|value| value == "true")
                    && less("disjoint_blocks");
                added || scoped
            }
            "sync/write_watch_clean_ranges" | "sync/write_watch_mixed_ranges" => {
                base_r.extra.get("implementation").is_some_and(|s| s == "count_set_bits")
                    && cand_r.extra.get("implementation").is_some_and(|s| s == "check_bitmap_words")
            }
            "mapping/radv_shown_cursor_model" => less("tree_lookups"),
            "mapping/radv_dirty_range_sort_model" => more("sorts_skipped") && less("sorts_executed"),
            _ => false,
        };
        if rejects_match && signature {
            activated_benchmarks.push(cand_r.name.clone());
        }
    }

    if eligible_total == 0 && rejected_total == 0 && metric_deltas.is_empty() {
        return None;
    }

    let verified = !activated_benchmarks.is_empty() && rejected_unchanged == Some(true);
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
    changed_functions: &BTreeMap<String, Vec<String>>,
    baseline: Option<&RunReport>,
    candidate: &RunReport,
) -> CoverageReport {
    let base_map: BTreeMap<_, _> = baseline
        .into_iter()
        .flat_map(|report| &report.benchmarks)
        .map(|bench| (bench.name.as_str(), bench))
        .collect();
    let pairs: Vec<_> = candidate
        .benchmarks
        .iter()
        .filter_map(|cand| {
            let base = *base_map.get(cand.name.as_str())?;
            (base.status == BenchStatus::Passed
                && cand.status == BenchStatus::Passed
                && base.correctness_ok
                && cand.correctness_ok
                && base.workload_version == cand.workload_version
                && base.seed == cand.seed
                && base.measured_iters > 0
                && base.measured_iters == cand.measured_iters)
                .then_some((base, cand))
        })
        .collect();
    let passed: BTreeSet<_> = pairs.iter().map(|(_, cand)| cand.name.as_str()).collect();
    let activation = measure_activation(baseline, candidate);

    let mut files = Vec::new();
    let mut doc_files_ignored = 0usize;
    let mut code_files_total = 0usize;
    let mut code_files_covered = 0usize;
    let mut code_files_verified = 0usize;
    let mut partial_functions = false;

    for file in changed_files {
        if is_non_runtime_file(file) {
            doc_files_ignored += 1;
            continue;
        }
        code_files_total += 1;
        let (mut exercised_by, mut gap) = classify_file_coverage(file, &passed);
        let functions = changed_functions.get(file).cloned().unwrap_or_default();
        let mut verified_functions = Vec::new();
        for function in functions
            .iter()
            .filter(|name| name.as_str() != OUTSIDE_FUNCTION)
        {
            let qualified = format!("{file}::{function}");
            for &(base, cand) in &pairs {
                let exercised = |result: &crate::protocol::BenchmarkResult| {
                    result
                        .extra
                        .get("production_functions")
                        .is_some_and(|names| names.split(',').any(|name| name == qualified))
                };
                if exercised(cand)
                    && (exercised(base) || matched_variant(file, function, base, cand))
                {
                    if !exercised_by.contains(&cand.name) {
                        exercised_by.push(cand.name.clone());
                    }
                    if !verified_functions.contains(function) {
                        verified_functions.push(function.clone());
                    }
                }
            }
        }
        let covered = !exercised_by.is_empty();
        let cpu_patch_model_only = exercised_by.iter().any(|name| {
            pairs.iter().any(|(_, cand)| {
                cand.name == *name
                    && cand
                        .extra
                        .get("coverage_scope")
                        .is_some_and(|scope| scope == "cpu_patch_model_only")
            })
        });
        let all_verified = !functions.is_empty() && functions == verified_functions;
        let verification = if !covered {
            "uncovered".to_owned()
        } else if cpu_patch_model_only {
            partial_functions = true;
            gap.get_or_insert_with(|| {
                "CPU patch model only; Linux AMDGPU/RADV hardware execution was not run".to_owned()
            });
            "partial".to_owned()
        } else if all_verified {
            code_files_verified += 1;
            "verified".to_owned()
        } else if !verified_functions.is_empty() {
            partial_functions = true;
            gap = Some("only a subset of changed functions executed on both sides".to_owned());
            "partial".to_owned()
        } else {
            "inferred".to_owned()
        };
        if all_verified && !cpu_patch_model_only {
            gap = None;
        }
        if covered {
            code_files_covered += 1;
        }
        files.push(FileCoverage {
            file: file.clone(),
            covered,
            verification,
            exercised_by,
            changed_functions: functions,
            verified_functions,
            gap_reason: gap,
        });
    }

    let status = if code_files_total == 0 {
        CoverageStatus::DocumentationOnly
    } else if code_files_covered == 0 {
        CoverageStatus::Missing
    } else if code_files_covered < code_files_total
        || partial_functions
        || (code_files_verified > 0 && code_files_verified < code_files_total)
    {
        CoverageStatus::Partial
    } else if code_files_verified == code_files_total {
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
            "All changed functions in {code_files_total} runtime file(s) executed on both sides ({doc_files_ignored} doc/tooling file(s) ignored).{act_note}"
        ),
        CoverageStatus::Inferred => format!(
            "{code_files_covered}/{code_files_total} changed code file(s) mapped to passing CPU benchmarks (inferred; {doc_files_ignored} doc/tooling file(s) ignored).{act_note}"
        ),
        CoverageStatus::Partial => format!(
            "{code_files_covered}/{code_files_total} changed runtime file(s) have matched workload evidence ({code_files_verified} with all changed functions verified). Other functions or runtime paths remain uncovered.{act_note}"
        ),
        CoverageStatus::Missing => format!(
            "MISSING COVERAGE: 0/{code_files_total} changed code file(s) are exercised by passing benchmarks on this host/profile. Do not interpret unrelated passing CPU suites as neutral PR performance."
        ),
        CoverageStatus::DocumentationOnly => {
            format!("No changed runtime code ({doc_files_ignored} documentation/tooling files).")
        }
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

fn matched_variant(
    file: &str,
    function: &str,
    base: &crate::protocol::BenchmarkResult,
    cand: &crate::protocol::BenchmarkResult,
) -> bool {
    const DRAW: &str = "crates/victory-gpu/src/draw.rs";
    const DESCRIPTORS: &str = "crates/victory-gpu/src/descriptor/host.rs";
    const STREAM_POLICY: &str = "crates/victory-gpu/src/descriptor/stream_policy.rs";
    const RESIDENCY: &str = "crates/victory-gpu/src/um/residency.rs";
    const RESIDENCY_RANKING: &str = "crates/victory-gpu/src/um/residency_ranking.rs";
    const RESIDENCY_SHADOW: &str = "crates/victory-gpu/src/um/residency/shadow.rs";
    const PRESSURE_BUDGET: &str = "crates/victory-gpu/src/um/pressure_budget.rs";
    const FRONT_PLAN: &str = "crates/victory-gpu/src/host/front_plan.rs";
    const ASKING_RANGES: &str = "crates/victory-gpu/src/watch/asking_ranges.rs";
    const TEXTURE: &str = "crates/victory-gpu/src/texture.rs";
    let (active, prior, confirmed) = match (base.name.as_str(), file, function) {
        ("descriptors/copy_span_index", DRAW, "replace" | "ordered" | "remember_buffer_range") => (
            "indexed",
            "crates/victory-gpu/src/draw.rs::ranges",
            base.correctness_digest == cand.correctness_digest,
        ),
        ("residency/promotion_ranking", RESIDENCY, "promotion_weight") => (
            "ranking_enabled",
            "crates/victory-gpu/src/um/residency.rs::runs",
            parse_u64_extra(&cand.extra, "affected_scores").is_some_and(|count| count > 0)
                && base
                    .extra
                    .get("rejected_digest")
                    .is_some_and(|value| Some(value) == cand.extra.get("rejected_digest")),
        ),
        (
            "residency/promotion_ranking_shadow",
            RESIDENCY_RANKING | RESIDENCY_SHADOW,
            "select_runs" | "select_ranked_runs" | "diff_run_counts" | "runs_contain_page" | "observe",
        ) => (
            "has_residency_ranking",
            "crates/victory-gpu/src/um/residency.rs::runs",
            base.correctness_digest == cand.correctness_digest,
        ),
        (
            "residency/vram_pressure_budget",
            PRESSURE_BUDGET,
            "update" | "effective_free",
        ) => (
            "pressure_budget_enabled",
            "crates/victory-gpu/src/um/residency.rs::room_baseline",
            parse_u64_extra(&cand.extra, "controller_adjustments").is_some_and(|c| c > 0),
        ),
        (
            "memory/submission_front_plan",
            FRONT_PLAN,
            "build_list_front" | "join_list_fronts" | "resolve_fronts",
        ) => (
            "front_cache_enabled",
            "crates/victory-gpu/src/host.rs::direct_front_scan",
            parse_u64_extra(&cand.extra, "cache_hits").is_some_and(|c| c > 0)
                && base.correctness_digest == cand.correctness_digest,
        ),
        (
            "textures/gpu_written_staging_policy",
            TEXTURE,
            "needs_refresh" | "before_upload" | "all_parts_spared",
        ) => (
            "staging_precheck",
            "crates/victory-gpu/src/texture.rs::submitted_of",
            parse_u64_extra(&cand.extra, "refreshes_avoided").is_some_and(|count| count > 0),
        ),
        ("textures/stream_queue_policy", DESCRIPTORS, "stream_next")
        | (
            "textures/stream_queue_policy",
            DRAW,
            "texture_stream_micros" | "texture_stream_spent",
        ) => (
            "budgeted",
            "crates/victory-gpu/src/descriptor/host.rs::scan",
            parse_u64_extra(&cand.extra, "spent_budget_passes").is_some_and(|count| count > 0),
        ),
        (
            "textures/stream_queue_policy",
            STREAM_POLICY,
            "next_due" | "sample_due" | "texture_stream_micros" | "texture_stream_spent",
        ) => (
            "indexed_due_cursor",
            "crates/victory-gpu/src/descriptor/host.rs::scan",
            parse_u64_extra(&cand.extra, "zero_due_visits")
                .zip(parse_u64_extra(&base.extra, "zero_due_visits"))
                .is_some_and(|(c, b)| c < b || c == 0),
        ),
        (
            "sync/write_watch_asking_ranges",
            ASKING_RANGES,
            "overlaps_range"
            | "insert_range"
            | "remove_range"
            | "normalize_batch"
            | "overlaps_batch"
            | "insert_batch"
            | "remove_batch"
            | "build_ahead_runs",
        ) => (
            "has_asking_ranges",
            "crates/victory-gpu/src/watch.rs::hold",
            base.correctness_digest == cand.correctness_digest,
        ),
        _ => return false,
    };
    confirmed
        && base.extra.get(active).is_some_and(|value| value == "false")
        && cand.extra.get(active).is_some_and(|value| value == "true")
        && base
            .extra
            .get("production_functions")
            .is_some_and(|paths| paths.split(',').any(|path| path == prior))
}

fn is_non_runtime_file(path: &str) -> bool {
    path.ends_with(".md")
        || path.starts_with("docs/")
        || path.starts_with(".github/")
        || path.starts_with("tools/benchmark-suite/")
        || matches!(path, "LICENSE" | ".gitignore" | ".gitattributes")
}

pub fn documentation_only(files: &[String]) -> bool {
    files.iter().all(|file| is_non_runtime_file(file))
}

pub fn select_suites(files: &[String], functions: &BTreeMap<String, Vec<String>>) -> Vec<SuiteId> {
    use SuiteId::*;
    let mut suites = BTreeSet::new();
    for path in files.iter().filter(|path| !is_non_runtime_file(path)) {
        let has = |needle| {
            functions
                .get(path)
                .is_some_and(|names| names.iter().any(|name| name.contains(needle)))
        };
        let add: &[SuiteId] = if path == "patches/mesa.patch" {
            &[Mapping]
        } else if path == "crates/victory-gpu/src/hwrt.rs"
            || path.starts_with("crates/victory-gpu/src/hwrt/")
        {
            &[Raytracing]
        } else if path.starts_with("crates/victory-shader/src/bvh") {
            &[Raytracing]
        } else if path.contains("victory-shader/") || path.ends_with("/shader_cache.rs") {
            &[Shaders]
        } else if path.contains("/um/residency")
            || path.ends_with("/residency.rs")
            || path.ends_with("/residency_ranking.rs")
            || path.ends_with("/pressure_budget.rs")
            || path.ends_with("/pull.rs")
        {
            &[Residency]
        } else if path.contains("/um/") || path.ends_with("/um.rs") {
            &[Mapping, Residency]
        } else if path.ends_with("/draw.rs") {
            if has("bake") || has("texture") || has("stream") {
                &[Textures]
            } else if has("range") || has("span") || has("heap_buffer") {
                &[Descriptors, Memory]
            } else {
                &[Descriptors, Textures]
            }
        } else if path.contains("victory-formats/src/texture")
            || path.contains("/texture")
            || path.ends_with("/stream_policy.rs")
            || (path.ends_with("/descriptor/host.rs")
                && (has("stream") || has("due") || has("scan")))
            || (path.ends_with("/host.rs") && (has("texture") || has("present_clock")))
        {
            &[Textures]
        } else if path.contains("/descriptor") || path.ends_with("/device.rs") {
            &[Descriptors]
        } else if path.contains("victory-pipeline/")
            || path.ends_with("/memory.rs")
            || path.ends_with("/front_plan.rs")
            || path.contains("/rtbench")
            || path.ends_with("/shadow.rs")
        {
            &[Memory]
        } else if path.ends_with("/host.rs") && (has("refresh") || has("front")) {
            &[Memory, Sync]
        } else if path.ends_with("/asking_ranges.rs")
            || path.ends_with("/watch.rs")
            || path.ends_with("/list.rs")
            || path.ends_with("/queue.rs")
            || path.ends_with("/fence.rs")
            || path.contains("xasync")
        {
            &[Sync]
        } else if path.contains("/node_test") {
            &[Raytracing]
        } else {
            &[]
        };
        suites.extend(add.iter().copied());
    }
    suites.into_iter().collect()
}

fn classify_file_coverage(file: &str, passed: &BTreeSet<&str>) -> (Vec<String>, Option<String>) {
    let has = |name: &str| passed.contains(name);

    if file == "crates/victory-gpu/src/hwrt/freed.rs"
        || file == "crates/victory-gpu/src/hwrt/remap.rs"
    {
        let prefix = if file.ends_with("/freed.rs") {
            "raytracing/rt_freed_"
        } else {
            "raytracing/rt_remap_"
        };
        let ex: Vec<_> = passed.iter().filter(|name| name.starts_with(prefix))
            .map(|name| (*name).to_owned()).collect();
        return (ex, Some("portable production-module fixtures only; live HWRT submission and GPU execution not established".to_owned()));
    }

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
            "shaders/guest_load_clusters_extended",
            "shaders/uniform_guest_loads",
            "shaders/uniform_smem_and_wide_loads",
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

    if file == "crates/victory-gpu/src/um/residency_ranking.rs" {
        let ex: Vec<_> = ["residency/promotion_ranking_shadow"]
            .into_iter()
            .filter(|name| has(name))
            .map(str::to_owned)
            .collect();
        let gap = ex.is_empty().then(|| {
            "residency_ranking module was unavailable on at least one revision".to_owned()
        });
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/um/residency/shadow.rs" {
        let ex: Vec<_> = ["residency/promotion_ranking_shadow"]
            .into_iter()
            .filter(|name| has(name))
            .map(str::to_owned)
            .collect();
        let gap = Some(
            "shadow cohort tracking is exercised on synthetic waves; live D3D12/RADV eviction timing not run on this host"
                .to_owned(),
        );
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/um/pressure_budget.rs" {
        let ex: Vec<_> = ["residency/vram_pressure_budget"]
            .into_iter()
            .filter(|name| has(name))
            .map(str::to_owned)
            .collect();
        let gap = ex.is_empty().then(|| {
            "pressure_budget module was unavailable on at least one revision".to_owned()
        });
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/host/front_plan.rs" {
        let ex: Vec<_> = ["memory/submission_front_plan"]
            .into_iter()
            .filter(|name| has(name))
            .map(str::to_owned)
            .collect();
        let gap = ex.is_empty().then(|| {
            "front_plan module was unavailable on at least one revision".to_owned()
        });
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/host.rs" {
        let mut ex = Vec::new();
        if has("memory/submission_front_plan") {
            ex.push("memory/submission_front_plan".to_owned());
        }
        let gap = Some(
            "submission front-plan caching is exercised on CPU; Windows D3D12 command submission paths were not run"
                .to_owned(),
        );
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/descriptor/stream_policy.rs" {
        let ex: Vec<_> = ["textures/stream_queue_policy", "textures/stream_queue_lifecycle"]
            .into_iter()
            .filter(|name| has(name))
            .map(str::to_owned)
            .collect();
        let gap = ex.is_empty().then(|| {
            "stream_policy module was unavailable on at least one revision".to_owned()
        });
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/descriptor/host.rs" {
        let mut ex = Vec::new();
        for name in [
            "textures/stream_queue_policy",
            "textures/stream_queue_lifecycle",
            "descriptors/d3d12x_heap_and_copy",
        ] {
            if has(name) {
                ex.push(name.to_owned());
            }
        }
        let gap = (!has("descriptors/d3d12x_heap_and_copy")).then(|| {
            "TextureQueue streaming paths are exercised on CPU; Windows D3D12 descriptor heap COM paths were not run"
                .to_owned()
        });
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/watch/asking_ranges.rs" {
        let ex: Vec<_> = ["sync/write_watch_asking_ranges"]
            .into_iter()
            .filter(|name| has(name))
            .map(str::to_owned)
            .collect();
        let gap = ex.is_empty().then(|| {
            "asking_ranges module was unavailable on at least one revision".to_owned()
        });
        return (ex, gap);
    }

    if file == "crates/victory-gpu/src/watch.rs" {
        let ex: Vec<_> = [
            "sync/write_watch_asking_ranges",
            "sync/write_watch_clean_ranges",
            "sync/write_watch_mixed_ranges",
        ]
            .into_iter()
            .filter(|name| has(name))
            .map(str::to_owned)
            .collect();
        let gap = Some(
            "CPU fixtures exercise interval or bitmap operations; native write-watch and lock contention are outside these workloads"
                .to_owned(),
        );
        return (ex, gap);
    }

    if file == "patches/mesa.patch" {
        let mut ex = Vec::new();
        for name in [
            "mapping/radv_shown_cursor_model",
            "mapping/radv_dirty_range_sort_model",
            "mapping/radv_um_alias",
        ] {
            if has(name) {
                ex.push(name.to_owned());
            }
        }
        let gap = Some("CPU patch model only; Linux AMDGPU/RADV hardware execution was not run".to_owned());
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

    if file == "crates/victory-gpu/src/host/benchmark_rtbench.rs" {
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
    fn explicit_baseline_must_be_a_full_strict_ancestor() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        git_output(root, &["init", "--quiet"]).unwrap();
        let commit = |message| {
            git_output(root, &[
                "-c", "user.name=Benchmark Test", "-c", "user.email=test@example.invalid",
                "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-m", message,
            ]).unwrap();
            rev_sha(root, "HEAD").unwrap()
        };
        let inherited = commit("inherited stack");
        let parent = commit("pinned parent");
        let head = commit("PR head");
        assert_eq!(pinned_base(root, &parent, &head).unwrap(), parent);
        assert!(pinned_base(root, &parent[..12], &head).is_err());
        assert!(pinned_base(root, &head, &head).is_err());
        assert!(pinned_base(root, &head, &parent).is_err());
        assert_eq!(pinned_base(root, &inherited, &head).unwrap(), inherited);
    }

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
            fingerprints: None,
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
            &BTreeMap::new(),
            Some(&rep),
            &rep,
        );
        assert_eq!(partial.status, CoverageStatus::Partial);
        assert_eq!(partial.code_files_total, 2);
        assert_eq!(partial.code_files_covered, 1);

        let missing = analyze_coverage(
            &["crates/victory-gpu/src/um/residency.rs".into()],
            &BTreeMap::new(),
            None,
            &rep,
        );
        assert_eq!(missing.status, CoverageStatus::Missing);
        assert_eq!(missing.code_files_covered, 0);

        let file = "crates/victory-gpu/src/um/residency.rs";
        let mut baseline = dummy_report(&["residency/migration_planning"]);
        baseline.benchmarks[0]
            .extra
            .insert("production_functions".into(), format!("{file}::runs"));
        let mut candidate = baseline.clone();
        let files = [file.to_owned()];
        let changed = BTreeMap::from([(file.to_owned(), vec!["runs".into(), "tick".into()])]);
        let coverage = analyze_coverage(&files, &changed, Some(&baseline), &candidate);
        assert_eq!(coverage.status, CoverageStatus::Partial);
        assert_eq!(coverage.files[0].verified_functions, ["runs"]);
        candidate.benchmarks[0].status = BenchStatus::Unsupported;
        assert_eq!(
            analyze_coverage(&files, &changed, Some(&candidate), &baseline).status,
            CoverageStatus::Missing
        );
        assert_eq!(
            analyze_coverage(
                &["docs/readme.md".into()],
                &BTreeMap::new(),
                None,
                &candidate
            )
            .status,
            CoverageStatus::DocumentationOnly
        );

        let mut base_shader = dummy_report(&["shaders/guest_load_clusters"]);
        base_shader.benchmarks[0].extra.extend([
            ("eligible_cases".into(), "1".into()),
            ("rejected_cases".into(), "1".into()),
            ("directory_loads".into(), "4".into()),
            ("guest_raw_buffer_loads".into(), "5".into()),
            ("dxil_bytes".into(), "200".into()),
            ("rejected_digest".into(), "identical".into()),
        ]);
        let mut new_shader = base_shader.clone();
        let metrics = &mut new_shader.benchmarks[0].extra;
        metrics.insert("dxil_bytes".into(), "100".into());
        assert!(
            !measure_activation(Some(&base_shader), &new_shader)
                .unwrap()
                .verified
        );
        new_shader.benchmarks[0].extra.extend([
            ("directory_loads".into(), "2".into()),
            ("guest_raw_buffer_loads".into(), "4".into()),
        ]);
        assert!(
            measure_activation(Some(&base_shader), &new_shader)
                .unwrap()
                .verified
        );
        new_shader.benchmarks[0].extra.remove("rejected_digest");
        assert!(
            !measure_activation(Some(&base_shader), &new_shader)
                .unwrap()
                .verified
        );
    }
}

#[cfg(test)]
mod revision_tests {
    use super::*;

    #[test]
    fn maps_changed_lines_to_functions_and_preserves_unknown_changes() {
        let source = "\nconst FOO: u32 = 1;\nfn outer() {\n    fn inner() {\n        action();\n    }\n    inner();\n}\n";
        let [old, new] = hunk_ranges("@@ -2,0 +3,5 @@").unwrap();
        assert!(old.is_empty());
        assert_eq!(new, 3..8);
        assert_eq!(
            functions_on_lines(source, [2, 5, 7].into_iter()),
            BTreeSet::from([
                OUTSIDE_FUNCTION.to_owned(),
                "inner".to_owned(),
                "outer".to_owned()
            ])
        );
    }

    #[test]
    fn pr_selection_uses_changed_production_paths() {
        let shader_files = [
            "crates/victory-shader/src/emit/lower.rs".into(),
            "crates/victory-gpu/src/shader_cache.rs".into(),
            "README.md".into(),
        ];
        assert_eq!(
            select_suites(&shader_files, &BTreeMap::new()),
            [SuiteId::Shaders]
        );
        let file = "crates/victory-gpu/src/draw.rs".to_owned();
        let functions = BTreeMap::from([(file.clone(), vec!["bake_candidates".into()])]);
        assert_eq!(select_suites(&[file], &functions), [SuiteId::Textures]);
        assert!(select_suites(&["docs/README.md".into()], &BTreeMap::new()).is_empty());
    }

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

    #[test]
    fn suite_selection_and_coverage_cover_all_optimization_prs() {
        for path in ["crates/victory-gpu/src/hwrt.rs", "crates/victory-gpu/src/hwrt/freed.rs", "crates/victory-gpu/src/hwrt/remap.rs"] {
            assert_eq!(select_suites(&[path.into()], &BTreeMap::new()), [SuiteId::Raytracing]);
        }
        let rt_passed = BTreeSet::from(["raytracing/rt_freed_index_dense", "raytracing/rt_remap_unchanged"]);
        let (ex, gap) = classify_file_coverage("crates/victory-gpu/src/hwrt/freed.rs", &rt_passed);
        assert_eq!(ex, ["raytracing/rt_freed_index_dense".to_owned()]);
        assert!(gap.is_some());
        assert_eq!(
            select_suites(&["patches/mesa.patch".into()], &BTreeMap::new()),
            [SuiteId::Mapping]
        );
        assert_eq!(
            select_suites(
                &[
                    "crates/victory-gpu/src/um/residency_ranking.rs".into(),
                    "crates/victory-gpu/src/um/residency/shadow.rs".into(),
                    "crates/victory-gpu/src/um/pressure_budget.rs".into(),
                ],
                &BTreeMap::new()
            ),
            [SuiteId::Residency]
        );
        assert_eq!(
            select_suites(
                &["crates/victory-gpu/src/host/front_plan.rs".into()],
                &BTreeMap::new()
            ),
            [SuiteId::Memory]
        );
        assert_eq!(
            select_suites(
                &["crates/victory-gpu/src/descriptor/stream_policy.rs".into()],
                &BTreeMap::new()
            ),
            [SuiteId::Textures]
        );
        assert_eq!(
            select_suites(
                &["crates/victory-gpu/src/watch/asking_ranges.rs".into()],
                &BTreeMap::new()
            ),
            [SuiteId::Sync]
        );

        let patch_funcs = BTreeMap::from([(
            "patches/mesa.patch".to_owned(),
            vec!["radv_amdgpu_um_show".to_owned()],
        )]);
        let mk_rep = |scope: &str, func: &str| -> RunReport {
            use crate::protocol::{AdapterInfo, BenchmarkResult, EnvInfo, PROTOCOL_VERSION};
            RunReport {
                harness_hash: env!("BENCH_HARNESS_HASH").into(),
                fingerprints: None,
                protocol_version: PROTOCOL_VERSION,
                adapter: AdapterInfo {
                    name: "xmem".into(),
                    fork: "VIctory-xmem".into(),
                    protocol_version: PROTOCOL_VERSION,
                    capabilities: vec![],
                },
                environment: EnvInfo {
                    os: "macos".into(),
                    arch: "aarch64".into(),
                    cpu_model: "m5".into(),
                    cpu_cores: 10,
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
                benchmarks: vec![BenchmarkResult {
                    suite: "mapping".into(),
                    name: "mapping/radv_shown_cursor_model".into(),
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
                    extra: BTreeMap::from([
                        ("coverage_scope".into(), scope.into()),
                        (
                            "production_functions".into(),
                            format!("patches/mesa.patch::{func}"),
                        ),
                    ]),
                }],
            }
        };
        let base_r = mk_rep("cpu_patch_model_only", "radv_amdgpu_um_show");
        let cand_r = mk_rep("cpu_patch_model_only", "radv_amdgpu_um_show");
        let patch_cov = analyze_coverage(
            &["patches/mesa.patch".into()],
            &patch_funcs,
            Some(&base_r),
            &cand_r,
        );
        assert_eq!(patch_cov.status, CoverageStatus::Partial);
        assert_eq!(patch_cov.files[0].verification, "partial");
    }
}
