use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::RunCtx;

const WORKLOAD: &str = "raytracing/rt_freed_invalidation";
const INDEX_WORKLOADS: [&str; 12] = [
    "raytracing/rt_freed_index_sparse",
    "raytracing/rt_freed_index_dense",
    "raytracing/rt_freed_index_dense_middle",
    "raytracing/rt_freed_index_churn",
    "raytracing/rt_freed_index_empty_overlap",
    "raytracing/rt_freed_index_scattered_churn",
    "raytracing/rt_freed_index_dense_disjoint",
    "raytracing/rt_freed_index_dense_refill",
    "raytracing/rt_freed_index_dense_aliased",
    "raytracing/rt_freed_index_dense_aliased_refill",
    "raytracing/rt_freed_index_phased_churn",
    "raytracing/rt_freed_index_iteration",
];
const GATE_WORKLOADS: [&str; 3] = [
    "raytracing/rt_freed_gate_quiet",
    "raytracing/rt_freed_gate_contended",
    "raytracing/rt_freed_gate_pending",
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
fn switch_on(name: &str) -> bool {
    let value = std::env::var_os(name);
    #[cfg(has_rt_freed_defaults)]
    return freed::enabled(value.as_deref());
    #[cfg(not(has_rt_freed_defaults))]
    return value.as_deref().is_some_and(|value| value != "0");
}

#[cfg(has_rt_freed_gate)]
use freed::Gate;

#[cfg(all(has_rt_freed_batch, not(has_rt_freed_gate)))]
use historical_gate::Gate;

// Keep the mutex placement used by the historical production call sites.
#[cfg(all(has_rt_freed_batch, not(has_rt_freed_gate)))]
mod historical_gate {
    use super::freed::{Pending, Span, Spans};
    use std::sync::{Mutex, MutexGuard};

    pub(super) struct Gate(Mutex<Pending>);

    impl Gate {
        pub(super) fn new() -> Self {
            Self(Mutex::new(Pending::new()))
        }

        fn pending(&self) -> MutexGuard<'_, Pending> {
            self.0.lock().unwrap_or_else(|e| e.into_inner())
        }

        pub(super) fn gather(&self, span: Span) -> bool {
            self.pending().gather(span)
        }

        pub(super) fn enter(&self, apply: impl FnOnce(Spans, &[Span])) -> Activity<'_> {
            self.pending().enter(|spans| apply(spans, &[]));
            Activity(self)
        }

        pub(super) fn flush(&self, apply: impl FnOnce(Spans, &[Span])) {
            self.pending().flush(|spans| apply(spans, &[]));
        }
    }

    pub(super) struct Activity<'a>(&'a Gate);

    impl Drop for Activity<'_> {
        fn drop(&mut self) {
            self.0.pending().leave();
        }
    }
}

#[cfg(has_rt_freed_batch)]
pub(super) fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    use std::{collections::HashMap, hint::black_box, time::Instant};

    use crate::{env::current_rss_bytes, suites::make_micro_result};
    use freed::{Spans, invalidate};

    const PAGE: u64 = 65_536;
    const TABLES: usize = 4;
    const RANGES: usize = 64;
    let (warmup, measured, entries) = ctx.micro_counts(4096, 12_288, 16_384);
    let init = Instant::now();
    let enabled = switch_on("VICTORY_HW_RT_FREED_GATHERED");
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
    let gate = Gate::new();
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
            for &range in black_box(&ranges) {
                let accepted = gate.gather(range);
                debug_assert!(accepted);
            }
            gate.flush(|spans, _| apply(spans));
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
        (
            "production_functions".into(),
            "crates/victory-gpu/src/hwrt/freed.rs::invalidate and the revision's free queue".into(),
        ),
    ]);
    result
}

