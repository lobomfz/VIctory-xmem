use std::path::PathBuf;

use victory_benchmark_suite::adapters::xmem::XmemAdapter;
use victory_benchmark_suite::compare::compare_reports;
use victory_benchmark_suite::protocol::{BenchStatus, ComparisonClass, Profile, RunReport, SuiteId};
use victory_benchmark_suite::report::{write_comparison_artifacts, write_run_artifacts};
use victory_benchmark_suite::{RunOptions, run_all};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[test]
fn cpu_smoke_suite_passes_correctness_and_reports_gpu_unsupported() {
    let adapter = XmemAdapter;
    let opts = RunOptions {
        suites: SuiteId::ALL.to_vec(),
        profile: Profile::Quick,
        cpu_only: true,
        seed: 42,
        round: 0,
        warmup_override: Some(1),
    };
    let report = run_all(&repo_root(), &adapter, &opts);

    assert!(!report.benchmarks.is_empty());
    let cpu_passed = report
        .benchmarks
        .iter()
        .filter(|b| !b.is_gpu && b.status == BenchStatus::Passed)
        .count();
    assert!(cpu_passed >= 10, "expected real CPU suites to run and pass, got {cpu_passed}");

    let cluster_dxil = report
        .benchmarks
        .iter()
        .find(|b| b.name == "shaders/guest_load_clusters")
        .and_then(|b| b.extra.get("dxil_bytes"))
        .and_then(|s| s.parse::<usize>().ok())
        .expect("shaders/guest_load_clusters reports dxil_bytes");
    assert!(cluster_dxil > 64);

    for b in &report.benchmarks {
        let windows_only_com = matches!(
            b.name.as_str(),
            "descriptors/d3d12x_heap_and_copy" | "sync/xasync_and_d3d12x_fence"
        );
        let queue_shape_unsupported = !cfg!(has_texture_queue)
            && matches!(
                b.name.as_str(),
                "textures/stream_queue_policy" | "textures/stream_queue_lifecycle"
            );
        let watch_fixture_unsupported = !cfg!(has_clean_watch_ranges)
            && matches!(
                b.name.as_str(),
                "sync/write_watch_clean_ranges" | "sync/write_watch_mixed_ranges"
            );
        let barrier_fixture_unsupported =
            b.name == "sync/texture_barrier_planning" && !cfg!(has_barrier_planner);
        let rt_freed_unsupported =
            (b.name == "raytracing/rt_freed_invalidation" && !cfg!(has_rt_freed_batch))
                || (b.name.starts_with("raytracing/rt_freed_gate_") && !cfg!(has_rt_freed_batch))
                || (b.name.starts_with("raytracing/rt_freed_index_") && !cfg!(has_rt_freed_index));
        let rt_remap_unsupported =
            b.name.starts_with("raytracing/rt_remap_") && !cfg!(has_rt_remap_snapshots);
        if b.is_gpu
            || (cfg!(not(windows)) && windows_only_com)
            || queue_shape_unsupported
            || watch_fixture_unsupported
            || barrier_fixture_unsupported
            || rt_freed_unsupported
            || rt_remap_unsupported
        {
            assert_eq!(
                b.status,
                BenchStatus::Unsupported,
                "GPU/Windows-target bench {} must be reported Unsupported on this host in --cpu-only mode",
                b.name
            );
        } else {
            assert_eq!(
                b.status,
                BenchStatus::Passed,
                "CPU bench {} failed: {:?}",
                b.name,
                b.reason
            );
            assert!(b.correctness_ok, "CPU bench {} failed correctness", b.name);
        }
    }

    let frame = report
        .benchmarks
        .iter()
        .find(|b| b.suite == "frame")
        .and_then(|b| b.frame_metrics.as_ref())
        .expect("frame metrics present");
    assert!(frame.synthetic_avg_fps.is_finite() && frame.synthetic_avg_fps > 0.0);
    assert!(frame.p99_frame_ms >= frame.median_frame_ms);

    let tmp = tempfile::tempdir().unwrap();
    write_run_artifacts(tmp.path(), &report).unwrap();
    for file in [
        "summary.md",
        "results.json",
        "frametimes.csv",
        "analysis.md",
        "report.html",
    ] {
        let p = tmp.path().join(file);
        assert!(p.exists(), "missing artifact {file}");
        assert!(
            std::fs::metadata(&p).unwrap().len() > 20,
            "empty artifact {file}"
        );
    }

    // JSON round-trip & self-comparison
    let json_raw = std::fs::read_to_string(tmp.path().join("results.json")).unwrap();
    let parsed = RunReport::from_json_str(&json_raw).unwrap();
    assert_eq!(parsed.benchmarks.len(), report.benchmarks.len());
    assert_eq!(parsed.seed, report.seed);
    assert!(!parsed.harness_hash.is_empty());
    assert_eq!(parsed.harness_hash, report.harness_hash);

    let comp = compare_reports(report, parsed, 1, false);
    assert!(comp.compatible);
    for d in &comp.deltas {
        assert_ne!(d.classification, ComparisonClass::FailedCorrectnessValidation);
    }
    let comp_dir = tmp.path().join("comp");
    write_comparison_artifacts(&comp_dir, &comp).unwrap();
    assert!(comp_dir.join("summary.md").exists());
    assert!(comp_dir.join("report.html").exists());
}
