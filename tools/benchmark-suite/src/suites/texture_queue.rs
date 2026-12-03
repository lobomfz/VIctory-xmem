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
    let mut probe = production::TextureQueue::default();
    probe.set(0, 1, 0, 1, 1);
    probe.clear_state();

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
    let indexed = queue.indexed_cursor();
    let init_ms = start.elapsed().as_secs_f64() * 1e3;
    let mut samples = Vec::with_capacity(measured);
    let mut digest = blake3::Hasher::new();
    let mut visits = 0usize;
    let mut exhausted = 0usize;
    let mut zero_due_visits = 0usize;
    let mut false_backlog_avoided = 0usize;
    let mut last_due_sampled = 0usize;
    let mut zero_due_empty_ok = true;
    let mut correct = true;
    const PASSES_PER_SAMPLE: usize = 4;
    let mut batch_elapsed = 0.0;
    for pass in 0..(warmup + measured) * PASSES_PER_SAMPLE {
        let round = pass / PASSES_PER_SAMPLE;
        let (frame, interval, room, spent) = match pass % 4 {
            // Pass 0: sparse due (~1-3% due, testing false backlog avoidance on large slot counts).
            0 => (10 + (round as u64 % 8) * 2, 16_667, true, 0),
            // Pass 1: backlogged queue (>1024 due), exhausted microsecond budget -> early reject.
            1 => (2_000, 36_000, true, 3_000),
            // Pass 2: backlogged queue under tight room (`1_000 us` limit, `999` spent) -> admitted.
            2 => (2_000, 16_667, false, 999),
            // Pass 3: zero-due frame (`frame == 0`, 0 entries due; `DueCursor` visits 0).
            _ => (0, 16_667, true, 0),
        };
        let (due_sampled, _, _) = queue.sample_due_backlog(frame);
        let expected_limit = if !room {
            1_000
        } else if (1..=18_000).contains(&interval) && due_sampled >= 1024 {
            4_000
        } else if due_sampled >= 1024 || interval < 25_000 {
            3_000
        } else {
            2_000
        };
        let capacity = 64;
        let now = Instant::now();
        let (selected, scanned, limit) =
            queue.select(black_box(frame), capacity, enabled, interval, room, spent);
        let elapsed = now.elapsed().as_secs_f64() * 1e3;
        let eligible = if frame == 0 {
            0
        } else {
            inputs
                .iter()
                .filter(|(due, _, available)| *due <= frame && *available)
                .count()
        };
        let blocked = enabled && spent >= expected_limit;
        correct &= limit == enabled.then_some(expected_limit)
            && selected.len() == if blocked { 0 } else { capacity.min(eligible) }
            && scanned <= count
            && scanned >= selected.len()
            && (!blocked || scanned == 0)
            && (!(frame == 0 && indexed && enabled) || scanned == 0);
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
            if frame == 0 {
                zero_due_visits += scanned;
                zero_due_empty_ok &= eligible == 0;
            }
            if pass % 4 == 0 {
                last_due_sampled = due_sampled;
                if indexed && enabled && count >= 1024 && due_sampled < 1024 {
                    false_backlog_avoided += 1;
                }
            }
        }
        if (pass + 1).is_multiple_of(PASSES_PER_SAMPLE) {
            batch_elapsed = 0.0;
        }
    }
    let mut rej_hash = blake3::Hasher::new();
    rej_hash.update(&[u8::from(zero_due_empty_ok)]);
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
    result.workload_version = 2;
    result.extra.extend([
        ("resources".into(), count.to_string()),
        ("passes_per_sample".into(), PASSES_PER_SAMPLE.to_string()),
        ("slots_inspected".into(), visits.to_string()),
        ("budgeted".into(), enabled.to_string()),
        ("indexed_due_cursor".into(), indexed.to_string()),
        ("spent_budget_passes".into(), exhausted.to_string()),
        ("zero_due_visits".into(), zero_due_visits.to_string()),
        (
            "false_backlog_avoided".into(),
            false_backlog_avoided.to_string(),
        ),
        ("due_sampled".into(), last_due_sampled.to_string()),
        ("eligible_cases".into(), "3".into()),
        ("rejected_cases".into(), "1".into()),
        (
            "rejected_digest".into(),
            rej_hash.finalize().to_hex()[..16].to_owned(),
        ),
        (
            "decision_oracle".into(),
            "due_queue_membership_and_budget".into(),
        ),
        (
            "production_functions".into(),
            if enabled && indexed {
                "crates/victory-gpu/src/descriptor/host.rs::stream_next,\
                 crates/victory-gpu/src/descriptor/stream_policy.rs::next_due,\
                 crates/victory-gpu/src/descriptor/stream_policy.rs::sample_due,\
                 crates/victory-gpu/src/descriptor/stream_policy.rs::texture_stream_micros,\
                 crates/victory-gpu/src/descriptor/stream_policy.rs::texture_stream_spent"
            } else if enabled {
                "crates/victory-gpu/src/descriptor/host.rs::stream_next,\
                 crates/victory-gpu/src/draw.rs::texture_stream_micros,\
                 crates/victory-gpu/src/draw.rs::texture_stream_spent"
            } else {
                "crates/victory-gpu/src/descriptor/host.rs::scan,\
                 crates/victory-gpu/src/descriptor/host.rs::in_order"
            }
            .into(),
        ),
    ]);
    result
}
