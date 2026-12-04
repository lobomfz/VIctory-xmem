use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::RunCtx;

const WORKLOAD: &str = "raytracing/rt_freed_invalidation";

#[cfg(not(has_rt_freed_batch))]
pub(super) fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    super::make_unsupported_result(
        SuiteId::Raytracing,
        WORKLOAD,
        ctx.seed,
        false,
        "production RT free planner unavailable",
    )
}

#[cfg(has_rt_freed_batch)]
#[path = "../../../../crates/victory-gpu/src/hwrt/freed.rs"]
#[allow(dead_code)]
mod freed;

#[cfg(has_rt_freed_batch)]
pub(super) fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    use std::{collections::HashMap, hint::black_box, time::Instant};

    use crate::{env::current_rss_bytes, suites::make_micro_result};
    use freed::{Pending, Spans, invalidate};

    const PAGE: u64 = 65_536;
    const TABLES: usize = 4;
    const RANGES: usize = 64;
    let (warmup, measured, entries) = ctx.micro_counts(4096, 12_288, 16_384);
    let init = Instant::now();
    let enabled = std::env::var("VICTORY_HW_RT_FREED_GATHERED").as_deref() == Ok("1");
    let ranges: Vec<_> = (0..RANGES as u64)
        .rev()
        .map(|n| {
            let first = (n / 4 * 64 + n % 4) * PAGE;
            (first, first + PAGE)
        })
        .collect();
    let inserts: Vec<_> = (0..entries as u64)
        .map(|n| (n / 3 * PAGE + n % 3 * 256, n))
        .collect();
    let mut expected = HashMap::new();
    let mut initial = HashMap::new();
    for (va, value) in inserts {
        initial.insert(va, value);
        if !ranges.iter().any(|&(lo, hi)| lo <= va && va < hi) {
            expected.insert(va, value);
        }
    }
    let init_ms = init.elapsed().as_secs_f64() * 1e3;
    let mut visits = 0;
    let mut samples = Vec::with_capacity(measured);
    let mut correct = true;
    for pass in 0..warmup + measured {
        // Tap registry, both index caches and the submission ledger. Seeding
        // is outside the timer. Production supplies the range matching and
        // eviction traversal. The fixture supplies values instead of COM objects.
        let mut maps = std::array::from_fn::<_, TABLES, _>(|_| initial.clone());
        let mut traversals = 0;
        let now = Instant::now();
        let mut apply = |spans: Spans| {
            for map in &mut maps {
                traversals += 1;
                black_box(invalidate(map, &spans, |&key| key, |_, _, _| {}));
            }
        };
        if enabled {
            let mut pending = Pending::new();
            for &range in black_box(&ranges) {
                let accepted = pending.gather(range);
                debug_assert!(accepted);
            }
            pending.flush(apply);
        } else {
            for &range in black_box(&ranges) {
                apply(Spans::One(range));
            }
        }
        if pass >= warmup {
            samples.push(now.elapsed().as_secs_f64() * 1e3);
            visits = traversals;
        }
        correct &= maps.iter().all(|map| map == &expected);
    }
    let mut outcomes: Vec<_> = expected.into_iter().collect();
    outcomes.sort_unstable();
    let mut digest = blake3::Hasher::new();
    for (va, value) in outcomes {
        digest
            .update(&va.to_le_bytes())
            .update(&value.to_le_bytes());
    }
    let mut result = make_micro_result(
        SuiteId::Raytracing,
        WORKLOAD,
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples,
        RANGES as u64,
        None,
        correct,
        digest.finalize().to_hex().to_string(),
        (!correct).then(|| "RT table eviction differs from the original range union".into()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    result.extra.extend([
        ("batched".into(), enabled.to_string()),
        ("entries_per_registry".into(), entries.to_string()),
        ("ranges_per_batch".into(), RANGES.to_string()),
        ("registry_traversals".into(), visits.to_string()),
        ("production_functions".into(), "crates/victory-gpu/src/hwrt/freed.rs::invalidate,crates/victory-gpu/src/hwrt/freed.rs::Pending::flush".into()),
    ]);
    result
}
