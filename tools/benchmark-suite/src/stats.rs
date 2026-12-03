use crate::protocol::{BenchStatus, ComparisonClass, FrameMetrics, FrameSample, MicroMetrics};

pub const SYNTHETIC_FPS_NOTE: &str = "CPU synthetic workload throughput (not gameplay FPS; GPU rendering unsupported when gpu_avg_ms=None). Percentile 1% low = 1000.0 / P99 frame time; Slowest-1% avg low = 1000.0 / mean(slowest 1% frames).";

/// Quantile on an already-sorted non-empty slice, matching
/// `victory_core::bench::Recorder`'s P99 index convention.
pub fn percentile_sorted(sorted: &[f64], quantile: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 * quantile) as usize).min(sorted.len() - 1);
    sorted[idx]
}

pub fn mean(samples: &[f64]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.iter().sum::<f64>() / samples.len() as f64
}

pub fn stddev(samples: &[f64], avg: f64) -> f64 {
    if samples.len() < 2 {
        return 0.0;
    }
    let var = samples
        .iter()
        .map(|x| {
            let d = x - avg;
            d * d
        })
        .sum::<f64>()
        / (samples.len() - 1) as f64;
    var.max(0.0).sqrt()
}

pub fn cv_pct(samples: &[f64]) -> f64 {
    let avg = mean(samples);
    if avg <= 1e-12 || samples.len() < 2 {
        return 0.0;
    }
    stddev(samples, avg) / avg * 100.0
}

#[allow(clippy::too_many_arguments)]
pub fn summarize_micro(
    samples_ms: &[f64],
    ops_per_iter: u64,
    bytes_per_iter: Option<u64>,
    cpu_time_ms: f64,
    gpu_time_ms: Option<f64>,
    sync_time_ms: Option<f64>,
    compile_time_ms: Option<f64>,
    bvh_build_ms: Option<f64>,
    bvh_traverse_ms: Option<f64>,
    queue_depth: Option<u64>,
    ram_peak_bytes: Option<u64>,
    vram_peak_bytes: Option<u64>,
) -> MicroMetrics {
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(f64::total_cmp);
    let avg_ms = mean(&sorted);
    let med_ms = percentile_sorted(&sorted, 0.50);
    let p95_ms = percentile_sorted(&sorted, 0.95);
    let p99_ms = percentile_sorted(&sorted, 0.99);
    let worst_ms = sorted.last().copied().unwrap_or(0.0);
    let cv = cv_pct(&sorted);
    let ref_ms = if med_ms > 0.0 { med_ms } else { avg_ms };
    let ops_per_sec = if ref_ms > 0.0 {
        (ops_per_iter as f64) / (ref_ms / 1000.0)
    } else {
        0.0
    };
    let throughput_mb_s = bytes_per_iter.map(|b| {
        if ref_ms > 0.0 {
            (b as f64 / (1024.0 * 1024.0)) / (ref_ms / 1000.0)
        } else {
            0.0
        }
    });
    MicroMetrics {
        ops_per_sec,
        latency_avg_us: avg_ms * 1000.0,
        latency_median_us: med_ms * 1000.0,
        latency_p95_us: p95_ms * 1000.0,
        latency_p99_us: p99_ms * 1000.0,
        latency_worst_us: worst_ms * 1000.0,
        throughput_mb_s,
        cpu_time_ms,
        gpu_time_ms,
        sync_time_ms,
        compile_time_ms,
        bvh_build_ms,
        bvh_traverse_ms,
        queue_depth,
        ram_peak_bytes,
        vram_peak_bytes,
        cv_pct: cv,
        unstable: cv > 15.0,
    }
}

