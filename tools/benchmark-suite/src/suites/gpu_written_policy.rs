use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::RunCtx;

const WORKLOAD: &str = "textures/gpu_written_staging_policy";

#[cfg(has_gpu_written_policy)]
mod production {
    include!(concat!(env!("OUT_DIR"), "/historical_gpu_written.rs"));
}

#[cfg(not(has_gpu_written_policy))]
pub fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    super::make_unsupported_result(
        SuiteId::Textures,
        WORKLOAD,
        ctx.seed,
        false,
        "revision has no supported GPU-written staging policy items",
    )
}

#[cfg(has_gpu_written_policy)]
pub fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    use std::{hint::black_box, time::Instant};

    use crate::{env::current_rss_bytes, suites::make_micro_result};

    let start = Instant::now();
    let (warmup, measured, count) = ctx.micro_counts(4096, 16_384, 50_000);
    // Cover earlier-list masks, recorded-only writes, incomplete coverage,
    // nonzero first levels, empty footprints, and 64/65+ subresources.
    let shapes = [
        (5, 1, 1, 3, 0b110, 0b1000, 0),
        (5, 1, 1, 3, 0b110, 0, 0b1000),
        (5, 1, 1, 3, 0b1110, 0, 0),
        (5, 1, 1, 3, 0b010, 0b10000, 0b100),
        (8, 8, 0, 64, u64::MAX, 0, 0),
        (8, 9, 0, 72, u64::MAX, 0, 0),
        (5, 1, 0, 0, u64::MAX, 0, 0),
        (8, 8, 63, 1, 0, 1 << 63, 0),
    ];
    let inputs: Vec<_> = (0..count)
        .map(|index| shapes[(index + ctx.seed as usize % shapes.len()) % shapes.len()])
        .collect();
    let expected: Vec<_> = inputs
        .iter()
        .map(|&(levels, layers, first, len, submitted, earlier, _)| {
            let total = u32::from(levels) * u32::from(layers);
            let mut observed = 0u64;
            let mut covered = (1..=64).contains(&len);
            for part in 0..len.min(64) {
                let sub = first + part as u32;
                let defined = total <= 64 && sub < total;
                let bit = 1u64.checked_shl(sub).unwrap_or(0);
                if defined && submitted & bit != 0 {
                    observed |= 1 << part;
                }
                covered &= defined && (submitted | earlier) & bit != 0;
            }
            (observed, !(production::PRECHECK && covered))
        })
        .collect();
    let mut outputs = vec![(0, false); count];
    let init_ms = start.elapsed().as_secs_f64() * 1e3;
    let mut samples = Vec::with_capacity(measured);
    let mut correct = true;
    for pass in 0..warmup + measured {
        let start = Instant::now();
        for (&(levels, layers, first, len, submitted, earlier, later), out) in
            black_box(&inputs).iter().zip(&mut outputs)
        {
            *out = production::exercise(levels, layers, first, len, submitted, earlier, later);
        }
        let elapsed = start.elapsed().as_secs_f64() * 1e3;
        if pass >= warmup {
            samples.push(elapsed);
        }
        correct &= outputs == expected;
    }
    let mut digest = blake3::Hasher::new();
    for &(coverage, refresh) in &outputs {
        digest
            .update(&coverage.to_le_bytes())
            .update(&[u8::from(refresh)]);
    }
    let mut result = make_micro_result(
        SuiteId::Textures,
        WORKLOAD,
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples,
        count as u64,
        None,
        correct,
        digest.finalize().to_hex().to_string(),
        (!correct)
            .then(|| "GPU-written coverage or staging decision differs from reference".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    result.extra.insert("resources".into(), count.to_string());
    result.extra.insert(
        "decision_oracle".into(),
        "staging_coverage_and_refresh".into(),
    );
    result.extra.insert(
        "refreshes_avoided".into(),
        outputs
            .iter()
            .filter(|(_, refresh)| !refresh)
            .count()
            .to_string(),
    );
    result
        .extra
        .insert("staging_precheck".into(), production::PRECHECK.to_string());
    const SOURCE: &str = "crates/victory-gpu/src/texture.rs";
    let functions = if production::PRECHECK {
        format!(
            "{SOURCE}::record,{SOURCE}::submit,{SOURCE}::submitted_of,{SOURCE}::before_upload,{SOURCE}::all_parts_spared,{SOURCE}::needs_refresh"
        )
    } else {
        format!("{SOURCE}::record,{SOURCE}::submit,{SOURCE}::submitted_of")
    };
    result
        .extra
        .insert("production_functions".into(), functions);
    result
}
