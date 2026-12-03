use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;

use crate::json::JsonValue;
use crate::protocol::{BenchStatus, ComparisonClass, ComparisonReport, RunReport};

pub fn print_run_summary(report: &RunReport) {
    println!(
        "VIctory Benchmark Suite (protocol v{}, adapter={}, profile={}, commit={})",
        report.protocol_version,
        report.adapter.name,
        report.profile,
        report.environment.git_commit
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
                        b.name,
                        "passed",
                        f.median_frame_ms,
                        f.synthetic_avg_fps,
                        f.cv_pct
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
            "* Synthetic Frame Workload: avg {:.1} FPS | 1% low {:.1} FPS | 0.1% low {:.1} FPS | P95 {:.3} ms | P99 {:.3} ms | P99.9 {:.3} ms | worst {:.3} ms (synthetic workload, NOT gameplay FPS)",
            f.synthetic_avg_fps,
            f.low_1pct_fps,
            f.low_0_1pct_fps,
            f.p95_frame_ms,
            f.p99_frame_ms,
            f.p99_9_frame_ms,
            f.worst_frame_ms
        );
    }
}

pub fn print_comparison_summary(comp: &ComparisonReport) {
    println!(
        "Comparison (protocol v{}, rounds={}, interleaved={}): {} vs {}",
        comp.protocol_version,
        comp.rounds,
        comp.interleaved,
        comp.baseline.environment.git_commit,
        comp.candidate.environment.git_commit
    );
    if !comp.compatible {
        println!(
            "COMPATIBILITY WARNING: {}",
            comp.incompatibility_reason.as_deref().unwrap_or("incompatible")
        );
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
        println!("Overall frame classification: {}", fs.classification.as_str());
    }
    println!();
    println!(
        "{:<36} {:>11} {:>11} {:>9} {:<26}",
        "Benchmark", "Base (ms)", "Cand (ms)", "Change", "Classification"
    );
    println!("{}", "-".repeat(98));
    for d in &comp.deltas {
        let fmt_ms = |o: Option<f64>| o.map_or_else(|| "-".to_owned(), |v| format!("{v:.3}"));
        let chg = d
            .change_pct
            .map_or_else(|| "-".to_owned(), |v| format!("{v:+.2}%"));
        println!(
            "{:<36} {:>11} {:>11} {:>9} {:<26}",
            d.name,
            fmt_ms(d.baseline_median_ms),
            fmt_ms(d.candidate_median_ms),
            chg,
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
                ("baseline_cv_pct", JsonValue::opt_num(d.baseline_cv_pct)),
                ("candidate_cv_pct", JsonValue::opt_num(d.candidate_cv_pct)),
                (
                    "classification",
                    JsonValue::String(d.classification.as_str().to_owned()),
                ),
                ("note", JsonValue::String(d.note.clone())),
            ])
        })
        .collect();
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
        ("rounds", JsonValue::Number(comp.rounds as f64)),
        ("interleaved", JsonValue::Bool(comp.interleaved)),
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
        if r.environment.git_dirty { ", dirty" } else { "" },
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
            format!("{} ({})", r.environment.gpu_device, r.environment.gpu_backend)
        } else {
            format!("Unavailable — {}", r.environment.gpu_backend)
        }
    );

    if let Some(f) = r.benchmarks.iter().find_map(|b| b.frame_metrics.as_ref()) {
        let _ = writeln!(s, "## Synthetic Frame Workload\n");
        let _ = writeln!(s, "> **Note:** {}\n", f.fps_note);
        let _ = writeln!(s, "| Metric | Measured |");
        let _ = writeln!(s, "|---|---:|");
        let _ = writeln!(s, "| Synthetic average FPS | {:.1} |", f.synthetic_avg_fps);
        let _ = writeln!(s, "| 1% low | {:.1} fps |", f.low_1pct_fps);
        let _ = writeln!(s, "| 0.1% low | {:.1} fps |", f.low_0_1pct_fps);
        let _ = writeln!(s, "| Average / Median frame | {:.3} ms / {:.3} ms |", f.avg_frame_ms, f.median_frame_ms);
        let _ = writeln!(s, "| P95 / P99 / P99.9 | {:.3} ms / {:.3} ms / {:.3} ms |", f.p95_frame_ms, f.p99_frame_ms, f.p99_9_frame_ms);
        let _ = writeln!(s, "| Worst frame | {:.3} ms |", f.worst_frame_ms);
        let _ = writeln!(s, "| CPU avg / Sync avg | {:.3} ms / {:.3} ms |", f.cpu_avg_ms, f.sync_avg_ms);
        let _ = writeln!(
            s,
            "| GPU avg / VRAM peak | {} / {} |\n",
            f.gpu_avg_ms.map_or_else(|| "unsupported".into(), |v| format!("{v:.3} ms")),
            f.vram_peak_bytes.map_or_else(|| "unsupported".into(), |v| format!("{:.1} MiB", v as f64 / (1024.0 * 1024.0)))
        );
    }

    let _ = writeln!(s, "## All Benchmarks\n");
    let _ = writeln!(s, "| Suite | Benchmark | Status | Median (ms) | Primary Metric | CV% | Notes |");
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
    let _ = writeln!(s, "# VIctory Synthetic Benchmark Comparison\n");
    let _ = writeln!(
        s,
        "- **Protocol**: `v{}` | **Compatible**: `{}` | **Rounds**: `{}` (interleaved: `{}`)",
        c.protocol_version, c.compatible, c.rounds, c.interleaved
    );
    let _ = writeln!(
        s,
        "- **Baseline**: `{}` (`{}`) | **Candidate**: `{}` (`{}`)\n",
        c.baseline.environment.git_commit,
        c.baseline.adapter.name,
        c.candidate.environment.git_commit,
        c.candidate.adapter.name
    );
    if let Some(fs) = &c.frame_summary {
        let _ = writeln!(s, "## Frame Summary\n");
        let _ = writeln!(s, "| Metric | Baseline | Candidate | Change |");
        let _ = writeln!(s, "|---|---:|---:|---:|");
        for r in &fs.rows {
            let _ = writeln!(s, "| {} | {} | {} | {} |", r.label, r.baseline, r.candidate, r.change);
        }
        let _ = writeln!(s, "\nClassification: **{}**\n", fs.classification.as_str());
    }
    let _ = writeln!(s, "## Per-Benchmark Breakdown\n");
    let _ = writeln!(s, "| Benchmark | Baseline (ms) | Candidate (ms) | Change | p-value | Classification | Note |");
    let _ = writeln!(s, "|---|---:|---:|---:|---:|---|---|");
    for d in &c.deltas {
        let fmt_ms = |o: Option<f64>| o.map_or_else(|| "-".into(), |v| format!("{v:.3}"));
        let chg = d.change_pct.map_or_else(|| "-".into(), |v| format!("{v:+.2}%"));
        let pv = d.p_value.map_or_else(|| "-".into(), |v| format!("{v:.4}"));
        let _ = writeln!(
            s,
            "| `{}` | {} | {} | {} | {} | {} | {} |",
            d.name,
            fmt_ms(d.baseline_median_ms),
            fmt_ms(d.candidate_median_ms),
            chg,
            pv,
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
    let passed = r.benchmarks.iter().filter(|b| b.status == BenchStatus::Passed).count();
    let unsup = r.benchmarks.iter().filter(|b| b.status == BenchStatus::Unsupported).count();
    let failed = r
        .benchmarks
        .iter()
        .filter(|b| matches!(b.status, BenchStatus::FailedCorrectness | BenchStatus::Error))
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
        let _ = writeln!(s, "- **Measurement stability**: All executed workloads had CV <= 15%.\n");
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
        for b in r.benchmarks.iter().filter(|b| b.status == BenchStatus::Unsupported) {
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
    let fail: Vec<_> = c
        .deltas
        .iter()
        .filter(|d| d.classification == ComparisonClass::FailedCorrectnessValidation)
        .collect();

    let _ = writeln!(
        s,
        "- **Improvements**: {} | **Regressions**: {} | **Correctness failures**: {}\n",
        imp.len(),
        reg.len(),
        fail.len()
    );
    for (title, items) in [
        ("Regressions", reg),
        ("Improvements", imp),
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
            .or_else(|| b.micro_metrics.as_ref().map(|m| m.latency_median_us / 1000.0))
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
        let chg = d.change_pct.map_or_else(|| "-".into(), |p| format!("{p:+.2}%"));
        let _ = writeln!(
            rows,
            "<tr><td>{}</td><td>{:.3} ms</td><td>{:.3} ms</td><td>{chg}</td><td><svg width=\"124\" height=\"12\"><rect width=\"{bar_w:.1}\" height=\"10\" y=\"1\" fill=\"{color}\"/></svg> {}</td></tr>",
            html_escape(&d.name),
            d.baseline_median_ms.unwrap_or(0.0),
            d.candidate_median_ms.unwrap_or(0.0),
            html_escape(d.classification.as_str())
        );
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>VIctory Benchmark Comparison</title>\
<style>body{{font-family:system-ui,sans-serif;max-width:1040px;margin:2rem auto;padding:0 1rem;color:#111}}\
table{{border-collapse:collapse;width:100%}}th,td{{border:1px solid #ddd;padding:6px 10px;text-align:left}}\
th{{background:#f4f4f6}}</style></head><body>\
<h1>VIctory Synthetic Benchmark Comparison</h1>\
<p>Baseline: {} vs Candidate: {} | Rounds: {} | Interleaved: {}</p>\
<table><thead><tr><th>Benchmark</th><th>Baseline</th><th>Candidate</th><th>Delta</th><th>Classification</th></tr></thead>\
<tbody>{rows}</tbody></table></body></html>\n",
        html_escape(&c.baseline.environment.git_commit),
        html_escape(&c.candidate.environment.git_commit),
        c.rounds,
        c.interleaved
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