pub fn summarize_frames(samples: &[FrameSample]) -> FrameMetrics {
    let times: Vec<f64> = samples.iter().map(|s| s.frame_ms).collect();
    let mut sorted = times.clone();
    sorted.sort_by(f64::total_cmp);
    let avg_ms = mean(&sorted);
    let median_ms = percentile_sorted(&sorted, 0.50);
    let p95_ms = percentile_sorted(&sorted, 0.95);
    let p99_ms = percentile_sorted(&sorted, 0.99);
    let p99_9_ms = percentile_sorted(&sorted, 0.999);
    let worst_ms = sorted.last().copied().unwrap_or(0.0);
    let cv = cv_pct(&sorted);

    let safe_fps = |ms: f64| if ms > 1e-9 { 1000.0 / ms } else { 0.0 };
    let tail_count = sorted.len().div_ceil(100).max(1);
    let tail_mean_ms = if sorted.is_empty() {
        0.0
    } else {
        mean(&sorted[sorted.len() - tail_count..])
    };
    let cpu_avg_ms = mean(&samples.iter().map(|s| s.cpu_ms).collect::<Vec<_>>());
    let gpu_vals: Vec<f64> = samples.iter().filter_map(|s| s.gpu_ms).collect();
    let gpu_avg_ms = (!gpu_vals.is_empty()).then(|| mean(&gpu_vals));
    let sync_avg_ms = mean(&samples.iter().map(|s| s.sync_ms).collect::<Vec<_>>());
    let ram_peak_bytes = samples.iter().filter_map(|s| s.rss_bytes).max();
    let vram_peak_bytes = samples.iter().filter_map(|s| s.vram_bytes).max();

    FrameMetrics {
        frames: samples.len(),
        synthetic_avg_fps: safe_fps(avg_ms),
        low_1pct_fps: safe_fps(p99_ms),
        low_1pct_avg_fps: safe_fps(tail_mean_ms),
        low_0_1pct_fps: safe_fps(p99_9_ms),
        avg_frame_ms: avg_ms,
        median_frame_ms: median_ms,
        p95_frame_ms: p95_ms,
        p99_frame_ms: p99_ms,
        p99_9_frame_ms: p99_9_ms,
        worst_frame_ms: worst_ms,
        cpu_avg_ms,
        gpu_avg_ms,
        sync_avg_ms,
        ram_peak_bytes,
        vram_peak_bytes,
        cv_pct: cv,
        unstable: cv > 15.0,
        fps_note: SYNTHETIC_FPS_NOTE.to_owned(),
    }
}

/// Welch's two-sample unequal-variance t-test returning `(t_stat, two_tailed_p)`.
pub fn welch_t_test(a: &[f64], b: &[f64]) -> Option<(f64, f64)> {
    if a.len() < 2 || b.len() < 2 {
        return None;
    }
    let ma = mean(a);
    let mb = mean(b);
    let sa = stddev(a, ma);
    let sb = stddev(b, mb);
    let va = (sa * sa) / a.len() as f64;
    let vb = (sb * sb) / b.len() as f64;
    let se2 = va + vb;
    if se2 <= 1e-24 {
        return Some((0.0, 1.0));
    }
    let t = (mb - ma) / se2.sqrt();
    let num = se2 * se2;
    let den = (va * va) / (a.len() - 1) as f64 + (vb * vb) / (b.len() - 1) as f64;
    let df = if den > 1e-24 { num / den } else { 1.0 };
    let x = df / (df + t * t);
    let p = regularized_incomplete_beta(0.5 * df, 0.5, x).clamp(0.0, 1.0);
    Some((t, p))
}

/// Lentz's continued fraction for regularized incomplete beta `I_x(a, b)`.
fn regularized_incomplete_beta(a: f64, b: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let bt = (ln_gamma(a + b) - ln_gamma(a) - ln_gamma(b) + a * x.ln() + b * (1.0 - x).ln()).exp();
    if x < (a + 1.0) / (a + b + 2.0) {
        bt * betacf(a, b, x) / a
    } else {
        1.0 - bt * betacf(b, a, 1.0 - x) / b
    }
}

fn betacf(a: f64, b: f64, x: f64) -> f64 {
    const MAXIT: usize = 200;
    const EPS: f64 = 3e-12;
    const FPMIN: f64 = 1e-30;
    let qab = a + b;
    let qap = a + 1.0;
    let qam = a - 1.0;
    let mut c = 1.0;
    let mut d = 1.0 - qab * x / qap;
    if d.abs() < FPMIN {
        d = FPMIN;
    }
    d = 1.0 / d;
    let mut h = d;
    for m in 1..=MAXIT {
        let mf = m as f64;
        let m2 = 2.0 * mf;
        let aa = mf * (b - mf) * x / ((qam + m2) * (a + m2));
        d = 1.0 + aa * d;
        if d.abs() < FPMIN {
            d = FPMIN;
        }
        c = 1.0 + aa / c;
        if c.abs() < FPMIN {
            c = FPMIN;
        }
        d = 1.0 / d;
        h *= d * c;
        let aa = -(a + mf) * (qab + mf) * x / ((a + m2) * (qap + m2));
        d = 1.0 + aa * d;
        if d.abs() < FPMIN {
            d = FPMIN;
        }
        c = 1.0 + aa / c;
        if c.abs() < FPMIN {
            c = FPMIN;
        }
        d = 1.0 / d;
        let del = d * c;
        h *= del;
        if (del - 1.0).abs() < EPS {
            break;
        }
    }
    h
}

