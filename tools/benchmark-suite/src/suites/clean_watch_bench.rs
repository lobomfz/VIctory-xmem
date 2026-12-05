use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::RunCtx;

const WORKLOADS: [&str; 2] = [
    "sync/write_watch_clean_ranges",
    "sync/write_watch_mixed_ranges",
];

#[cfg(has_clean_watch_ranges)]
#[allow(dead_code)]
mod production {
    include!(concat!(env!("OUT_DIR"), "/historical_watch.rs"));
}

#[cfg(not(has_clean_watch_ranges))]
pub(super) fn bench(ctx: &RunCtx<'_>) -> [BenchmarkResult; 2] {
    WORKLOADS.map(|workload| {
        super::make_unsupported_result(
            SuiteId::Sync,
            workload,
            ctx.seed,
            false,
            "revision has no supported write-watch clean bitmap",
        )
    })
}

#[cfg(has_clean_watch_ranges)]
pub(super) fn bench(ctx: &RunCtx<'_>) -> [BenchmarkResult; 2] {
    use std::{hint::black_box, time::Instant};

    use crate::{env::current_rss_bytes, suites::make_micro_result};

    let (warmup, measured, probes) = ctx.micro_counts(16, 64, 128);
    const BLOCKS_PER_RANGE: usize = 2784;
    WORKLOADS.map(|workload| {
        let init = Instant::now();
        let mixed = workload == WORKLOADS[1];
        let end = probes * BLOCKS_PER_RANGE + 1;
        let clean = production::setup(0..end);
        for i in (0..probes).filter(|i| mixed && i % 4 == 0) {
            production::clear(&clean, i * BLOCKS_PER_RANGE + 79);
        }
        let expected = probes - if mixed { probes.div_ceil(4) } else { 0 };
        let rejected_missing = !production::covers(&clean, end - 1, end + 1);
        let init_ms = init.elapsed().as_secs_f64() * 1e3;
        let mut samples = Vec::with_capacity(measured);
        let mut passed = rejected_missing;
        let mut digest = blake3::Hasher::new();
        for i in 0..warmup + measured {
            let started = Instant::now();
            let clean_count: usize = (0..probes)
                .map(|range| {
                    let first = black_box(1 + range * BLOCKS_PER_RANGE);
                    usize::from(production::covers(
                        black_box(&clean),
                        first,
                        first + BLOCKS_PER_RANGE,
                    ))
                })
                .sum();
            let elapsed = started.elapsed().as_secs_f64() * 1e3;
            passed &= clean_count == expected;
            if i >= warmup {
                samples.push(elapsed);
                digest.update(&(clean_count as u64).to_le_bytes());
            }
        }
        let mut result = make_micro_result(
            SuiteId::Sync,
            workload,
            ctx.seed,
            false,
            init_ms,
            0.0,
            warmup,
            samples,
            probes as u64,
            None,
            passed,
            digest.finalize().to_hex().to_string(),
            (!passed).then(|| "clean range decisions diverged from fixture".into()),
            None,
            None,
            None,
            None,
            current_rss_bytes(),
            None,
        );
        result.extra.extend([
            ("implementation".into(), production::IMPLEMENTATION.into()),
            ("ranges_per_sample".into(), probes.to_string()),
            ("blocks_per_range".into(), BLOCKS_PER_RANGE.to_string()),
            ("eligible_cases".into(), probes.to_string()),
            ("rejected_cases".into(), "1".into()),
            (
                "rejected_digest".into(),
                blake3::hash(&[u8::from(rejected_missing)])
                    .to_hex()
                    .to_string(),
            ),
            (
                "production_functions".into(),
                "crates/victory-gpu/src/watch.rs::guard".into(),
            ),
        ]);
        result
    })
}

#[cfg(all(test, has_clean_watch_ranges))]
#[test]
fn clean_bitmap_checks_word_and_piece_boundaries() {
    let boundary = 1 << 16;
    let clean = production::setup(boundary - 130..boundary + 130);
    let missing = [boundary - 71, boundary - 1, boundary + 67];
    for block in missing {
        production::clear(&clean, block);
    }
    for first in boundary - 132..boundary + 132 {
        for last in first..boundary + 132 {
            let expected = (first..last).all(|block| {
                (boundary - 130..boundary + 130).contains(&block) && !missing.contains(&block)
            });
            assert_eq!(production::covers(&clean, first, last), expected);
        }
    }
}
