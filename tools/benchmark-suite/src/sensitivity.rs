use std::hint::black_box;
use std::time::Instant;

use anyhow::{Result, bail};

use crate::adapter::BenchmarkAdapter;
use crate::adapters::xmem::XmemAdapter;
use crate::fixtures::synthetic_streaming_jobs;
use crate::protocol::{BenchStatus, ComparisonClass};
use crate::stats::classify_comparison;

#[derive(Debug, Clone)]
pub struct SensitivityCase {
    pub name: &'static str,
    pub expected: &'static str,
    pub observed: ComparisonClass,
    pub change_pct: Option<f64>,
    pub p_value: Option<f64>,
    pub passed: bool,
}

/// Runs controlled A/B/B/A sensitivity checks over real `victory-formats`
/// texture tiling/detiling production workloads (zero artificial delays).
pub fn run_sensitivity_suite() -> Result<Vec<SensitivityCase>> {
    let adapter = XmemAdapter;
    let (jobs, payloads) = synthetic_streaming_jobs(0x5345_4E53, 24);

    let run_work = |repeats: usize| -> Result<f64> {
        let t = Instant::now();
        for _ in 0..repeats {
            let out = adapter.texture_tile_detile_batch(black_box(&jobs), black_box(&payloads))?;
            if !out.exact_roundtrip {
                bail!("texture tile->detile roundtrip mismatch during sensitivity check");
            }
            black_box(out.checksum);
        }
        Ok(t.elapsed().as_secs_f64() * 1000.0)
    };

    // Warm up caches, allocator pages, and CPU frequency scaling thoroughly.
    for _ in 0..4 {
        let _ = run_work(32)?;
    }

    // Measure 8 A/B/B/A blocks (16 samples per side) for strong statistical power.
    let abba_measure = |a_repeats: usize, b_repeats: usize| -> Result<(Vec<f64>, Vec<f64>)> {
        let mut a_samples = Vec::with_capacity(16);
        let mut b_samples = Vec::with_capacity(16);
        for _ in 0..8 {
            a_samples.push(run_work(a_repeats)?);
            b_samples.push(run_work(b_repeats)?);
            b_samples.push(run_work(b_repeats)?);
            a_samples.push(run_work(a_repeats)?);
        }
        Ok((a_samples, b_samples))
    };

    // 1. Controlled ~1.6x regression (24 repeats vs 38 repeats of real tile/detile)
    let (reg_a, reg_b) = abba_measure(24, 38)?;
    let (reg_class, reg_pct, reg_p, _) = classify_comparison(
        BenchStatus::Passed,
        BenchStatus::Passed,
        true,
        true,
        &reg_a,
        &reg_b,
    );
    let reg_ok = reg_class == ComparisonClass::Regression;

    // 2. Controlled improvement (38 repeats vs 24 repeats)
    let (imp_a, imp_b) = abba_measure(38, 24)?;
    let (imp_class, imp_pct, imp_p, _) = classify_comparison(
        BenchStatus::Passed,
        BenchStatus::Passed,
        true,
        true,
        &imp_a,
        &imp_b,
    );
    let imp_ok = imp_class == ComparisonClass::Improvement;

    // 3. Controlled A/A null check (30 repeats vs 30 repeats)
    let (aa_a, aa_b) = abba_measure(30, 30)?;
    let (aa_class, aa_pct, aa_p, _) = classify_comparison(
        BenchStatus::Passed,
        BenchStatus::Passed,
        true,
        true,
        &aa_a,
        &aa_b,
    );
    let aa_ok = matches!(
        aa_class,
        ComparisonClass::NoSignificantDifference | ComparisonClass::Inconclusive
    ) || aa_pct.is_some_and(|p| p.abs() < 6.0);

    Ok(vec![
        SensitivityCase {
            name: "controlled_regression_1.6x_real_detile",
            expected: "Regression",
            observed: reg_class,
            change_pct: reg_pct,
            p_value: reg_p,
            passed: reg_ok,
        },
        SensitivityCase {
            name: "controlled_improvement_0.625x_real_detile",
            expected: "Improvement",
            observed: imp_class,
            change_pct: imp_pct,
            p_value: imp_p,
            passed: imp_ok,
        },
        SensitivityCase {
            name: "controlled_aa_null_1.0x_real_detile",
            expected: "No significant difference / Inconclusive",
            observed: aa_class,
            change_pct: aa_pct,
            p_value: aa_p,
            passed: aa_ok,
        },
    ])
}
