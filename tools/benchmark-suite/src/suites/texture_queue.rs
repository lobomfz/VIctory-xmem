use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::RunCtx;

const WORKLOAD: &str = "textures/stream_queue_policy";

#[cfg(has_texture_queue)]
mod production {
    include!(concat!(env!("OUT_DIR"), "/historical_queue.rs"));
}

#[cfg(not(has_texture_queue))]
pub fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    super::make_unsupported_result(
        SuiteId::Textures,
        WORKLOAD,
        ctx.seed,
        false,
        "revision has no supported texture queue planning methods",
    )
}

#[cfg(has_texture_queue)]
pub fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    use std::{collections::BTreeSet, hint::black_box, time::Instant};

    use crate::{env::current_rss_bytes, suites::make_micro_result};

    let start = Instant::now();
    let (warmup, measured, count) = ctx.micro_counts(4096, 16_384, 50_000);
    let mut queue = production::TextureQueue::default();
    let inputs: Vec<_> = (0..count as u32)
        .map(|slot| {
            let state = slot + (ctx.seed % 1024) as u32;
            let due = 1 + u64::from(state % 977);
            let written = u64::from(state % 11);
            let write = 1 + u64::from(slot);
            queue.set(slot, due, written, write, state);
            (
                due,
                write,
                !state.is_multiple_of(17) && !state.is_multiple_of(23),
            )
        })
        .collect();
    let enabled = queue.budgeted();
    let init_ms = start.elapsed().as_secs_f64() * 1e3;
    let mut samples = Vec::with_capacity(measured);
    let mut digest = blake3::Hasher::new();
    let mut visits = 0usize;
    let mut exhausted = 0usize;
    let mut correct = true;
    const PASSES_PER_SAMPLE: usize = 4;
    let mut batch_elapsed = 0.0;
    for pass in 0..(warmup + measured) * PASSES_PER_SAMPLE {
        let frame = 10 + pass as u64 * 2;
        let (interval, room, spent, expected_limit) = match pass % 4 {
            0 => (16_667, true, 0, 4_000),
            1 => (36_000, true, 3_000, 3_000),
            2 => (16_667, false, 999, 1_000),
            _ => (16_667, false, 1_000, 1_000),
        };
        let capacity = 64;
        let now = Instant::now();
        let (selected, scanned, limit) =
            queue.select(black_box(frame), capacity, enabled, interval, room, spent);
        let elapsed = now.elapsed().as_secs_f64() * 1e3;
        let eligible = inputs
            .iter()
            .filter(|(due, _, available)| *due <= frame && *available)
            .count();
        let blocked = enabled && spent >= expected_limit;
        correct &= limit == enabled.then_some(expected_limit)
            && selected.len() == if blocked { 0 } else { capacity.min(eligible) }
            && scanned <= count
            && scanned >= selected.len()
            && (!blocked || scanned == 0);
        let mut distinct = BTreeSet::new();
        for &(slot, stamp) in &selected {
            correct &= distinct.insert(slot)
                && inputs
                    .get(slot as usize)
                    .is_some_and(|&(due, write, available)| {
                        due <= frame && write == stamp && available
                    });
        }
        batch_elapsed += elapsed;
        if pass / PASSES_PER_SAMPLE >= warmup {
            if (pass + 1).is_multiple_of(PASSES_PER_SAMPLE) {
                samples.push(batch_elapsed);
            }
            digest.update(&(selected.len() as u64).to_le_bytes());
            for (slot, write) in selected {
                digest
                    .update(&slot.to_le_bytes())
                    .update(&write.to_le_bytes());
            }
            visits += scanned;
            exhausted += usize::from(blocked);
        }
        if (pass + 1).is_multiple_of(PASSES_PER_SAMPLE) {
            batch_elapsed = 0.0;
        }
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
        PASSES_PER_SAMPLE as u64,
        None,
        correct,
        digest.finalize().to_hex().to_string(),
        (!correct)
            .then(|| "texture selection or budget admission violated fixture invariants".into()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    result.extra.extend([
        ("resources".into(), count.to_string()),
        ("passes_per_sample".into(), PASSES_PER_SAMPLE.to_string()),
        ("slots_inspected".into(), visits.to_string()),
        ("budgeted".into(), enabled.to_string()),
        ("spent_budget_passes".into(), exhausted.to_string()),
        ("decision_oracle".into(), "due_queue_membership_and_budget".into()),
        ("production_functions".into(), if enabled {
            "crates/victory-gpu/src/descriptor/host.rs::stream_next,crates/victory-gpu/src/draw.rs::texture_stream_micros,crates/victory-gpu/src/draw.rs::texture_stream_spent"
        } else {
            "crates/victory-gpu/src/descriptor/host.rs::scan,crates/victory-gpu/src/descriptor/host.rs::in_order"
        }.into()),
    ]);
    result
}
