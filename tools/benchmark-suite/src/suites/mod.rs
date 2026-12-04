use std::collections::BTreeMap;
use std::path::Path;

use crate::adapter::BenchmarkAdapter;
use crate::env::GpuCapability;
use crate::protocol::{BenchStatus, BenchmarkResult, Profile, SuiteId, workload_version};
use crate::stats::summarize_micro;

mod asking_ranges_bench;
mod barrier_plan_bench;
mod rt_freed_bench;
mod rt_remap_bench;
mod clean_watch_bench;
pub mod descriptors;
mod descriptor_spans;
pub mod frame;
mod front_plan_bench;
mod gpu_written_policy;
pub mod mapping;
pub mod memory;
pub mod raytracing;
pub mod residency;
pub mod shaders;
pub mod sync;
pub mod textures;
mod texture_policy;
mod texture_queue;

pub struct RunCtx<'a> {
    pub repo_root: &'a Path,
    pub adapter: &'a dyn BenchmarkAdapter,
    pub gpu: &'a GpuCapability,
    pub profile: Profile,
    pub seed: u64,
    pub round: usize,
    pub warmup_override: Option<usize>,
}

impl<'a> RunCtx<'a> {
    pub fn micro_counts(
        &self,
        quick_ops: usize,
        std_ops: usize,
        full_ops: usize,
    ) -> (usize, usize, usize) {
        let (w, m) = self.profile.micro_iters();
        let warmup = self.warmup_override.unwrap_or(w);
        let work = match self.profile {
            Profile::Quick => quick_ops,
            Profile::Standard => std_ops,
            Profile::Full => full_ops,
        };
        (warmup, m, work)
    }
}

pub fn run_suite(suite: SuiteId, ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    match suite {
        SuiteId::Shaders => shaders::run(ctx),
        SuiteId::Memory => memory::run(ctx),
        SuiteId::Residency => residency::run(ctx),
        SuiteId::Textures => textures::run(ctx),
        SuiteId::Raytracing => raytracing::run(ctx),
        SuiteId::Sync => sync::run(ctx),
        SuiteId::Descriptors => descriptors::run(ctx),
        SuiteId::Mapping => mapping::run(ctx),
        SuiteId::Frame => frame::run(ctx),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn make_micro_result(
    suite: SuiteId,
    name: &str,
    seed: u64,
    is_gpu: bool,
    init_ms: f64,
    compile_ms: f64,
    warmup_iters: usize,
    samples_ms: Vec<f64>,
    ops_per_iter: u64,
    bytes_per_iter: Option<u64>,
    correctness_ok: bool,
    correctness_digest: String,
    reason: Option<String>,
    sync_time_ms: Option<f64>,
    bvh_build_ms: Option<f64>,
    bvh_traverse_ms: Option<f64>,
    queue_depth: Option<u64>,
    ram_peak_bytes: Option<u64>,
    vram_peak_bytes: Option<u64>,
) -> BenchmarkResult {
    let status = if !correctness_ok {
        BenchStatus::FailedCorrectness
    } else {
        BenchStatus::Passed
    };
    let cpu_time_ms = if samples_ms.is_empty() {
        0.0
    } else {
        samples_ms.iter().sum::<f64>() / samples_ms.len() as f64
    };
    let micro = summarize_micro(
        &samples_ms,
        ops_per_iter,
        bytes_per_iter,
        cpu_time_ms,
        None,
        sync_time_ms,
        (compile_ms > 0.0).then_some(compile_ms),
        bvh_build_ms,
        bvh_traverse_ms,
        queue_depth,
        ram_peak_bytes,
        vram_peak_bytes,
    );
    BenchmarkResult {
        suite: suite.as_str().to_owned(),
        name: name.to_owned(),
        workload_version: workload_version(suite),
        seed,
        is_gpu,
        status,
        reason,
        correctness_ok,
        correctness_digest,
        init_ms,
        compile_ms,
        warmup_iters,
        measured_iters: samples_ms.len(),
        samples_ms,
        run_medians_ms: Vec::new(),
        frame_metrics: None,
        micro_metrics: Some(micro),
        frame_samples: Vec::new(),
        extra: BTreeMap::new(),
    }
}

pub fn make_unsupported_result(
    suite: SuiteId,
    name: &str,
    seed: u64,
    is_gpu: bool,
    reason: impl Into<String>,
) -> BenchmarkResult {
    BenchmarkResult {
        suite: suite.as_str().to_owned(),
        name: name.to_owned(),
        workload_version: workload_version(suite),
        seed,
        is_gpu,
        status: BenchStatus::Unsupported,
        reason: Some(reason.into()),
        correctness_ok: false,
        correctness_digest: "unsupported".to_owned(),
        init_ms: 0.0,
        compile_ms: 0.0,
        warmup_iters: 0,
        measured_iters: 0,
        samples_ms: Vec::new(),
        run_medians_ms: Vec::new(),
        frame_metrics: None,
        micro_metrics: None,
        frame_samples: Vec::new(),
        extra: BTreeMap::new(),
    }
}

pub fn make_error_result(
    suite: SuiteId,
    name: &str,
    seed: u64,
    is_gpu: bool,
    reason: impl Into<String>,
) -> BenchmarkResult {
    BenchmarkResult {
        suite: suite.as_str().to_owned(),
        name: name.to_owned(),
        workload_version: workload_version(suite),
        seed,
        is_gpu,
        status: BenchStatus::Error,
        reason: Some(reason.into()),
        correctness_ok: false,
        correctness_digest: "error".to_owned(),
        init_ms: 0.0,
        compile_ms: 0.0,
        warmup_iters: 0,
        measured_iters: 0,
        samples_ms: Vec::new(),
        run_medians_ms: Vec::new(),
        frame_metrics: None,
        micro_metrics: None,
        frame_samples: Vec::new(),
        extra: BTreeMap::new(),
    }
}
