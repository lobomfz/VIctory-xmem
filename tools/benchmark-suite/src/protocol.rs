use std::collections::BTreeMap;

/// Benchmark protocol version. Comparisons are rejected if baseline and
/// candidate protocol versions differ.
pub const PROTOCOL_VERSION: u32 = 1;

/// Workload version map (`suite -> version`). Any workload whose version
/// differs across baseline and candidate is rejected as incompatible.
pub const WORKLOAD_VERSIONS: &[(&str, u32)] = &[
    ("shaders", 1),
    ("memory", 2),
    ("residency", 5),
    ("textures", 6),
    ("raytracing", 1),
    ("sync", 1),
    ("descriptors", 2),
    ("mapping", 1),
    ("frame", 2),
];

pub fn workload_version(suite: SuiteId) -> u32 {
    WORKLOAD_VERSIONS
        .iter()
        .find(|(name, _)| *name == suite.as_str())
        .map(|(_, v)| *v)
        .unwrap_or(1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SuiteId {
    Shaders,
    Memory,
    Residency,
    Textures,
    Raytracing,
    Sync,
    Descriptors,
    Mapping,
    Frame,
}

impl SuiteId {
    pub const ALL: [SuiteId; 9] = [
        SuiteId::Shaders,
        SuiteId::Memory,
        SuiteId::Residency,
        SuiteId::Textures,
        SuiteId::Raytracing,
        SuiteId::Sync,
        SuiteId::Descriptors,
        SuiteId::Mapping,
        SuiteId::Frame,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SuiteId::Shaders => "shaders",
            SuiteId::Memory => "memory",
            SuiteId::Residency => "residency",
            SuiteId::Textures => "textures",
            SuiteId::Raytracing => "raytracing",
            SuiteId::Sync => "sync",
            SuiteId::Descriptors => "descriptors",
            SuiteId::Mapping => "mapping",
            SuiteId::Frame => "frame",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            SuiteId::Shaders => "Translation, dependent loads, descriptor selection, GPU execution",
            SuiteId::Memory => "RAM/VRAM placement, bandwidth, latency, readback",
            SuiteId::Residency => "Page migration, eviction, and memory pressure",
            SuiteId::Textures => "Streaming queues, uploads, preparation, and decoration baking",
            SuiteId::Raytracing => "Synthetic BVH construction, traversal, and native RayQuery",
            SuiteId::Sync => "Barriers, fences, contention, and queue waits",
            SuiteId::Descriptors => "Heap processing, indexing, and lookup",
            SuiteId::Mapping => "GPU mappings, alias reuse, and RADV overhead",
            SuiteId::Frame => "Repeated synthetic rendering and streaming workloads",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "shaders" | "shader" => Some(SuiteId::Shaders),
            "memory" | "mem" => Some(SuiteId::Memory),
            "residency" | "pages" => Some(SuiteId::Residency),
            "textures" | "texture" => Some(SuiteId::Textures),
            "raytracing" | "ray-tracing" | "rt" | "bvh" => Some(SuiteId::Raytracing),
            "sync" | "synchronization" => Some(SuiteId::Sync),
            "descriptors" | "descriptor" => Some(SuiteId::Descriptors),
            "mapping" | "mappings" => Some(SuiteId::Mapping),
            "frame" | "frames" | "frame-workload" => Some(SuiteId::Frame),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Quick,
    Standard,
    Full,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Quick => "quick",
            Profile::Standard => "standard",
            Profile::Full => "full",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "quick" => Some(Profile::Quick),
            "standard" | "default" => Some(Profile::Standard),
            "full" => Some(Profile::Full),
            _ => None,
        }
    }

    /// Scale multiplier for workload sizes / iteration counts.
    pub fn frame_counts(self) -> (usize, usize) {
        match self {
            Profile::Quick => (4, 24),
            Profile::Standard => (8, 90),
            Profile::Full => (16, 240),
        }
    }

    pub fn micro_iters(self) -> (usize, usize) {
        match self {
            Profile::Quick => (2, 7),
            Profile::Standard => (3, 15),
            Profile::Full => (5, 31),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchStatus {
    Passed,
    Unsupported,
    FailedCorrectness,
    Error,
}

impl BenchStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            BenchStatus::Passed => "passed",
            BenchStatus::Unsupported => "unsupported",
            BenchStatus::FailedCorrectness => "failed_correctness",
            BenchStatus::Error => "error",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "passed" => Some(BenchStatus::Passed),
            "unsupported" => Some(BenchStatus::Unsupported),
            "failed_correctness" => Some(BenchStatus::FailedCorrectness),
            "error" => Some(BenchStatus::Error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComparisonClass {
    Improvement,
    Regression,
    NoSignificantDifference,
    Inconclusive,
    Unsupported,
    FailedCorrectnessValidation,
}

impl ComparisonClass {
    pub fn as_str(self) -> &'static str {
        match self {
            ComparisonClass::Improvement => "Improvement",
            ComparisonClass::Regression => "Regression",
            ComparisonClass::NoSignificantDifference => "No significant difference",
            ComparisonClass::Inconclusive => "Inconclusive",
            ComparisonClass::Unsupported => "Unsupported",
            ComparisonClass::FailedCorrectnessValidation => "Failed correctness validation",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FrameSample {
    pub round: usize,
    pub frame_index: usize,
    pub frame_ms: f64,
    pub cpu_ms: f64,
    pub gpu_ms: Option<f64>,
    pub sync_ms: f64,
    pub rss_bytes: Option<u64>,
    pub vram_bytes: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct FrameMetrics {
    pub frames: usize,
    /// `1000.0 / avg_frame_ms` (CPU/GPU synthetic workload throughput, NOT gameplay FPS).
    pub synthetic_avg_fps: f64,
    /// Percentile-equivalent 1% low: `1000.0 / p99_frame_ms` (matches `victory_core::bench::Recorder`).
    pub low_1pct_fps: f64,
    /// Slowest-frame-average 1% low: `1000.0 / mean(slowest 1% of frames)`.
    pub low_1pct_avg_fps: f64,
    /// Percentile-equivalent 0.1% low: `1000.0 / p99_9_frame_ms`.
    pub low_0_1pct_fps: f64,
    pub avg_frame_ms: f64,
    pub median_frame_ms: f64,
    pub p95_frame_ms: f64,
    pub p99_frame_ms: f64,
    pub p99_9_frame_ms: f64,
    pub worst_frame_ms: f64,
    pub cpu_avg_ms: f64,
    pub gpu_avg_ms: Option<f64>,
    pub sync_avg_ms: f64,
    pub ram_peak_bytes: Option<u64>,
    pub vram_peak_bytes: Option<u64>,
    pub cv_pct: f64,
    pub unstable: bool,
    pub fps_note: String,
}

#[derive(Debug, Clone)]
pub struct MicroMetrics {
    pub ops_per_sec: f64,
    pub latency_avg_us: f64,
    pub latency_median_us: f64,
    pub latency_p95_us: f64,
    pub latency_p99_us: f64,
    pub latency_worst_us: f64,
    pub throughput_mb_s: Option<f64>,
    pub cpu_time_ms: f64,
    pub gpu_time_ms: Option<f64>,
    pub sync_time_ms: Option<f64>,
    pub compile_time_ms: Option<f64>,
    pub bvh_build_ms: Option<f64>,
    pub bvh_traverse_ms: Option<f64>,
    pub queue_depth: Option<u64>,
    pub ram_peak_bytes: Option<u64>,
    pub vram_peak_bytes: Option<u64>,
    pub cv_pct: f64,
    pub unstable: bool,
}

#[derive(Debug, Clone)]
pub struct BenchmarkResult {
    pub suite: String,
    pub name: String,
    pub workload_version: u32,
    pub seed: u64,
    pub is_gpu: bool,
    pub status: BenchStatus,
    pub reason: Option<String>,
    pub correctness_ok: bool,
    pub correctness_digest: String,
    pub init_ms: f64,
    pub compile_ms: f64,
    pub warmup_iters: usize,
    pub measured_iters: usize,
    pub samples_ms: Vec<f64>,
    pub run_medians_ms: Vec<f64>,
    pub frame_metrics: Option<FrameMetrics>,
    pub micro_metrics: Option<MicroMetrics>,
    pub frame_samples: Vec<FrameSample>,
    pub extra: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct AdapterInfo {
    pub name: String,
    pub fork: String,
    pub protocol_version: u32,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct EnvInfo {
    pub os: String,
    pub arch: String,
    pub cpu_model: String,
    pub cpu_cores: usize,
    pub total_ram_bytes: Option<u64>,
    pub gpu_available: bool,
    pub gpu_backend: String,
    pub gpu_device: String,
    pub gpu_vendor: String,
    pub driver_info: String,
    pub rustc_version: String,
    pub build_profile: String,
    pub feature_flags: Vec<String>,
    pub git_commit: String,
    pub git_branch: String,
    pub git_dirty: bool,
    pub cpu_only_flag: bool,
}

#[derive(Debug, Clone)]
pub struct RunReport {
    pub harness_hash: String,
    pub fingerprints: Option<BenchmarkFingerprints>,
    pub protocol_version: u32,
    pub adapter: AdapterInfo,
    pub environment: EnvInfo,
    pub profile: String,
    pub seed: u64,
    pub timestamp_utc: String,
    pub benchmarks: Vec<BenchmarkResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchmarkFingerprints {
    pub protocol: String,
    pub workloads: String,
    pub methodology: String,
    pub adapter: String,
    pub production_revision: String,
    pub toolchain: String,
    pub target: String,
    pub dependencies: String,
}

impl BenchmarkFingerprints {
    pub fn current(production_revision: String) -> Self {
        Self {
            protocol: env!("BENCH_PROTOCOL_HASH").to_owned(),
            workloads: env!("BENCH_WORKLOAD_HASH").to_owned(),
            methodology: env!("BENCH_METHODOLOGY_HASH").to_owned(),
            adapter: env!("BENCH_ADAPTER_HASH").to_owned(),
            production_revision,
            toolchain: env!("BENCH_RUSTC_VERSION").to_owned(),
            target: env!("BENCH_TARGET").to_owned(),
            dependencies: env!("BENCH_DEPENDENCIES_HASH").to_owned(),
        }
    }

    pub fn compatible_with(&self, other: &Self) -> bool {
        [
            &self.protocol,
            &self.workloads,
            &self.methodology,
            &self.toolchain,
            &self.target,
        ]
        .into_iter()
        .zip([
            &other.protocol,
            &other.workloads,
            &other.methodology,
            &other.toolchain,
            &other.target,
        ])
        .all(|(base, candidate)| !base.is_empty() && base == candidate)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputEquivalence {
    DeterministicIdentical,
    SemanticallyVerified,
    StructurallyValidUnverified,
    Diverged,
    NotApplicable,
}

impl OutputEquivalence {
    pub fn as_str(self) -> &'static str {
        match self {
            OutputEquivalence::DeterministicIdentical => "identical",
            OutputEquivalence::SemanticallyVerified => "semantic_ok",
            OutputEquivalence::StructurallyValidUnverified => "struct_valid_unverified",
            OutputEquivalence::Diverged => "diverged",
            OutputEquivalence::NotApplicable => "n/a",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageStatus {
    Verified,
    Inferred,
    Partial,
    Missing,
    DocumentationOnly,
}

impl CoverageStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            CoverageStatus::Verified => "Verified",
            CoverageStatus::Inferred => "Inferred",
            CoverageStatus::Partial => "Partial",
            CoverageStatus::Missing => "Missing coverage",
            CoverageStatus::DocumentationOnly => "No changed runtime code",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DetectedFlag {
    pub name: String,
    pub value: String,
    pub source_file: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct PrSummary {
    pub number: u64,
    pub repo: String,
    pub title: String,
    pub url: String,
    pub base_ref: String,
    pub base_sha: String,
    pub head_ref: String,
    pub head_sha: String,
    pub changed_files: Vec<String>,
    pub changed_functions: BTreeMap<String, Vec<String>>,
    pub auto_flags: Vec<DetectedFlag>,
    pub offline_cached: bool,
}

#[derive(Debug, Clone)]
pub struct ActivationSummary {
    pub verified: bool,
    pub eligible_cases: u64,
    pub activated_benchmarks: Vec<String>,
    pub rejected_cases: u64,
    pub rejected_unchanged: Option<bool>,
    pub metric_deltas: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct FileCoverage {
    pub file: String,
    pub covered: bool,
    /// `"verified"`, `"inferred"`, or `"uncovered"`.
    pub verification: String,
    pub exercised_by: Vec<String>,
    pub changed_functions: Vec<String>,
    pub verified_functions: Vec<String>,
    pub gap_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CoverageReport {
    pub status: CoverageStatus,
    pub code_files_total: usize,
    pub code_files_covered: usize,
    pub code_files_verified: usize,
    pub doc_files_ignored: usize,
    pub activation: Option<ActivationSummary>,
    pub files: Vec<FileCoverage>,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct BenchmarkDelta {
    pub suite: String,
    pub name: String,
    pub is_gpu: bool,
    pub baseline_status: BenchStatus,
    pub candidate_status: BenchStatus,
    pub baseline_median_ms: Option<f64>,
    pub candidate_median_ms: Option<f64>,
    pub change_pct: Option<f64>,
    pub p_value: Option<f64>,
    pub confidence: Option<ComparisonConfidence>,
    pub baseline_cv_pct: Option<f64>,
    pub candidate_cv_pct: Option<f64>,
    pub equivalence: OutputEquivalence,
    pub classification: ComparisonClass,
    pub note: String,
}

#[derive(Debug, Clone)]
pub struct MetricPair {
    pub label: String,
    pub baseline: String,
    pub candidate: String,
    pub change: String,
}

#[derive(Debug, Clone)]
pub struct FrameComparisonSummary {
    pub rows: Vec<MetricPair>,
    pub classification: ComparisonClass,
    pub p_value: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct ComparisonReport {
    pub protocol_version: u32,
    pub compatible: bool,
    pub incompatibility_reason: Option<String>,
    pub pr_info: Option<PrSummary>,
    pub coverage: Option<CoverageReport>,
    pub baseline: RunReport,
    pub candidate: RunReport,
    pub rounds: usize,
    pub interleaved: bool,
    pub schedule: Vec<String>,
    pub baseline_env: Vec<(String, String)>,
    pub candidate_env: Vec<(String, String)>,
    pub deltas: Vec<BenchmarkDelta>,
    pub frame_summary: Option<FrameComparisonSummary>,
}

#[derive(Debug, Clone)]
pub struct ComparisonConfidence {
    pub blocks: usize,
    pub ci_low_pct: f64,
    pub ci_high_pct: f64,
    pub mde_pct: f64,
    pub baseline_drift_pct: f64,
    pub outlier_blocks: usize,
}