#[cfg(not(has_rt_freed_index))]
pub(super) fn index_benches(ctx: &RunCtx<'_>) -> [BenchmarkResult; 12] {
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

#[cfg(not(has_rt_freed_batch))]
pub(super) fn gate_benches(ctx: &RunCtx<'_>) -> [BenchmarkResult; 3] {
    GATE_WORKLOADS.map(|name| {
        super::make_unsupported_result(
            SuiteId::Raytracing,
            name,
            ctx.seed,
            false,
            "production RT free gate unavailable",
        )
    })
}

#[cfg(has_rt_freed_batch)]
pub(super) fn gate_benches(ctx: &RunCtx<'_>) -> [BenchmarkResult; 3] {
    use std::{hint::black_box, sync::Barrier, thread, time::Instant};

    use crate::{env::current_rss_bytes, suites::make_micro_result};

    const ENTERS: usize = 8192;
    const GROUPS: usize = 1024;
    let (warmup, measured, _) = ctx.micro_counts(0, 0, 0);
    GATE_WORKLOADS.map(|name| {
        let gate = Gate::new();
        let no_pending = |_, _: &[freed::Span]| panic!("unexpected batch in idle gate");
        let quiet = || {
            for _ in 0..ENTERS {
                let active = gate.enter(no_pending);
                black_box(&active);
            }
        };
        let mut samples = Vec::with_capacity(measured);
        let mut valid = true;
        let contended = name == GATE_WORKLOADS[1];
        let pending = name == GATE_WORKLOADS[2];
        for pass in 0..warmup + measured {
            let elapsed = if contended {
                let barrier = Barrier::new(2);
                thread::scope(|scope| {
                    scope.spawn(|| {
                        barrier.wait();
                        barrier.wait();
                        quiet();
                        barrier.wait();
                    });
                    barrier.wait();
                    let start = Instant::now();
                    barrier.wait();
                    quiet();
                    barrier.wait();
                    start.elapsed()
                })
            } else if pending {
                let start = Instant::now();
                let mut flushed = 0;
                for n in 0..GROUPS as u64 {
                    for j in 0..4 {
                        valid &= gate.gather(black_box((8 * n + j, 8 * n + j + 1)));
                    }
                    let active = gate.enter(|spans, _| {
                        flushed +=
                            usize::from(spans.containing(8 * n + 3) == Some((8 * n, 8 * n + 4)));
                    });
                    black_box(&active);
                }
                valid &= flushed == GROUPS;
                start.elapsed()
            } else {
                let start = Instant::now();
                quiet();
                start.elapsed()
            };
            if pass >= warmup {
                samples.push(elapsed.as_secs_f64() * 1e3);
            }
        }
        let count = if pending {
            GROUPS
        } else {
            ENTERS * (1 + usize::from(contended))
        };
        let mut result = make_micro_result(
            SuiteId::Raytracing,
            name,
            ctx.seed,
            false,
            0.0,
            0.0,
            warmup,
            samples,
            count as u64,
            None,
            valid,
            blake3::hash(&(count as u64).to_le_bytes())
                .to_hex()
                .to_string(),
            (!valid).then(|| "RT gate lost or misordered a batch".into()),
            None,
            None,
            None,
            None,
            current_rss_bytes(),
            None,
        );
        result.extra.insert(
            "coordination".into(),
            if cfg!(has_rt_freed_gate) {
                "atomic"
            } else {
                "mutex"
            }
            .into(),
        );
        result
    })
}

#[cfg(has_rt_freed_index)]
pub(super) fn index_benches(ctx: &RunCtx<'_>) -> [BenchmarkResult; 12] {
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
        ScatteredChurn,
        Refill(Vec<(u64, u64)>),
        Aliased(Vec<(u64, u64)>),
        AliasedRefill(Vec<(u64, u64)>),
        PhasedChurn,
        Iteration,
    }
    let (warmup, measured, entries) = ctx.micro_counts(4096, 12_288, 16_384);
    let entries = entries as u64;
    let indexed = switch_on("VICTORY_HW_RT_FREED_INDEX");
    let address = |n: u64| (n / 3) * PAGE + (n % 3) * 256;
    let sparse: Vec<_> = (0..16)
        .map(|n| (n * 64 * PAGE, (n * 64 + 4) * PAGE))
        .collect();
    let dense = vec![(0, address(entries / 2))];
    let mid = vec![(address(entries / 4), address(3 * entries / 4))];
    let disjoint: Vec<_> = (0..16)
        .map(|i| {
            (
                address(i * entries / 16),
                address((2 * i + 1) * entries / 32),
            )
        })
        .collect();
    // Blocks repeat their shard slot across a wide address space. The
    // stride is odd so successive blocks visit every slot in one cycle.
    let wide_address = |n: u64| (n / 3) * 65 * (1 << 20) + (n % 3) * 256;
    let aliased = vec![(wide_address(entries / 4), wide_address(3 * entries / 4))];
    let seed_offset = ctx.seed % (entries - REPLACES);
    let empty_probes: Vec<_> = (seed_offset..seed_offset + 32)
        .map(|n| (address(n) + 1, address(n) + 128))
        .collect();

    [
        (INDEX_WORKLOADS[0], Work::Invalidate(sparse)),
        (INDEX_WORKLOADS[1], Work::Invalidate(dense)),
        (INDEX_WORKLOADS[2], Work::Invalidate(mid.clone())),
        (INDEX_WORKLOADS[3], Work::Churn),
        (INDEX_WORKLOADS[4], Work::EmptyOverlap),
        (INDEX_WORKLOADS[5], Work::ScatteredChurn),
        (INDEX_WORKLOADS[6], Work::Invalidate(disjoint)),
        (INDEX_WORKLOADS[7], Work::Refill(mid)),
        (INDEX_WORKLOADS[8], Work::Aliased(aliased.clone())),
        (INDEX_WORKLOADS[9], Work::AliasedRefill(aliased)),
        (INDEX_WORKLOADS[10], Work::PhasedChurn),
        (INDEX_WORKLOADS[11], Work::Iteration),
    ]
    .map(|(name, work)| {
        let init = Instant::now();
        let address = |n: u64| {
            if matches!(work, Work::PhasedChurn) && n >= 256 {
                (1 << 40) + (((n * 104_729) & ((1 << 20) - 1)) << 20)
            } else if matches!(work, Work::ScatteredChurn) {
                // Distinct blocks in non-monotone order, with frequent
                // singleton buckets. Bound the virtual address to 40 bits.
                ((n * 104_729) & ((1 << 20) - 1)) << 20
            } else if matches!(work, Work::Aliased(_) | Work::AliasedRefill(_)) {
                wide_address(n)
            } else {
                address(n)
            }
        };
        let ranges = match &work {
            Work::Invalidate(ranges)
            | Work::Refill(ranges)
            | Work::Aliased(ranges)
            | Work::AliasedRefill(ranges) => ranges.as_slice(),
            _ => &[],
        };
        let spans = Spans::joined(ranges.to_vec());
        let churn = matches!(work, Work::Churn | Work::ScatteredChurn | Work::PhasedChurn);
        let refill = matches!(work, Work::Refill(_) | Work::AliasedRefill(_));
        let refilled = entries / 4..entries / 4 + NEW;
        let expected_removed_sum: u64 = (entries / 4..3 * entries / 4).sum();
        let expected: Vec<_> = (0..entries + u64::from(churn) * NEW)
            .filter_map(|n| {
                let va = address(n);
                if refill && refilled.contains(&n) {
                    return Some((va, n + 1));
                }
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
            let mut iteration_sum = 0;
            match work {
                Work::Churn | Work::ScatteredChurn | Work::PhasedChurn => {
                    for n in seed_offset..seed_offset + REPLACES {
                        black_box(map.get(&black_box(address(n))));
                        black_box(map.insert(address(n), n + 1));
                    }
                    for n in entries..entries + NEW {
                        black_box(map.insert(address(n), n + 1));
                    }
                }
                Work::Invalidate(_) | Work::Aliased(_) => {
                    black_box(map.invalidate(black_box(&spans), |_, _, _| {}));
                }
                Work::Refill(_) | Work::AliasedRefill(_) => {
                    let mut sum = 0;
                    let removed = map.invalidate(black_box(&spans), |_, value, _| sum += *value);
                    correct &= removed as u64 == entries / 2 && sum == expected_removed_sum;
                    for n in refilled.clone() {
                        black_box(map.insert(address(n), n + 1));
                    }
                    for n in seed_offset..seed_offset + REPLACES {
                        black_box(map.get(&black_box(address(n))));
                    }
                }
                Work::EmptyOverlap => {
                    for &probe in &empty_probes {
                        found += black_box(map.keys_in(black_box(probe))).len();
                    }
                }
                Work::Iteration => {
                    let mut sum = 0u64;
                    let visit = |&key, &value| {
                        sum = sum.wrapping_add(black_box(key ^ value));
                    };
                    #[cfg(has_rt_freed_visit)]
                    map.visit(visit);
                    #[cfg(not(has_rt_freed_visit))]
                    {
                        let mut visit = visit;
                        map.iter().for_each(|(key, value)| visit(key, value));
                    }
                    iteration_sum = sum;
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
            if matches!(work, Work::Iteration) {
                correct &= iteration_sum
                    == expected
                        .iter()
                        .fold(0u64, |sum, &(key, value)| sum.wrapping_add(key ^ value));
            }
        }
        let mut digest = blake3::Hasher::new();
        for (va, value) in &expected {
            digest
                .update(&va.to_le_bytes())
                .update(&value.to_le_bytes());
        }
        let operations = match work {
            Work::Churn | Work::ScatteredChurn | Work::PhasedChurn => 2 * REPLACES + NEW,
            Work::Invalidate(_) | Work::Aliased(_) => ranges.len() as u64,
            Work::Refill(_) | Work::AliasedRefill(_) => 1 + REPLACES + NEW,
            Work::EmptyOverlap => empty_probes.len() as u64,
            Work::Iteration => entries,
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
