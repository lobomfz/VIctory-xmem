use std::hint::black_box;
use std::time::Instant;

use anyhow::{Result, bail};

use crate::adapter::BenchmarkAdapter;
use crate::adapters::xmem::XmemAdapter;
use crate::fixtures::synthetic_streaming_jobs;
use crate::protocol::ComparisonClass;
use crate::stats::classify_paired_blocks;

#[derive(Debug, Clone)]
pub struct SensitivityCase {
    pub name: &'static str,
    pub expected: &'static str,
    pub observed: ComparisonClass,
    pub change_pct: Option<f64>,
    pub p_value: Option<f64>,
    pub mde_pct: Option<f64>,
    pub passed: bool,
}

/// Changes the amount of production tile/detile work, keeping the input and
/// correctness check fixed. Only the strong controls require detection in CI.
pub fn run_sensitivity_suite() -> Result<Vec<SensitivityCase>> {
    let adapter = XmemAdapter;
    let (jobs, payloads) = synthetic_streaming_jobs(0x5345_4E53, 6);
    let run_work = |repeats| -> Result<f64> {
        let start = Instant::now();
        for _ in 0..repeats {
            let out = adapter.texture_tile_detile_batch(black_box(&jobs), black_box(&payloads))?;
            if !out.exact_roundtrip {
                bail!("texture tile/detile output diverged during sensitivity check");
            }
            black_box(out.checksum);
        }
        Ok(start.elapsed().as_secs_f64() * 1000.0)
    };

    for _ in 0..4 {
        run_work(50)?;
    }
    let experiments = [
        ("A/A", 100, 100, None, true),
        (
            "2% additional tile/detile work",
            100,
            102,
            Some(ComparisonClass::Regression),
            false,
        ),
        (
            "5% additional tile/detile work",
            100,
            105,
            Some(ComparisonClass::Regression),
            false,
        ),
        (
            "10% additional tile/detile work",
            100,
            110,
            Some(ComparisonClass::Regression),
            false,
        ),
        (
            "20% additional tile/detile work",
            100,
            120,
            Some(ComparisonClass::Regression),
            false,
        ),
        (
            "60% additional tile/detile work",
            100,
            160,
            Some(ComparisonClass::Regression),
            true,
        ),
        (
            "37.5% less tile/detile work",
            160,
            100,
            Some(ComparisonClass::Improvement),
            true,
        ),
    ];
    let mut cases = Vec::with_capacity(experiments.len());
    for (name, a_repeats, b_repeats, expected, required) in experiments {
        let mut a = Vec::with_capacity(16);
        let mut b = Vec::with_capacity(16);
        for _ in 0..8 {
            a.push(run_work(a_repeats)?);
            b.push(run_work(b_repeats)?);
            b.push(run_work(b_repeats)?);
            a.push(run_work(a_repeats)?);
        }
        let timing = classify_paired_blocks(&a, &b);
        let neutral = matches!(
            timing.class,
            ComparisonClass::NoSignificantDifference | ComparisonClass::Inconclusive
        );
        cases.push(SensitivityCase {
            name,
            expected: expected.map_or("No significant difference / Inconclusive", |class| {
                class.as_str()
            }),
            observed: timing.class,
            change_pct: timing.change_pct,
            p_value: timing.p_value,
            mde_pct: timing.confidence.map(|confidence| confidence.mde_pct),
            passed: expected.map_or(neutral, |class| {
                timing.class == class || (!required && neutral)
            }),
        });
    }
    Ok(cases)
}
