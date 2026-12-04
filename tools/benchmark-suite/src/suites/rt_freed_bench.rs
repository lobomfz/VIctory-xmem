use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::RunCtx;

const WORKLOAD: &str = "raytracing/rt_freed_invalidation";
const INDEX_WORKLOADS: [&str; 5] = [
    "raytracing/rt_freed_index_sparse",
    "raytracing/rt_freed_index_dense",
    "raytracing/rt_freed_index_dense_middle",
    "raytracing/rt_freed_index_churn",
    "raytracing/rt_freed_index_empty_overlap",
];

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

#[cfg(not(has_rt_freed_index))]
pub(super) fn index_benches(ctx: &RunCtx<'_>) -> [BenchmarkResult; 5] {
    INDEX_WORKLOADS.map(|name| {
        super::make_unsupported_result(
            SuiteId::Raytracing,
            name,
            ctx.seed,
            false,
            "production RT address index unavailable",
        )
    })
}

#[cfg(has_rt_freed_index)]
pub(super) fn index_benches(ctx: &RunCtx<'_>) -> [BenchmarkResult; 5] {
    use std::{hint::black_box, time::Instant};

    use crate::{env::current_rss_bytes, suites::make_micro_result};
    use freed::{AddressMap, Spans};

    const PAGE: u64 = 65_536;
    const REPLACES: u64 = 256;
    const NEW: u64 = 192;
    enum Work {
        Invalidate(Vec<(u64, u64)>),
        Churn,
        EmptyOverlap,
    }
    let (warmup, measured, entries) = ctx.micro_counts(4096, 12_288, 16_384);
    let entries = entries as u64;
    let indexed = std::env::var("VICTORY_HW_RT_FREED_INDEX").as_deref() == Ok("1");
    let address = |n: u64| (n / 3) * PAGE + (n % 3) * 256;
    let sparse: Vec<_> = (0..16)
        .map(|n| (n * 64 * PAGE, (n * 64 + 4) * PAGE))
        .collect();
    let dense = vec![(0, address(entries / 2))];
    let mid = vec![(address(entries / 4), address(3 * entries / 4))];
    let seed_offset = ctx.seed % (entries - REPLACES);
    let empty_probes: Vec<_> = (seed_offset..seed_offset + 32)
        .map(|n| (address(n) + 1, address(n) + 128))
        .collect();

    [
        (INDEX_WORKLOADS[0], Work::Invalidate(sparse)),
        (INDEX_WORKLOADS[1], Work::Invalidate(dense)),
        (INDEX_WORKLOADS[2], Work::Invalidate(mid)),
        (INDEX_WORKLOADS[3], Work::Churn),
        (INDEX_WORKLOADS[4], Work::EmptyOverlap),
    ]
    .map(|(name, work)| {
        let init = Instant::now();
        let ranges = match &work {
            Work::Invalidate(ranges) => ranges.as_slice(),
            _ => &[],
        };
        let spans = Spans::joined(ranges.to_vec());
        let churn = matches!(work, Work::Churn);
        let expected: Vec<_> = (0..entries + u64::from(churn) * NEW)
            .filter_map(|n| {
                let va = address(n);
                if ranges.iter().any(|&(lo, hi)| lo <= va && va < hi) {
                    return None;
                }
                let changed =
                    churn && (n >= entries || (seed_offset..seed_offset + REPLACES).contains(&n));
                Some((va, n + u64::from(changed)))
            })
            .collect();
        let init_ms = init.elapsed().as_secs_f64() * 1e3;
        let mut samples = Vec::with_capacity(measured);
        let mut correct = true;
        for pass in 0..warmup + measured {
            let mut map = AddressMap::new(indexed);
            for n in 0..entries {
                map.insert(address(n), n);
            }
            let now = Instant::now();
            let mut found = 0;
            match work {
                Work::Churn => {
                    for n in seed_offset..seed_offset + REPLACES {
                        black_box(map.get(&black_box(address(n))));
                        black_box(map.insert(address(n), n + 1));
                    }
                    for n in entries..entries + NEW {
                        black_box(map.insert(address(n), n + 1));
                    }
                }
                Work::Invalidate(_) => {
                    black_box(map.invalidate(black_box(&spans), |_, _, _| {}));
                }
                Work::EmptyOverlap => {
                    for &probe in &empty_probes {
                        found += black_box(map.keys_in(black_box(probe))).len();
                    }
                }
            }
            if pass >= warmup {
                samples.push(now.elapsed().as_secs_f64() * 1e3);
            }
            correct &= found == 0
                && map.len() == expected.len()
                && expected
                    .iter()
                    .all(|(key, value)| map.get(key) == Some(value));
        }
        let mut digest = blake3::Hasher::new();
        for (va, value) in &expected {
            digest
                .update(&va.to_le_bytes())
                .update(&value.to_le_bytes());
        }
        let operations = match work {
            Work::Churn => 2 * REPLACES + NEW,
            Work::Invalidate(_) => ranges.len() as u64,
            Work::EmptyOverlap => empty_probes.len() as u64,
        };
        let mut result = make_micro_result(
            SuiteId::Raytracing,
            name,
            ctx.seed,
            false,
            init_ms,
            0.0,
            warmup,
            samples,
            operations,
            None,
            correct,
            digest.finalize().to_hex().to_string(),
            (!correct)
                .then(|| "RT address map differs from the range and mutation reference".into()),
            None,
            None,
            None,
            None,
            current_rss_bytes(),
            None,
        );
        result.extra.extend([
            ("indexed".into(), indexed.to_string()),
            ("entries_before".into(), entries.to_string()),
            ("entries_after".into(), expected.len().to_string()),
            (
                "production_type".into(),
                "crates/victory-gpu/src/hwrt/freed.rs::AddressMap".into(),
            ),
        ]);
        result
    })
}
