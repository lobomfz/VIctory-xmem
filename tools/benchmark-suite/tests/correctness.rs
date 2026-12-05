use std::collections::BTreeMap;

use victory_benchmark_suite::adapter::{
    AdapterOutcome, BenchmarkAdapter, DescriptorRunOutput, ShaderTranslationOutput, SyncRunOutput,
    TextureDetileOutput, TextureLayoutOutput,
};
use victory_benchmark_suite::compare::{check_equivalence, compare_reports, merge_rounds};
use victory_benchmark_suite::env::GpuCapability;
use victory_benchmark_suite::fixtures::{SynthBvhScene, TextureJob, build_synthetic_bvh_scene};
use victory_benchmark_suite::protocol::{
    AdapterInfo, BenchStatus, BenchmarkResult, ComparisonClass, EnvInfo, OutputEquivalence,
    PROTOCOL_VERSION, RunReport,
};
use victory_benchmark_suite::suites::raytracing::traverse_scene;

fn dummy_result(name: &str, suite: &str, digest: &str, ok: bool) -> BenchmarkResult {
    BenchmarkResult {
        suite: suite.to_owned(),
        name: name.to_owned(),
        workload_version: 1,
        seed: 1,
        is_gpu: false,
        status: if ok {
            BenchStatus::Passed
        } else {
            BenchStatus::FailedCorrectness
        },
        reason: None,
        correctness_ok: ok,
        correctness_digest: digest.to_owned(),
        init_ms: 0.0,
        compile_ms: 0.0,
        warmup_iters: 1,
        measured_iters: 5,
        run_medians_ms: Vec::new(),
        samples_ms: vec![1.0, 1.0, 1.0, 1.0, 1.0],
        frame_metrics: None,
        micro_metrics: None,
        frame_samples: Vec::new(),
        extra: BTreeMap::new(),
    }
}

fn dummy_report(bench: BenchmarkResult) -> RunReport {
    RunReport {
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
        benchmarks: vec![bench],
    }
}

#[test]
fn fork_contract_accepts_different_adapters_but_rejects_different_workloads() {
    use victory_benchmark_suite::protocol::BenchmarkFingerprints;
    let mut baseline = dummy_report(dummy_result("memory/smoke", "memory", "digest", true));
    baseline.fingerprints = Some(BenchmarkFingerprints::current("baseline".into()));
    let mut candidate = baseline.clone();
    candidate.harness_hash = "another harness".to_owned();
    candidate.adapter.name = "another adapter".to_owned();
    let contract = candidate.fingerprints.as_mut().unwrap();
    contract.adapter = "another implementation".into();
    contract.dependencies = "different dependencies".into();
    contract.production_revision = "candidate revision".into();
    let roundtrip = RunReport::from_json_str(&candidate.to_json().to_pretty_string()).unwrap();
    assert_eq!(roundtrip.fingerprints, candidate.fingerprints);
    assert!(compare_reports(baseline.clone(), candidate.clone(), 1, false).compatible);

    candidate.fingerprints.as_mut().unwrap().workloads = "changed workload contract".into();
    let incompatible = compare_reports(baseline, candidate, 1, false);
    assert!(!incompatible.compatible);
    assert!(incompatible.deltas[0].change_pct.is_none());
}

#[test]
fn cli_writes_results_and_distinguishes_incompatible_failed_and_missing_gpu_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let base_path = tmp.path().join("base.json");
    let cand_path = tmp.path().join("candidate.json");
    let artifacts = tmp.path().join("artifacts");
    let report = dummy_report(dummy_result("memory/smoke", "memory", "digest", true));
    std::fs::write(&base_path, report.to_json().to_pretty_string()).unwrap();

    let run = |candidate: &RunReport, flags: &[&str]| {
        std::fs::write(&cand_path, candidate.to_json().to_pretty_string()).unwrap();
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_victory-bench"))
            .arg("--out")
            .arg(&artifacts)
            .args(flags)
            .arg("compare-json")
            .arg(&base_path)
            .arg(&cand_path)
            .output()
            .unwrap();
        assert!(artifacts.join("results.json").is_file(), "{output:?}");
        output.status.code()
    };

    let mut different_profile = report.clone();
    different_profile.profile = "standard".to_owned();
    assert_eq!(run(&different_profile, &[]), Some(3));

    let mut failed = report.clone();
    failed.benchmarks[0].status = BenchStatus::FailedCorrectness;
    assert_eq!(run(&failed, &[]), Some(2));

    assert_eq!(run(&report, &["--require-gpu"]), Some(5));
    assert_eq!(run(&report, &[]), Some(0));
}

