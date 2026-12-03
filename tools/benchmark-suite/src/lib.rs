pub mod adapter;
pub mod adapters;
pub mod compare;
pub mod dxil_inspect;
pub mod env;
pub mod fixtures;
pub mod gpu_bridge;
pub mod json;
pub mod pr;
pub mod protocol;
pub mod report;
pub mod sensitivity;
pub mod stats;
pub mod suites;

use std::path::Path;

use crate::adapter::BenchmarkAdapter;
use crate::env::{detect_environment, timestamp_utc_now};
use crate::protocol::{BenchmarkFingerprints, PROTOCOL_VERSION, Profile, RunReport, SuiteId};
use crate::suites::{RunCtx, run_suite};

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub suites: Vec<SuiteId>,
    pub profile: Profile,
    pub cpu_only: bool,
    pub seed: u64,
    pub round: usize,
    pub warmup_override: Option<usize>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            suites: SuiteId::ALL.to_vec(),
            profile: Profile::Standard,
            cpu_only: false,
            seed: 0x5649_4354_4f52_5901,
            round: 0,
            warmup_override: None,
        }
    }
}

pub fn run_all(repo_root: &Path, adapter: &dyn BenchmarkAdapter, opts: &RunOptions) -> RunReport {
    let (environment, gpu) = detect_environment(repo_root, opts.cpu_only);
    let ctx = RunCtx {
        repo_root,
        adapter,
        gpu: &gpu,
        profile: opts.profile,
        seed: opts.seed,
        round: opts.round,
        warmup_override: opts.warmup_override,
    };

    let mut benchmarks = Vec::new();
    for &suite in &opts.suites {
        benchmarks.extend(run_suite(suite, &ctx));
    }

    RunReport {
        harness_hash: env!("BENCH_HARNESS_HASH").to_owned(),
        fingerprints: Some(BenchmarkFingerprints::current(
            environment.git_commit.clone(),
        )),
        protocol_version: PROTOCOL_VERSION,
        adapter: adapter.info(),
        environment,
        profile: opts.profile.as_str().to_owned(),
        seed: opts.seed,
        timestamp_utc: timestamp_utc_now(),
        benchmarks,
    }
}
