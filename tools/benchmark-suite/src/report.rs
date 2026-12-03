use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;

use crate::json::JsonValue;
use crate::protocol::{BenchStatus, ComparisonClass, ComparisonReport, CoverageStatus, RunReport};

pub fn print_run_summary(report: &RunReport) {
    println!(
        "VIctory Benchmark Suite (protocol v{}, adapter={}, profile={}, commit={})",
        report.protocol_version, report.adapter.name, report.profile, report.environment.git_commit
    );
    println!(
        "Host: {} {} | CPU: {} ({} cores) | GPU: {}",
        report.environment.os,
        report.environment.arch,
        report.environment.cpu_model,
        report.environment.cpu_cores,
        if report.environment.gpu_available {
            format!(
                "{} ({})",
                report.environment.gpu_device, report.environment.gpu_backend
            )
        } else {
            format!("unavailable ({})", report.environment.gpu_backend)
        }
    );
    println!();
    println!(
        "{:<36} {:<18} {:>12} {:>12} {:>12}",
        "Benchmark", "Status", "Median", "Throughput", "CV"
    );
    println!("{}", "-".repeat(94));

    for b in &report.benchmarks {
        match b.status {
            BenchStatus::Passed => {
                if let Some(f) = &b.frame_metrics {
                    println!(
                        "{:<36} {:<18} {:>9.3} ms {:>9.1} FPS* {:>10.1}%",
                        b.name, "passed", f.median_frame_ms, f.synthetic_avg_fps, f.cv_pct
                    );
                } else if let Some(m) = &b.micro_metrics {
                    let tp = match m.throughput_mb_s {
                        Some(mb) => format!("{mb:>8.1} MB/s"),
                        None => format!("{:>7.0} op/s", m.ops_per_sec),
                    };
                    println!(
                        "{:<36} {:<18} {:>9.3} ms {:>12} {:>10.1}%",
                        b.name,
                        "passed",
                        m.latency_median_us / 1000.0,
                        tp,
                        m.cv_pct
                    );
                }
            }
            BenchStatus::Unsupported => {
                println!(
                    "{:<36} {:<18} {:<38}",
                    b.name,
                    "unsupported",
                    truncate(b.reason.as_deref().unwrap_or("unavailable"), 38)
                );
            }
            BenchStatus::FailedCorrectness => {
                println!(
                    "{:<36} {:<18} {:<38}",
                    b.name,
                    "FAILED_CORRECT",
                    truncate(b.reason.as_deref().unwrap_or("validation failed"), 38)
                );
            }
            BenchStatus::Error => {
                println!(
                    "{:<36} {:<18} {:<38}",
                    b.name,
                    "ERROR",
                    truncate(b.reason.as_deref().unwrap_or("execution error"), 38)
                );
            }
        }
    }
    if let Some(f) = report
        .benchmarks
        .iter()
        .find_map(|b| b.frame_metrics.as_ref())
    {
        println!();
        println!(
            "* CPU Synthetic Frame Workload: avg {:.1} FPS eq | 1% low (P99 eq) {:.1} FPS | 1% low (slowest 1% avg) {:.1} FPS | 0.1% low {:.1} FPS | P95 {:.3} ms | P99 {:.3} ms | worst {:.3} ms (CPU subsystem workload, NOT gameplay FPS)",
            f.synthetic_avg_fps,
            f.low_1pct_fps,
            f.low_1pct_avg_fps,
            f.low_0_1pct_fps,
            f.p95_frame_ms,
            f.p99_frame_ms,
            f.worst_frame_ms
        );
    }
}