fn ln_gamma(z: f64) -> f64 {
    const COEFFS: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    let z = z - 1.0;
    let mut x = COEFFS[0];
    for (i, c) in COEFFS.iter().enumerate().skip(1) {
        x += c / (z + i as f64);
    }
    let t = z + 7.5;
    0.5 * (2.0 * std::f64::consts::PI).ln() + (z + 0.5) * t.ln() - t + x.ln()
}

/// Classifies a baseline-vs-candidate delta where **lower duration (`ms`) is better**.
pub fn classify_comparison(
    base_status: BenchStatus,
    cand_status: BenchStatus,
    base_ok: bool,
    cand_ok: bool,
    base_samples: &[f64],
    cand_samples: &[f64],
) -> (ComparisonClass, Option<f64>, Option<f64>, String) {
    if base_status == BenchStatus::FailedCorrectness
        || cand_status == BenchStatus::FailedCorrectness
        || (base_status == BenchStatus::Passed && !base_ok)
        || (cand_status == BenchStatus::Passed && !cand_ok)
    {
        return (
            ComparisonClass::FailedCorrectnessValidation,
            None,
            None,
            "correctness validation failed".to_owned(),
        );
    }
    if base_status == BenchStatus::Unsupported || cand_status == BenchStatus::Unsupported {
        return (
            ComparisonClass::Unsupported,
            None,
            None,
            "unsupported on one or both targets".to_owned(),
        );
    }
    if base_status != BenchStatus::Passed || cand_status != BenchStatus::Passed {
        return (
            ComparisonClass::Inconclusive,
            None,
            None,
            "benchmark execution error".to_owned(),
        );
    }

    let mut sb = base_samples.to_vec();
    let mut sc = cand_samples.to_vec();
    sb.sort_by(f64::total_cmp);
    sc.sort_by(f64::total_cmp);
    let med_b = percentile_sorted(&sb, 0.50);
    let med_c = percentile_sorted(&sc, 0.50);
    if med_b <= 0.0 || med_c <= 0.0 {
        return (
            ComparisonClass::Inconclusive,
            None,
            None,
            "insufficient timing precision".to_owned(),
        );
    }
    let change_pct = (med_c - med_b) / med_b * 100.0;
    let cv_b = cv_pct(&sb);
    let cv_c = cv_pct(&sc);
    let p_val = welch_t_test(base_samples, cand_samples).map(|(_, p)| p);

    let strong_sig = p_val.is_some_and(|p| p < 0.05) && change_pct.abs() >= 10.0;
    if (cv_b > 20.0 || cv_c > 20.0) && (cv_b > 35.0 || cv_c > 35.0 || !strong_sig) {
        return (
            ComparisonClass::Inconclusive,
            Some(change_pct),
            p_val,
            format!("high variance (CV baseline={cv_b:.1}%, candidate={cv_c:.1}%)"),
        );
    }

    let alpha = if change_pct.abs() < 10.0 { 0.01 } else { 0.05 };
    let sig = p_val.is_some_and(|p| p < alpha);
    if change_pct.abs() < 2.0 || !sig {
        if change_pct.abs() >= 5.0 && !sig {
            return (
                ComparisonClass::Inconclusive,
                Some(change_pct),
                p_val,
                format!("delta >= 5% but statistically insignificant (p >= {alpha:.2})"),
            );
        }
        return (
            ComparisonClass::NoSignificantDifference,
            Some(change_pct),
            p_val,
            "within noise / <2% threshold".to_owned(),
        );
    }

    if change_pct < 0.0 {
        (
            ComparisonClass::Improvement,
            Some(change_pct),
            p_val,
            format!("faster by {:.2}%", -change_pct),
        )
    } else {
        (
            ComparisonClass::Regression,
            Some(change_pct),
            p_val,
            format!("slower by {:.2}%", change_pct),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_metrics_and_percentiles_match_definition() {
        let samples: Vec<FrameSample> = (0..1000)
            .map(|i| FrameSample {
                round: 0,
                frame_index: i,
                frame_ms: if i < 990 {
                    10.0
                } else if i < 999 {
                    20.0
                } else {
                    40.0
                },
                cpu_ms: 8.0,
                gpu_ms: None,
                sync_ms: 1.0,
                rss_bytes: Some(1024),
                vram_bytes: None,
            })
            .collect();
        let m = summarize_frames(&samples);
        assert_eq!(m.frames, 1000);
        assert!((m.p99_frame_ms - 20.0).abs() < 1e-6);
        assert!((m.p99_9_frame_ms - 40.0).abs() < 1e-6);
        assert!((m.low_1pct_fps - 50.0).abs() < 1e-6);
        assert!((m.low_0_1pct_fps - 25.0).abs() < 1e-6);
        assert!((m.worst_frame_ms - 40.0).abs() < 1e-6);
    }

    #[test]
    fn comparison_classification_covers_all_states() {
        assert_eq!(
            classify_comparison(
                BenchStatus::FailedCorrectness,
                BenchStatus::Passed,
                false,
                true,
                &[10.0, 10.0],
                &[8.0, 8.0]
            )
            .0,
            ComparisonClass::FailedCorrectnessValidation
        );
        assert_eq!(
            classify_comparison(
                BenchStatus::Unsupported,
                BenchStatus::Unsupported,
                false,
                false,
                &[],
                &[]
            )
            .0,
            ComparisonClass::Unsupported
        );
        let base = vec![10.0, 10.1, 9.9, 10.0, 10.2, 9.8];
        let faster = vec![7.0, 7.1, 6.9, 7.0, 7.2, 6.8];
        let slower = vec![13.0, 13.1, 12.9, 13.0, 13.2, 12.8];
        let same = vec![10.0, 10.05, 9.95, 10.02, 10.1, 9.9];
        assert_eq!(
            classify_comparison(
                BenchStatus::Passed,
                BenchStatus::Passed,
                true,
                true,
                &base,
                &faster
            )
            .0,
            ComparisonClass::Improvement
        );
        assert_eq!(
            classify_comparison(
                BenchStatus::Passed,
                BenchStatus::Passed,
                true,
                true,
                &base,
                &slower
            )
            .0,
            ComparisonClass::Regression
        );
        assert_eq!(
            classify_comparison(
                BenchStatus::Passed,
                BenchStatus::Passed,
                true,
                true,
                &base,
                &same
            )
            .0,
            ComparisonClass::NoSignificantDifference
        );
        let noisy = vec![2.0, 18.0, 3.0, 17.0, 5.0, 15.0];
        assert_eq!(
            classify_comparison(
                BenchStatus::Passed,
                BenchStatus::Passed,
                true,
                true,
                &base,
                &noisy
            )
            .0,
            ComparisonClass::Inconclusive
        );
    }
}

pub struct TimingComparison {
    pub class: ComparisonClass,
    pub change_pct: Option<f64>,
    pub p_value: Option<f64>,
    pub confidence: Option<crate::protocol::ComparisonConfidence>,
    pub note: String,
}

pub fn median(samples: &[f64]) -> Option<f64> {
    if samples.is_empty() || samples.iter().any(|v| !v.is_finite() || *v <= 0.0) {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    Some(f64::midpoint(
        sorted[(sorted.len() - 1) / 2],
        sorted[sorted.len() / 2],
    ))
}

fn t_two_tailed(t: f64, df: f64) -> f64 {
    regularized_incomplete_beta(0.5 * df, 0.5, df / (df + t * t)).clamp(0.0, 1.0)
}

fn t_critical_95(df: f64) -> f64 {
    let (mut low, mut high) = (0.0, 16.0);
    for _ in 0..40 {
        let mid = f64::midpoint(low, high);
        if t_two_tailed(mid, df) > 0.05 {
            low = mid;
        } else {
            high = mid;
        }
    }
    f64::midpoint(low, high)
}

fn percent(log_ratio: f64) -> f64 {
    log_ratio.exp_m1() * 100.0
}

/// Adjacent entries are the two run medians for that side in each ABBA block.
/// Inner timings describe each run. Each complete block contributes one log ratio.
pub fn classify_paired_blocks(base: &[f64], candidate: &[f64]) -> TimingComparison {
    let mut result = TimingComparison {
        class: ComparisonClass::Inconclusive,
        change_pct: None,
        p_value: None,
        confidence: None,
        note: "need at least two complete ABBA blocks for inference".to_owned(),
    };
    if base.len() != candidate.len()
        || !base.len().is_multiple_of(2)
        || base
            .iter()
            .chain(candidate)
            .any(|x| !x.is_finite() || *x <= 0.0)
    {
        result.note = "missing or invalid ABBA run medians".to_owned();
        return result;
    }
    let mut ratios = Vec::with_capacity(base.len() / 2);
    let mut drift = Vec::with_capacity(ratios.capacity());
    for (a, b) in base.chunks_exact(2).zip(candidate.chunks_exact(2)) {
        let ratio = f64::midpoint(b[0], b[1]).ln() - f64::midpoint(a[0], a[1]).ln();
        ratios.push(ratio);
        drift.push(a[1].ln() - a[0].ln());
    }
    if ratios.is_empty() {
        return result;
    }
    let delta = mean(&ratios);
    result.change_pct = Some(percent(delta));
    if ratios.len() < 2 {
        return result;
    }

    let blocks = ratios.len();
    let df = (blocks - 1) as f64;
    let se = stddev(&ratios, delta) / (blocks as f64).sqrt();
    let critical = t_critical_95(df);
    let drift_pct = percent(mean(&drift));
    let outlier_blocks = if blocks >= 4 {
        let mut sorted = ratios.clone();
        sorted.sort_by(f64::total_cmp);
        let q1 = percentile_sorted(&sorted, 0.25);
        let q3 = percentile_sorted(&sorted, 0.75);
        let fence = 1.5 * (q3 - q1);
        sorted
            .iter()
            .filter(|&&value| value < q1 - fence || value > q3 + fence)
            .count()
    } else {
        0
    };
    // Two-sided alpha .05, approximate 80% power via the normal power quantile.
    let mde_pct = percent((critical + 0.841_621_233_6) * se);
    let ci_low_pct = percent(delta - critical * se);
    let ci_high_pct = percent(delta + critical * se);
    result.confidence = Some(crate::protocol::ComparisonConfidence {
        blocks,
        ci_low_pct,
        ci_high_pct,
        mde_pct,
        baseline_drift_pct: drift_pct,
        outlier_blocks,
    });
    let p = if se <= f64::EPSILON {
        if delta.abs() <= f64::EPSILON {
            1.0
        } else {
            0.0
        }
    } else {
        t_two_tailed(delta / se, df)
    };
    result.p_value = Some(p);
    let change_pct = percent(delta);
    let practical = 2.0;
    result.class = if p < 0.05 && change_pct <= -practical {
        ComparisonClass::Improvement
    } else if p < 0.05 && change_pct >= practical {
        ComparisonClass::Regression
    } else if ci_low_pct >= -practical && ci_high_pct <= practical && mde_pct <= practical {
        ComparisonClass::NoSignificantDifference
    } else {
        ComparisonClass::Inconclusive
    };
    result.note = format!(
        "{blocks} paired blocks; 95% CI [{ci_low_pct:+.2}%, {ci_high_pct:+.2}%]; approximate 80% MDE {mde_pct:.2}%"
    );
    if drift_pct.abs() >= 5.0 {
        result.note.push_str(&format!(
            "; chronological baseline drift {drift_pct:+.1}% (possible thermal or host drift)"
        ));
    }
    if outlier_blocks > 0 {
        result
            .note
            .push_str(&format!("; {outlier_blocks} IQR outlier blocks retained"));
    }
    result
}

#[cfg(test)]
mod paired_tests {
    use super::*;

    #[test]
    fn one_block_is_descriptive_even_for_a_large_effect() {
        let report = classify_paired_blocks(&[1., 1.], &[2., 2.]);
        assert_eq!(report.class, ComparisonClass::Inconclusive);
        assert!(report.p_value.is_none());
        assert!(report.confidence.is_none());
        assert!((report.change_pct.unwrap() - 100.).abs() < 1e-8);
    }

    #[test]
    fn paired_blocks_remove_shared_noise_and_report_power() {
        let report = classify_paired_blocks(
            &[10., 10., 20., 20., 7., 7., 15., 15.],
            &[9.01, 9.01, 18.1, 18.1, 6.29, 6.29, 13.45, 13.45],
        );
        assert_eq!(report.class, ComparisonClass::Improvement);
        assert!(report.p_value.unwrap() < 0.05);
        let confidence = report.confidence.unwrap();
        assert_eq!(confidence.blocks, 4);
        assert!(confidence.ci_high_pct < -8.0);
        assert!(confidence.mde_pct < 2.0);
    }

    #[test]
    fn imprecise_small_effect_cannot_establish_equivalence() {
        let report = classify_paired_blocks(&[10.; 8], &[9., 9., 11., 11., 9., 9., 11., 11.]);
        assert_eq!(report.class, ComparisonClass::Inconclusive);
        assert!(report.confidence.unwrap().mde_pct > 2.0);
        assert!((t_critical_95(1.0) - 12.706).abs() < 0.001);
    }
}