#[test]
fn differing_dxil_digest_is_never_marked_semantically_verified() {
    let mut b = dummy_result("shaders/guest_load_clusters", "shaders", "aaa", true);
    b.extra.insert("structural_valid".into(), "true".into());
    b.extra.insert("rejected_digest".into(), "same_rej".into());
    b.extra.insert("dxil_bytes".into(), "10868".into());

    let mut c = dummy_result("shaders/guest_load_clusters", "shaders", "bbb", true);
    c.extra.insert("structural_valid".into(), "true".into());
    c.extra.insert("rejected_digest".into(), "same_rej".into());
    c.extra.insert("dxil_bytes".into(), "8756".into());

    let (eq, note) = check_equivalence(&b, &c);
    assert_eq!(eq, OutputEquivalence::StructurallyValidUnverified);
    assert!(
        note.as_deref().unwrap_or("").contains("UNVERIFIED"),
        "expected explicit unverified note, got {note:?}"
    );
}

#[test]
fn deliberately_changed_policy_decisions_require_two_validated_oracles() {
    let mut baseline = dummy_result("residency/promotion_ranking", "residency", "old plan", true);
    baseline.extra.insert(
        "decision_oracle".into(),
        "promotion_weight_and_budget".into(),
    );
    let mut candidate = baseline.clone();
    candidate.correctness_digest = "new plan".into();
    assert_eq!(
        check_equivalence(&baseline, &candidate).0,
        OutputEquivalence::StructurallyValidUnverified
    );
    candidate.extra.remove("decision_oracle");
    assert_eq!(
        check_equivalence(&baseline, &candidate).0,
        OutputEquivalence::Diverged
    );
}

#[test]
fn changed_rejected_fallback_triggers_diverged_failure() {
    let mut b = dummy_result("shaders/guest_load_clusters", "shaders", "aaa", true);
    b.extra.insert("structural_valid".into(), "true".into());
    b.extra.insert("rejected_digest".into(), "rej1".into());

    let mut c = dummy_result("shaders/guest_load_clusters", "shaders", "bbb", true);
    c.extra.insert("structural_valid".into(), "true".into());
    c.extra.insert("rejected_digest".into(), "rej2".into());

    let comp = compare_reports(dummy_report(b), dummy_report(c), 1, true);
    assert_eq!(comp.deltas[0].equivalence, OutputEquivalence::Diverged);
    assert_eq!(
        comp.deltas[0].classification,
        ComparisonClass::FailedCorrectnessValidation
    );
}

#[test]
fn frame_non_shader_divergence_is_rejected_even_if_dxil_valid() {
    let mut b = dummy_result("frame/synthetic_workload", "frame", "aaa", true);
    b.extra.insert("structural_valid".into(), "true".into());
    b.extra.insert("non_shader_digest".into(), "1111".into());

    let mut c = dummy_result("frame/synthetic_workload", "frame", "bbb", true);
    c.extra.insert("structural_valid".into(), "true".into());
    c.extra.insert("non_shader_digest".into(), "2222".into());

    let (eq, _) = check_equivalence(&b, &c);
    assert_eq!(eq, OutputEquivalence::Diverged);
}

#[test]
fn mismatched_frame_stage_counts_or_fixtures_never_show_a_speedup() {
    let mut baseline = dummy_result("frame/synthetic_workload", "frame", "digest", true);
    baseline.extra.extend([
        (
            "active_stages".into(),
            "layout,synthetic_worker_fence_sync".into(),
        ),
        ("unsupported_stages".into(), "gpu_render_pass".into()),
        ("fixture_hash".into(), "fixture-a".into()),
        ("operation_counts".into(), "layouts=128".into()),
    ]);
    baseline.frame_metrics = Some(victory_benchmark_suite::stats::summarize_frames(&[]));
    for (key, changed) in [
        ("active_stages", "layout"),
        ("unsupported_stages", "other"),
        ("fixture_hash", "fixture-b"),
        ("operation_counts", "layouts=64"),
    ] {
        let mut candidate = baseline.clone();
        candidate.extra.insert(key.to_owned(), changed.to_owned());
        candidate.samples_ms.fill(0.5);
        let result = compare_reports(
            dummy_report(baseline.clone()),
            dummy_report(candidate),
            1,
            false,
        );
        assert!(!result.compatible, "{key}");
        assert!(result.frame_summary.is_none(), "{key}");
        assert!(result.deltas[0].change_pct.is_none(), "{key}");
        assert!(merge_rounds(vec![result.baseline, result.candidate]).is_err());
    }
}