pub fn print_comparison_summary(comp: &ComparisonReport) {
    if let Some(pr) = &comp.pr_info {
        println!("PR #{}: {} ({})", pr.number, pr.title, pr.url);
        println!(
            "Base: {} ({}) -> Head: {} ({})",
            &pr.base_sha[..12.min(pr.base_sha.len())],
            pr.base_ref,
            &pr.head_sha[..12.min(pr.head_sha.len())],
            pr.head_ref
        );
        if pr.offline_cached {
            println!("PR revision source: verified offline cache");
        }
        if !pr.auto_flags.is_empty() {
            let names: Vec<String> = pr
                .auto_flags
                .iter()
                .map(|f| format!("{}={}", f.name, f.value))
                .collect();
            println!("Auto-activated PR flags on candidate: {}", names.join(", "));
        }
    }
    let sched = if comp.schedule.is_empty() {
        "interleaved".to_owned()
    } else {
        comp.schedule.join("-")
    };
    println!(
        "Comparison (protocol v{}, schedule={}, rounds={}): {} vs {}",
        comp.protocol_version,
        sched,
        comp.rounds,
        comp.baseline.environment.git_commit,
        comp.candidate.environment.git_commit
    );
    if !comp.baseline_env.is_empty() || !comp.candidate_env.is_empty() {
        let fmt_env = |e: &[(String, String)]| {
            if e.is_empty() {
                "none".to_owned()
            } else {
                e.iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        };
        println!(
            "Env flags: baseline=[{}] | candidate=[{}]",
            fmt_env(&comp.baseline_env),
            fmt_env(&comp.candidate_env)
        );
    }
    if !comp.compatible {
        println!(
            "COMPATIBILITY WARNING: {}",
            comp.incompatibility_reason
                .as_deref()
                .unwrap_or("incompatible")
        );
    }
    if let Some(cov) = &comp.coverage {
        println!("PR Coverage: {} — {}", cov.status.as_str(), cov.summary);
        for fc in &cov.files {
            if fc.covered {
                println!(
                    "  [{:<8}] {} -> {}{}",
                    fc.verification,
                    fc.file,
                    fc.exercised_by.join(", "),
                    fc.gap_reason
                        .as_ref()
                        .map(|g| format!(" (gap: {g})"))
                        .unwrap_or_default()
                );
            } else {
                println!(
                    "  [UNCOVERED] {} ({})",
                    fc.file,
                    fc.gap_reason.as_deref().unwrap_or("no benchmark coverage")
                );
            }
        }
        if let Some(act) = &cov.activation {
            println!(
                "  Activation: verified={} | eligible_cases={} | rejected_cases={} (rejected_unchanged={})",
                act.verified,
                act.eligible_cases,
                act.rejected_cases,
                act.rejected_unchanged
                    .map_or("n/a", |b| if b { "true" } else { "FALSE" })
            );
            for d in &act.metric_deltas {
                println!("    * {d}");
            }
        }
    }
    if let Some(fs) = &comp.frame_summary {
        println!();
        println!(
            "{:<24} {:>14} {:>14} {:>12}",
            "Metric", "Baseline", "Candidate", "Change"
        );
        println!("{}", "-".repeat(68));
        for row in &fs.rows {
            println!(
                "{:<24} {:>14} {:>14} {:>12}",
                row.label, row.baseline, row.candidate, row.change
            );
        }
        println!(
            "Overall frame classification: {}",
            fs.classification.as_str()
        );
    }
    println!();
    println!(
        "{:<36} {:>10} {:>10} {:>9} {:<16} {:<26}",
        "Benchmark", "Base (ms)", "Cand (ms)", "Change", "Equivalence", "Classification"
    );
    println!("{}", "-".repeat(112));
    for d in &comp.deltas {
        let fmt_ms = |o: Option<f64>| o.map_or_else(|| "-".to_owned(), |v| format!("{v:.3}"));
        let chg = d
            .change_pct
            .map_or_else(|| "-".to_owned(), |v| format!("{v:+.2}%"));
        println!(
            "{:<36} {:>10} {:>10} {:>9} {:<16} {:<26}",
            d.name,
            fmt_ms(d.baseline_median_ms),
            fmt_ms(d.candidate_median_ms),
            chg,
            d.equivalence.as_str(),
            d.classification.as_str()
        );
    }
}

pub fn write_run_artifacts(out_dir: &Path, report: &RunReport) -> Result<()> {
    std::fs::create_dir_all(out_dir)?;
    std::fs::write(
        out_dir.join("results.json"),
        report.to_json().to_pretty_string(),
    )?;
    std::fs::write(out_dir.join("summary.md"), render_run_summary_md(report))?;
    std::fs::write(out_dir.join("frametimes.csv"), render_run_csv(report))?;
    std::fs::write(out_dir.join("analysis.md"), render_run_analysis_md(report))?;
    std::fs::write(out_dir.join("report.html"), render_run_html(report))?;
    Ok(())
}

pub fn write_comparison_artifacts(out_dir: &Path, comp: &ComparisonReport) -> Result<()> {
    std::fs::create_dir_all(out_dir)?;
    let comp_json = comparison_to_json(comp);
    std::fs::write(out_dir.join("results.json"), comp_json.to_pretty_string())?;
    std::fs::write(out_dir.join("summary.md"), render_comp_summary_md(comp))?;
    std::fs::write(out_dir.join("frametimes.csv"), render_comp_csv(comp))?;
    std::fs::write(out_dir.join("analysis.md"), render_comp_analysis_md(comp))?;
    std::fs::write(out_dir.join("report.html"), render_comp_html(comp))?;
    Ok(())
}

fn comparison_to_json(comp: &ComparisonReport) -> JsonValue {
    let deltas: Vec<JsonValue> = comp
        .deltas
        .iter()
        .map(|d| {
            JsonValue::obj([
                ("suite", JsonValue::String(d.suite.clone())),
                ("name", JsonValue::String(d.name.clone())),
                ("is_gpu", JsonValue::Bool(d.is_gpu)),
                (
                    "baseline_status",
                    JsonValue::String(d.baseline_status.as_str().to_owned()),
                ),
                (
                    "candidate_status",
                    JsonValue::String(d.candidate_status.as_str().to_owned()),
                ),
                (
                    "baseline_median_ms",
                    JsonValue::opt_num(d.baseline_median_ms),
                ),
                (
                    "candidate_median_ms",
                    JsonValue::opt_num(d.candidate_median_ms),
                ),
                ("change_pct", JsonValue::opt_num(d.change_pct)),
                ("p_value", JsonValue::opt_num(d.p_value)),
                (
                    "confidence",
                    d.confidence.as_ref().map_or(JsonValue::Null, |c| {
                        JsonValue::obj([
                            ("blocks", JsonValue::Number(c.blocks as f64)),
                            ("ci_low_pct", JsonValue::Number(c.ci_low_pct)),
                            ("ci_high_pct", JsonValue::Number(c.ci_high_pct)),
                            ("mde_pct", JsonValue::Number(c.mde_pct)),
                            (
                                "baseline_drift_pct",
                                JsonValue::Number(c.baseline_drift_pct),
                            ),
                            ("outlier_blocks", JsonValue::Number(c.outlier_blocks as f64)),
                        ])
                    }),
                ),
                ("baseline_cv_pct", JsonValue::opt_num(d.baseline_cv_pct)),
                ("candidate_cv_pct", JsonValue::opt_num(d.candidate_cv_pct)),
                (
                    "equivalence",
                    JsonValue::String(d.equivalence.as_str().to_owned()),
                ),
                (
                    "classification",
                    JsonValue::String(d.classification.as_str().to_owned()),
                ),
                ("note", JsonValue::String(d.note.clone())),
            ])
        })
        .collect();
    let pr_json = match &comp.pr_info {
        None => JsonValue::Null,
        Some(pr) => JsonValue::obj([
            ("number", JsonValue::Number(pr.number as f64)),
            ("repo", JsonValue::String(pr.repo.clone())),
            ("title", JsonValue::String(pr.title.clone())),
            ("url", JsonValue::String(pr.url.clone())),
            ("base_ref", JsonValue::String(pr.base_ref.clone())),
            ("base_sha", JsonValue::String(pr.base_sha.clone())),
            ("head_ref", JsonValue::String(pr.head_ref.clone())),
            ("head_sha", JsonValue::String(pr.head_sha.clone())),
            ("offline_cached", JsonValue::Bool(pr.offline_cached)),
            (
                "changed_files",
                JsonValue::Array(
                    pr.changed_files
                        .iter()
                        .cloned()
                        .map(JsonValue::String)
                        .collect(),
                ),
            ),
            (
                "auto_flags",
                JsonValue::Array(
                    pr.auto_flags
                        .iter()
                        .map(|f| {
                            JsonValue::obj([
                                ("name", JsonValue::String(f.name.clone())),
                                ("value", JsonValue::String(f.value.clone())),
                                ("source_file", JsonValue::String(f.source_file.clone())),
                                ("reason", JsonValue::String(f.reason.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
        ]),
    };
    let cov_json = match &comp.coverage {
        None => JsonValue::Null,
        Some(cov) => JsonValue::obj([
            ("status", JsonValue::String(cov.status.as_str().to_owned())),
            (
                "code_files_total",
                JsonValue::Number(cov.code_files_total as f64),
            ),
            (
                "code_files_covered",
                JsonValue::Number(cov.code_files_covered as f64),
            ),
            (
                "code_files_verified",
                JsonValue::Number(cov.code_files_verified as f64),
            ),
            (
                "doc_files_ignored",
                JsonValue::Number(cov.doc_files_ignored as f64),
            ),
            (
                "activation",
                match &cov.activation {
                    None => JsonValue::Null,
                    Some(a) => JsonValue::obj([
                        ("verified", JsonValue::Bool(a.verified)),
                        ("eligible_cases", JsonValue::Number(a.eligible_cases as f64)),
                        ("rejected_cases", JsonValue::Number(a.rejected_cases as f64)),
                        (
                            "rejected_unchanged",
                            match a.rejected_unchanged {
                                Some(b) => JsonValue::Bool(b),
                                None => JsonValue::Null,
                            },
                        ),
                        (
                            "activated_benchmarks",
                            JsonValue::Array(
                                a.activated_benchmarks
                                    .iter()
                                    .cloned()
                                    .map(JsonValue::String)
                                    .collect(),
                            ),
                        ),
                        (
                            "metric_deltas",
                            JsonValue::Array(
                                a.metric_deltas
                                    .iter()
                                    .cloned()
                                    .map(JsonValue::String)
                                    .collect(),
                            ),
                        ),
                    ]),
                },
            ),
            ("summary", JsonValue::String(cov.summary.clone())),
            (
                "files",
                JsonValue::Array(
                    cov.files
                        .iter()
                        .map(|f| {
                            JsonValue::obj([
                                ("file", JsonValue::String(f.file.clone())),
                                ("covered", JsonValue::Bool(f.covered)),
                                ("verification", JsonValue::String(f.verification.clone())),
                                (
                                    "changed_functions",
                                    JsonValue::Array(
                                        f.changed_functions
                                            .iter()
                                            .cloned()
                                            .map(JsonValue::String)
                                            .collect(),
                                    ),
                                ),
                                (
                                    "verified_functions",
                                    JsonValue::Array(
                                        f.verified_functions
                                            .iter()
                                            .cloned()
                                            .map(JsonValue::String)
                                            .collect(),
                                    ),
                                ),
                                (
                                    "exercised_by",
                                    JsonValue::Array(
                                        f.exercised_by
                                            .iter()
                                            .cloned()
                                            .map(JsonValue::String)
                                            .collect(),
                                    ),
                                ),
                                ("gap_reason", JsonValue::opt_str(f.gap_reason.as_deref())),
                            ])
                        })
                        .collect(),
                ),
            ),
        ]),
    };
    let env_list = |e: &[(String, String)]| {
        JsonValue::Array(
            e.iter()
                .map(|(k, v)| JsonValue::String(format!("{k}={v}")))
                .collect(),
        )
    };
    JsonValue::obj([
        (
            "protocol_version",
            JsonValue::Number(f64::from(comp.protocol_version)),
        ),
        ("compatible", JsonValue::Bool(comp.compatible)),
        (
            "incompatibility_reason",
            JsonValue::opt_str(comp.incompatibility_reason.as_deref()),
        ),
        ("pr_info", pr_json),
        ("coverage", cov_json),
        ("rounds", JsonValue::Number(comp.rounds as f64)),
        ("interleaved", JsonValue::Bool(comp.interleaved)),
        (
            "schedule",
            JsonValue::Array(
                comp.schedule
                    .iter()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        ),
        ("baseline_env", env_list(&comp.baseline_env)),
        ("candidate_env", env_list(&comp.candidate_env)),
        ("baseline", comp.baseline.to_json()),
        ("candidate", comp.candidate.to_json()),
        ("deltas", JsonValue::Array(deltas)),
    ])
}

fn render_run_summary_md(r: &RunReport) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "# VIctory Synthetic Benchmark Summary\n");
    let _ = writeln!(
        s,
        "- **Protocol**: `v{}` | **Adapter**: `{}` (`{}`) | **Profile**: `{}` | **Seed**: `{}`",
        r.protocol_version, r.adapter.name, r.adapter.fork, r.profile, r.seed
    );
    let _ = writeln!(
        s,
        "- **Commit**: `{}` (`{}`{}) | **Compiler**: `{}` (`{}`)",
        r.environment.git_commit,
        r.environment.git_branch,
        if r.environment.git_dirty {
            ", dirty"
        } else {
            ""
        },
        r.environment.rustc_version,
        r.environment.build_profile
    );
    let _ = writeln!(
        s,
        "- **Host**: `{} {}` | **CPU**: {} ({} cores) | **GPU**: {}\n",
        r.environment.os,
        r.environment.arch,
        r.environment.cpu_model,
        r.environment.cpu_cores,
        if r.environment.gpu_available {
            format!(
                "{} ({})",
                r.environment.gpu_device, r.environment.gpu_backend
            )
        } else {
            format!("Unavailable — {}", r.environment.gpu_backend)
        }
    );

    if let Some(f) = r.benchmarks.iter().find_map(|b| b.frame_metrics.as_ref()) {
        let _ = writeln!(s, "## Synthetic Frame Workload\n");
        let _ = writeln!(s, "> **Note:** {}\n", f.fps_note);
        let _ = writeln!(s, "| Metric | Measured |");
        let _ = writeln!(s, "|---|---:|");
        let _ = writeln!(
            s,
            "| CPU synthetic throughput (FPS eq) | {:.1} |",
            f.synthetic_avg_fps
        );
        let _ = writeln!(s, "| 1% low (P99 eq) | {:.1} fps |", f.low_1pct_fps);
        let _ = writeln!(
            s,
            "| 1% low (slowest 1% avg) | {:.1} fps |",
            f.low_1pct_avg_fps
        );
        let _ = writeln!(s, "| 0.1% low (P99.9 eq) | {:.1} fps |", f.low_0_1pct_fps);
        let _ = writeln!(
            s,
            "| Average / Median frame | {:.3} ms / {:.3} ms |",
            f.avg_frame_ms, f.median_frame_ms
        );
        let _ = writeln!(
            s,
            "| P95 / P99 / P99.9 | {:.3} ms / {:.3} ms / {:.3} ms |",
            f.p95_frame_ms, f.p99_frame_ms, f.p99_9_frame_ms
        );
        let _ = writeln!(s, "| Worst frame | {:.3} ms |", f.worst_frame_ms);
        let _ = writeln!(
            s,
            "| CPU avg / Sync avg | {:.3} ms / {:.3} ms |",
            f.cpu_avg_ms, f.sync_avg_ms
        );
        let _ = writeln!(
            s,
            "| GPU avg / VRAM peak | {} / {} |\n",
            f.gpu_avg_ms
                .map_or_else(|| "unsupported".into(), |v| format!("{v:.3} ms")),
            f.vram_peak_bytes.map_or_else(
                || "unsupported".into(),
                |v| format!("{:.1} MiB", v as f64 / (1024.0 * 1024.0))
            )
        );
    }

    let _ = writeln!(s, "## All Benchmarks\n");
    let _ = writeln!(
        s,
        "| Suite | Benchmark | Status | Median (ms) | Primary Metric | CV% | Notes |"
    );
    let _ = writeln!(s, "|---|---|---|---:|---:|---:|---|");
    for b in &r.benchmarks {
        let (med, prim, cv) = if let Some(f) = &b.frame_metrics {
            (
                format!("{:.3}", f.median_frame_ms),
                format!("{:.1} synth FPS", f.synthetic_avg_fps),
                format!("{:.1}%", f.cv_pct),
            )
        } else if let Some(m) = &b.micro_metrics {
            let p = match m.throughput_mb_s {
                Some(mb) => format!("{mb:.1} MB/s"),
                None => format!("{:.0} op/s", m.ops_per_sec),
            };
            (
                format!("{:.3}", m.latency_median_us / 1000.0),
                p,
                format!("{:.1}%", m.cv_pct),
            )
        } else {
            ("-".into(), "-".into(), "-".into())
        };
        let _ = writeln!(
            s,
            "| {} | `{}` | {} | {} | {} | {} | {} |",
            b.suite,
            b.name,
            b.status.as_str(),
            med,
            prim,
            cv,
            b.reason.as_deref().unwrap_or(&b.correctness_digest)
        );
    }
    s
}

fn render_comp_summary_md(c: &ComparisonReport) -> String {
    let mut s = String::new();
    if let Some(pr) = &c.pr_info {
        let _ = writeln!(
            s,
            "# PR #{} Benchmark Comparison — {}\n",
            pr.number, pr.title
        );
        let _ = writeln!(
            s,
            "- **PR:** [{}#{}]({}) (`{}` -> `{}`)",
            pr.repo, pr.number, pr.url, pr.base_ref, pr.head_ref
        );
        if !pr.auto_flags.is_empty() {
            let list: Vec<String> = pr
                .auto_flags
                .iter()
                .map(|f| format!("`{}={}` ({})", f.name, f.value, f.source_file))
                .collect();
            let _ = writeln!(
                s,
                "- **Auto-activated candidate flags:** {}",
                list.join(", ")
            );
        }
    } else {
        let _ = writeln!(s, "# VIctory Synthetic Benchmark Comparison\n");
    }
    let sched = if c.schedule.is_empty() {
        "interleaved".to_owned()
    } else {
        c.schedule.join("-")
    };
    let _ = writeln!(
        s,
        "- **Protocol**: `v{}` | **Compatible**: `{}` | **Schedule**: `{}` (`{}` runs/side)",
        c.protocol_version, c.compatible, sched, c.rounds
    );
    let _ = writeln!(
        s,
        "- **Baseline**: `{}` (`{}`) | **Candidate**: `{}` (`{}`)\n",
        c.baseline.environment.git_commit,
        c.baseline.adapter.name,
        c.candidate.environment.git_commit,
        c.candidate.adapter.name
    );

    if let Some(cov) = &c.coverage {
        let _ = writeln!(s, "## PR Code Coverage\n");
        let _ = writeln!(
            s,
            "- **Status:** **{}** — {}\n",
            cov.status.as_str(),
            cov.summary
        );
        if !cov.files.is_empty() {
            let _ = writeln!(
                s,
                "| Changed Code File | Covered | Exercised By | Coverage Gap |"
            );
            let _ = writeln!(s, "|---|---|---|---|");
            for fc in &cov.files {
                let ex = if fc.exercised_by.is_empty() {
                    "-".to_owned()
                } else {
                    fc.exercised_by.join(", ")
                };
                let _ = writeln!(
                    s,
                    "| `{}` | {} ({}) | {} | {} |",
                    fc.file,
                    if fc.covered { "yes" } else { "NO" },
                    fc.verification,
                    ex,
                    fc.gap_reason.as_deref().unwrap_or("-")
                );
            }
            s.push('\n');
        }
        if let Some(act) = &cov.activation {
            let _ = writeln!(
                s,
                "- **Activation check:** verified=`{}`, eligible_cases=`{}`, rejected_cases=`{}`, rejected_unchanged=`{}`",
                act.verified,
                act.eligible_cases,
                act.rejected_cases,
                act.rejected_unchanged
                    .map_or("n/a".to_owned(), |b| b.to_string())
            );
            for d in &act.metric_deltas {
                let _ = writeln!(s, "  - `{d}`");
            }
            s.push('\n');
        }
        if cov.status == CoverageStatus::Missing {
            let _ = writeln!(
                s,
                "> **WARNING:** Missing coverage — changed files in this PR were not exercised on this host/profile. Unrelated suites must not be treated as neutral PR performance.\n"
            );
        }
    }

    if let Some(fs) = &c.frame_summary {
        let _ = writeln!(s, "## Frame Summary\n");
        let _ = writeln!(s, "| Metric | Baseline | Candidate | Change |");
        let _ = writeln!(s, "|---|---:|---:|---:|");
        for r in &fs.rows {
            let _ = writeln!(
                s,
                "| {} | {} | {} | {} |",
                r.label, r.baseline, r.candidate, r.change
            );
        }
        let _ = writeln!(s, "\nClassification: **{}**\n", fs.classification.as_str());
    }
    let _ = writeln!(s, "## Per-Benchmark Breakdown\n");
    let _ = writeln!(
        s,
        "| Benchmark | Baseline (ms) | Candidate (ms) | Change | p-value | Equivalence | Classification | Note |"
    );
    let _ = writeln!(s, "|---|---:|---:|---:|---:|---|---|---|");
    for d in &c.deltas {
        let fmt_ms = |o: Option<f64>| o.map_or_else(|| "-".into(), |v| format!("{v:.3}"));
        let chg = d
            .change_pct
            .map_or_else(|| "-".into(), |v| format!("{v:+.2}%"));
        let pv = d.p_value.map_or_else(|| "-".into(), |v| format!("{v:.4}"));
        let _ = writeln!(
            s,
            "| `{}` | {} | {} | {} | {} | {} | {} | {} |",
            d.name,
            fmt_ms(d.baseline_median_ms),
            fmt_ms(d.candidate_median_ms),
            chg,
            pv,
            d.equivalence.as_str(),
            d.classification.as_str(),
            d.note
        );
    }
    s
}

fn render_run_csv(r: &RunReport) -> String {
    let mut s = String::from(
        "run_label,round,frame_index,frame_ms,cpu_ms,gpu_ms,sync_ms,rss_bytes,vram_bytes\n",
    );
    for b in &r.benchmarks {
        for f in &b.frame_samples {
            let _ = writeln!(
                s,
                "single,{},{},{:.6},{:.6},{},{:.6},{},{}",
                f.round,
                f.frame_index,
                f.frame_ms,
                f.cpu_ms,
                f.gpu_ms.map_or_else(String::new, |v| format!("{v:.6}")),
                f.sync_ms,
                f.rss_bytes.map_or_else(String::new, |v| v.to_string()),
                f.vram_bytes.map_or_else(String::new, |v| v.to_string())
            );
        }
    }
    s
}

fn render_comp_csv(c: &ComparisonReport) -> String {
    let mut s = String::from(
        "run_label,round,frame_index,frame_ms,cpu_ms,gpu_ms,sync_ms,rss_bytes,vram_bytes\n",
    );
    for (label, rep) in [("baseline", &c.baseline), ("candidate", &c.candidate)] {
        for b in &rep.benchmarks {
            for f in &b.frame_samples {
                let _ = writeln!(
                    s,
                    "{label},{},{},{:.6},{:.6},{},{:.6},{},{}",
                    f.round,
                    f.frame_index,
                    f.frame_ms,
                    f.cpu_ms,
                    f.gpu_ms.map_or_else(String::new, |v| format!("{v:.6}")),
                    f.sync_ms,
                    f.rss_bytes.map_or_else(String::new, |v| v.to_string()),
                    f.vram_bytes.map_or_else(String::new, |v| v.to_string())
                );
            }
        }
    }
    s
}

fn render_run_analysis_md(r: &RunReport) -> String {
    let mut s = String::from("# Benchmark Analysis\n\n");
    let passed = r
        .benchmarks
        .iter()
        .filter(|b| b.status == BenchStatus::Passed)
        .count();
    let unsup = r
        .benchmarks
        .iter()
        .filter(|b| b.status == BenchStatus::Unsupported)
        .count();
    let failed = r
        .benchmarks
        .iter()
        .filter(|b| {
            matches!(
                b.status,
                BenchStatus::FailedCorrectness | BenchStatus::Error
            )
        })
        .count();
    let _ = writeln!(
        s,
        "- **Passed**: {passed} | **Unsupported**: {unsup} | **Failed/Error**: {failed}\n"
    );

    let unstable: Vec<_> = r
        .benchmarks
        .iter()
        .filter(|b| {
            b.frame_metrics.as_ref().is_some_and(|m| m.unstable)
                || b.micro_metrics.as_ref().is_some_and(|m| m.unstable)
        })
        .collect();
    if unstable.is_empty() {
        let _ = writeln!(
            s,
            "- **Measurement stability**: All executed workloads had CV <= 15%.\n"
        );
    } else {
        let _ = writeln!(s, "## Unstable Measurements (CV > 15%)\n");
        for b in unstable {
            let cv = b
                .frame_metrics
                .as_ref()
                .map(|m| m.cv_pct)
                .or_else(|| b.micro_metrics.as_ref().map(|m| m.cv_pct))
                .unwrap_or(0.0);
            let _ = writeln!(s, "- `{}`: CV = {cv:.1}%", b.name);
        }
        s.push('\n');
    }

    if unsup > 0 {
        let _ = writeln!(s, "## Explicitly Unsupported Benchmarks\n");
        for b in r
            .benchmarks
            .iter()
            .filter(|b| b.status == BenchStatus::Unsupported)
        {
            let _ = writeln!(
                s,
                "- `{}`: {}",
                b.name,
                b.reason.as_deref().unwrap_or("unsupported on host")
            );
        }
    }
    s
}

fn render_comp_analysis_md(c: &ComparisonReport) -> String {
    let mut s = String::from("# Comparison Analysis\n\n");
    if !c.compatible {
        let _ = writeln!(
            s,
            "**WARNING — Incompatible comparison:** {}\n",
            c.incompatibility_reason.as_deref().unwrap_or("unknown")
        );
    }
    if let Some(cov) = &c.coverage {
        let _ = writeln!(
            s,
            "- **PR Coverage:** `{}` — {}\n",
            cov.status.as_str(),
            cov.summary
        );
        for fc in cov
            .files
            .iter()
            .filter(|f| !f.covered || f.gap_reason.is_some())
        {
            let _ = writeln!(
                s,
                "- `{}`: {}",
                fc.file,
                fc.gap_reason.as_deref().unwrap_or("uncovered")
            );
        }
        s.push('\n');
    }
    let reg: Vec<_> = c
        .deltas
        .iter()
        .filter(|d| d.classification == ComparisonClass::Regression)
        .collect();
    let imp: Vec<_> = c
        .deltas
        .iter()
        .filter(|d| d.classification == ComparisonClass::Improvement)
        .collect();
    let inc: Vec<_> = c
        .deltas
        .iter()
        .filter(|d| d.classification == ComparisonClass::Inconclusive)
        .collect();
    let fail: Vec<_> = c
        .deltas
        .iter()
        .filter(|d| d.classification == ComparisonClass::FailedCorrectnessValidation)
        .collect();

    let _ = writeln!(
        s,
        "- **Improvements**: {} | **Regressions**: {} | **Inconclusive**: {} | **Correctness failures**: {}\n",
        imp.len(),
        reg.len(),
        inc.len(),
        fail.len()
    );
    for (title, items) in [
        ("Regressions", reg),
        ("Improvements", imp),
        ("Inconclusive (Uncertainty / Variance)", inc),
        ("Correctness Failures", fail),
    ] {
        if !items.is_empty() {
            let _ = writeln!(s, "## {title}\n");
            for d in items {
                let _ = writeln!(s, "- `{}`: {}", d.name, d.note);
            }
            s.push('\n');
        }
    }
    s
}

fn render_run_html(r: &RunReport) -> String {
    let mut rows = String::new();
    for b in &r.benchmarks {
        let med = b
            .frame_metrics
            .as_ref()
            .map(|f| f.median_frame_ms)
            .or_else(|| {
                b.micro_metrics
                    .as_ref()
                    .map(|m| m.latency_median_us / 1000.0)
            })
            .unwrap_or(0.0);
        let _ = writeln!(
            rows,
            "<tr><td>{}</td><td>{}</td><td>{:.3} ms</td><td>{}</td></tr>",
            html_escape(&b.name),
            b.status.as_str(),
            med,
            html_escape(b.reason.as_deref().unwrap_or(&b.correctness_digest))
        );
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>VIctory Benchmark Report</title>\
<style>body{{font-family:system-ui,sans-serif;max-width:980px;margin:2rem auto;padding:0 1rem;color:#111}}\
table{{border-collapse:collapse;width:100%}}th,td{{border:1px solid #ddd;padding:6px 10px;text-align:left}}\
th{{background:#f4f4f6}}</style></head><body>\
<h1>VIctory Synthetic Benchmark Report</h1>\
<p>Protocol v{} | Adapter: {} | Profile: {} | Commit: {}</p>\
<table><thead><tr><th>Benchmark</th><th>Status</th><th>Median</th><th>Notes</th></tr></thead>\
<tbody>{rows}</tbody></table></body></html>\n",
        r.protocol_version,
        html_escape(&r.adapter.name),
        html_escape(&r.profile),
        html_escape(&r.environment.git_commit),
    )
}

fn render_comp_html(c: &ComparisonReport) -> String {
    let mut rows = String::new();
    for d in &c.deltas {
        let bar_w = d
            .change_pct
            .map(|p| (p.abs() * 3.0).clamp(2.0, 120.0))
            .unwrap_or(0.0);
        let color = match d.classification {
            ComparisonClass::Improvement => "#1a7f37",
            ComparisonClass::Regression | ComparisonClass::FailedCorrectnessValidation => "#cf222e",
            ComparisonClass::Inconclusive => "#9a6700",
            _ => "#6e7781",
        };
        let chg = d
            .change_pct
            .map_or_else(|| "-".into(), |p| format!("{p:+.2}%"));
        let _ = writeln!(
            rows,
            "<tr><td>{}</td><td>{:.3} ms</td><td>{:.3} ms</td><td>{chg}</td><td>{}</td><td><svg width=\"124\" height=\"12\"><rect width=\"{bar_w:.1}\" height=\"10\" y=\"1\" fill=\"{color}\"/></svg> {}</td></tr>",
            html_escape(&d.name),
            d.baseline_median_ms.unwrap_or(0.0),
            d.candidate_median_ms.unwrap_or(0.0),
            html_escape(d.equivalence.as_str()),
            html_escape(d.classification.as_str())
        );
    }
    let cov_html = c
        .coverage
        .as_ref()
        .map(|cov| {
            format!(
                "<p><strong>PR Coverage ({}):</strong> {}</p>",
                html_escape(cov.status.as_str()),
                html_escape(&cov.summary)
            )
        })
        .unwrap_or_default();
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>VIctory Benchmark Comparison</title>\
<style>body{{font-family:system-ui,sans-serif;max-width:1080px;margin:2rem auto;padding:0 1rem;color:#111}}\
table{{border-collapse:collapse;width:100%}}th,td{{border:1px solid #ddd;padding:6px 10px;text-align:left}}\
th{{background:#f4f4f6}}</style></head><body>\
<h1>VIctory Synthetic Benchmark Comparison</h1>\
<p>Baseline: {} vs Candidate: {} | Schedule: {} | Rounds/side: {}</p>\
{cov_html}\
<table><thead><tr><th>Benchmark</th><th>Baseline</th><th>Candidate</th><th>Delta</th><th>Equivalence</th><th>Classification</th></tr></thead>\
<tbody>{rows}</tbody></table></body></html>\n",
        html_escape(&c.baseline.environment.git_commit),
        html_escape(&c.candidate.environment.git_commit),
        html_escape(&c.schedule.join("-")),
        c.rounds
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}
