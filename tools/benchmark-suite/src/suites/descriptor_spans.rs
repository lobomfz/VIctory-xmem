use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::RunCtx;

const WORKLOAD: &str = "descriptors/copy_span_index";

#[cfg(has_span_policy)]
mod production {
    include!(concat!(env!("OUT_DIR"), "/historical_span.rs"));
}

#[cfg(not(has_span_policy))]
pub fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    super::make_unsupported_result(
        SuiteId::Descriptors,
        WORKLOAD,
        ctx.seed,
        false,
        "revision has no supported descriptor span fold",
    )
}

#[cfg(has_span_policy)]
pub fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    use std::{collections::BTreeMap, hint::black_box, time::Instant};

    use crate::{env::current_rss_bytes, suites::make_micro_result};
    use production::{Fixture, Slot, canonical};

    let start = Instant::now();
    let (warmup, measured, count) = ctx.micro_counts(4096, 16_384, 50_000);
    let copies = count / 32;
    let seed = ctx.seed as usize % 809;
    let slots: Vec<Slot> = (0..count)
        .map(|i| {
            let start = ((i / copies) * 4096 + i % 17 * 64) as u64;
            (i % 5 != 0).then_some(((i + seed) % copies, start, start + 64 + (i % 29) as u64))
        })
        .collect();
    let changed: Vec<_> = (0..count)
        .step_by(37)
        .map(|i| {
            let from = (i * 13) as u64;
            let next = (i % 3 != 0).then_some(((i + seed + 5) % copies, from, from + 320));
            (i as u32, next)
        })
        .collect();
    let mut updated = slots.clone();
    for &(slot, range) in &changed {
        updated[slot as usize] = range;
    }

    let reference = |slots: &[Slot]| {
        let mut spans = BTreeMap::<usize, (u64, u64)>::new();
        let mut views = 0;
        for &(host_copy, from, end) in slots.iter().flatten() {
            let entry = spans.entry(host_copy).or_insert((u64::MAX, 0));
            *entry = (entry.0.min(from), entry.1.max(end));
            views += 1;
        }
        (
            spans
                .into_iter()
                .map(|(copy, (from, to))| (copy, from, to))
                .collect(),
            views,
        )
    };
    let original = reference(&slots);
    let modified = reference(&updated);
    let mut fixture = Fixture::new(copies);
    for (slot, &range) in slots.iter().enumerate() {
        fixture.update(slot as u32, range);
    }
    let indexed = fixture.indexed();
    let mut correct = canonical(fixture.plan()) == original && fixture.indexed() == indexed;
    let init_ms = start.elapsed().as_secs_f64() * 1e3;
    let mut samples = Vec::with_capacity(measured);
    for pass in 0..warmup + measured {
        let insert = pass.is_multiple_of(2);
        let now = Instant::now();
        for &(slot, replacement) in black_box(&changed) {
            fixture.update(
                slot,
                if insert {
                    replacement
                } else {
                    slots[slot as usize]
                },
            );
        }
        let spans = fixture.plan();
        let elapsed = now.elapsed().as_secs_f64() * 1e3;
        if pass >= warmup {
            samples.push(elapsed);
        }
        correct &= &canonical(spans) == if insert { &modified } else { &original };
        correct &= fixture.indexed() == indexed;
    }
    let mut digest = blake3::Hasher::new();
    for (spans, views) in [original, modified] {
        digest.update(&views.to_le_bytes());
        for (copy, from, end) in spans {
            digest
                .update(&(copy as u64).to_le_bytes())
                .update(&from.to_le_bytes())
                .update(&end.to_le_bytes());
        }
    }
    let mut result = make_micro_result(
        SuiteId::Descriptors,
        WORKLOAD,
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples,
        1,
        None,
        correct,
        digest.finalize().to_hex().to_string(),
        (!correct).then(|| "incremental copy spans differ from the reference or fell back".into()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    result.extra.extend([
        ("heap_slots".into(), count.to_string()),
        ("updates_per_pass".into(), changed.len().to_string()),
        ("indexed".into(), indexed.to_string()),
        ("production_functions".into(), if indexed {
                    "crates/victory-gpu/src/draw.rs::set,crates/victory-gpu/src/draw.rs::remember_buffer_range,crates/victory-gpu/src/draw.rs::replace,crates/victory-gpu/src/draw.rs::ordered"
        } else {
            "crates/victory-gpu/src/draw.rs::set,crates/victory-gpu/src/draw.rs::ranges"
        }.into()),
    ]);
    result
}