#[test]
fn merge_rounds_catches_digest_divergence_on_later_round() {
    let r0 = dummy_report(dummy_result(
        "textures/layout_thousands",
        "textures",
        "same",
        true,
    ));
    let r1 = dummy_report(dummy_result(
        "textures/layout_thousands",
        "textures",
        "corrupted",
        true,
    ));
    let merged = merge_rounds(vec![r0, r1]).unwrap();
    let b = &merged.benchmarks[0];
    assert_eq!(b.status, BenchStatus::FailedCorrectness);
    assert!(!b.correctness_ok);
}

struct BadBvhAdapter;

impl BenchmarkAdapter for BadBvhAdapter {
    fn info(&self) -> AdapterInfo {
        AdapterInfo {
            name: "bad-bvh".into(),
            fork: "test".into(),
            protocol_version: PROTOCOL_VERSION,
            capabilities: vec![],
        }
    }
    fn translate_shader(&self, _: &[u8]) -> anyhow::Result<ShaderTranslationOutput> {
        unreachable!()
    }
    fn structurise_program(&self, _: &[u8], _: bool, _: u16) -> anyhow::Result<u64> {
        unreachable!()
    }
    fn track_shader_descriptors(&self, _: &[u8]) -> anyhow::Result<u64> {
        unreachable!()
    }
    fn generate_node_probe(&self) -> anyhow::Result<(usize, [u8; 32])> {
        unreachable!()
    }
    fn pipeline_cache_roundtrip(&self, _: &std::path::Path, _: &[&[u8]]) -> anyhow::Result<u64> {
        unreachable!()
    }
    fn texture_layout_batch(&self, _: &[TextureJob]) -> anyhow::Result<TextureLayoutOutput> {
        unreachable!()
    }
    fn texture_tile_detile_batch(
        &self,
        _: &[TextureJob],
        _: &[Vec<u8>],
    ) -> anyhow::Result<TextureDetileOutput> {
        unreachable!()
    }
    fn descriptor_heap_exercise(
        &self,
        _: usize,
        _: usize,
        _: usize,
    ) -> AdapterOutcome<anyhow::Result<DescriptorRunOutput>> {
        AdapterOutcome::Unsupported("no".into())
    }
    fn sync_fence_and_queue(
        &self,
        _: usize,
        _: usize,
    ) -> AdapterOutcome<anyhow::Result<SyncRunOutput>> {
        AdapterOutcome::Unsupported("no".into())
    }
    fn bvh_intersect_node(
        &self,
        _: &[u32; 28],
        _: u32,
        _: [f32; 3],
        _: [f32; 3],
        _: f32,
        _: bool,
    ) -> AdapterOutcome<[u32; 4]> {
        // Point to an out-of-bounds child node index (not BVH_NONE) on internal node.
        AdapterOutcome::Ok([(9999 << 3) | 5, 0xffff_ffff, 0xffff_ffff, 0xffff_ffff])
    }
    fn bvh_intersect_triangle(
        &self,
        _: &[[f32; 3]; 3],
        _: [f32; 3],
        _: [f32; 3],
        _: f32,
    ) -> AdapterOutcome<[f32; 4]> {
        AdapterOutcome::Unsupported("no".into())
    }
    fn run_gpu_node_probe(
        &self,
        _: &std::path::Path,
        _: &GpuCapability,
    ) -> AdapterOutcome<anyhow::Result<(f64, String)>> {
        AdapterOutcome::Unsupported("no".into())
    }
    fn run_gpu_rtbench(
        &self,
        _: &std::path::Path,
        _: &GpuCapability,
    ) -> AdapterOutcome<anyhow::Result<victory_benchmark_suite::gpu_bridge::RtbenchRun>> {
        AdapterOutcome::Unsupported("no".into())
    }
}

#[test]
fn corrupted_bvh_traversal_returns_error_not_unsupported() {
    let scene: SynthBvhScene = build_synthetic_bvh_scene(7, 32, 4);
    match traverse_scene(&BadBvhAdapter, &scene) {
        AdapterOutcome::Ok(Err(msg)) => assert!(msg.contains("out of bounds"), "got {msg}"),
        _ => panic!("expected Ok(Err(...)), got unexpected outcome"),
    }
}
