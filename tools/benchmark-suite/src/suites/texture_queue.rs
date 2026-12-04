use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::RunCtx;

const WORKLOAD: &str = "textures/stream_queue_policy";
const LIFECYCLE_WORKLOAD: &str = "textures/stream_queue_lifecycle";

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

#[cfg(not(has_texture_queue))]
pub fn bench_lifecycle(ctx: &RunCtx<'_>) -> BenchmarkResult {
    super::make_unsupported_result(
        SuiteId::Textures,
        LIFECYCLE_WORKLOAD,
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

#[cfg(has_texture_queue)]
pub fn bench_lifecycle(ctx: &RunCtx<'_>) -> BenchmarkResult {
    use std::collections::{BTreeMap, BTreeSet};
    use std::hint::black_box;
    use std::time::Instant;

    use crate::{env::current_rss_bytes, suites::make_micro_result};

    let init_t = Instant::now();
    let (warmup, measured, backlog) = ctx.micro_counts(2048, 4096, 8192);
    let mut probe = production::TextureQueue::default();
    let enabled = probe.budgeted();
    let indexed = probe.indexed_cursor();
    probe.clear_state();
    let init_ms = init_t.elapsed().as_secs_f64() * 1e3;

    let mut samples = Vec::with_capacity(measured);
    let mut digest = blake3::Hasher::new();
    let mut correct = true;
    let mut total_completed = 0usize;
    let mut total_deferred_frames = 0usize;
    let mut total_mutations = 0usize;
    let mut total_visits = 0usize;
    let mut last_burst_in_2 = 0usize;
    let mut last_skipped_delay = 0usize;
    let mut last_backlog_drained = 0usize;
    let mut rejected_never_selected = true;
    let mut ops_per_iter = 0u64;

    const START_FRAME: u64 = 50;
    const EPISODE_FRAMES: u64 = 32;

    for pass in 0..warmup + measured {
        let mut queue = production::TextureQueue::default();
        let mut oracle: BTreeMap<u32, (u64, u64, bool, bool)> = BTreeMap::new();
        let mut next_write = 1u64;
        let mut pass_mutations = 0usize;
        let mut pass_visits = 0usize;
        let mut pass_completed = 0usize;
        let mut pass_deferred_frames = 0usize;
        let mut burst_in_2 = 0usize;
        let mut skipped_fresh_delay: Option<usize> = None;
        let mut backlog_drained = 0usize;

        let t = Instant::now();
        // 1. Populate initial backlog + active/held + future/rejected boundary slot.
        for slot in 0..backlog as u32 {
            let state = slot.wrapping_add((ctx.seed % 1024) as u32);
            let future = state.is_multiple_of(8);
            let due = if future { 500 } else { 1 };
            let written = 1;
            let write = next_write;
            next_write += 1;
            let active = state.is_multiple_of(17);
            let held = state.is_multiple_of(23);
            queue.upsert(slot, due, written, write, 0, active, held, enabled);
            oracle.insert(slot, (due, write, active, held));
            pass_mutations += 1;
        }
        let rejected_slot = backlog as u32 + 500;
        queue.upsert(rejected_slot, 9999, 50, next_write, 0, false, true, enabled);
        oracle.insert(rejected_slot, (9999, next_write, false, true));
        next_write += 1;
        pass_mutations += 1;

        let skipped_fresh_slot = backlog as u32 + 2;
        let burst_start_slot = backlog as u32 + 10;
        let mut next_dynamic_slot = backlog as u32 + 30;

        for offset in 0..EPISODE_FRAMES {
            let frame = START_FRAME + offset;
            // Deterministic scenario injections:
            match offset {
                0 => {
                    // Single fresh arrival amidst large backlog.
                    let s = backlog as u32 + 1;
                    queue.upsert(s, frame, frame, next_write, 0, false, false, enabled);
                    oracle.insert(s, (frame, next_write, false, false));
                    next_write += 1;
                    pass_mutations += 1;
                }
                1 => {
                    // Arrival immediately before a budget-exhausted skipped pass.
                    queue.upsert(
                        skipped_fresh_slot,
                        frame,
                        frame,
                        next_write,
                        0,
                        false,
                        false,
                        enabled,
                    );
                    oracle.insert(skipped_fresh_slot, (frame, next_write, false, false));
                    next_write += 1;
                    pass_mutations += 1;
                }
                4 => {}
                5 => {
                    // Burst of 10 simultaneous fresh arrivals.
                    for k in 0..10u32 {
                        let s = burst_start_slot + k;
                        queue.upsert(s, frame, frame, next_write, 0, false, false, enabled);
                        oracle.insert(s, (frame, next_write, false, false));
                        next_write += 1;
                        pass_mutations += 1;
                    }
                }
                _ if offset >= 6 => {
                    // Continuous incoming writes (4/frame).
                    for _ in 0..4 {
                        let s = next_dynamic_slot;
                        next_dynamic_slot += 1;
                        queue.upsert(s, frame, frame, next_write, 0, false, false, enabled);
                        oracle.insert(s, (frame, next_write, false, false));
                        next_write += 1;
                        pass_mutations += 1;
                    }
                    // Rewrite 2 overdue slots (tests effective readiness updates).
                    for r in 0..2u32 {
                        let candidate = ((offset as u32) * 31 + r * 7) % (backlog as u32);
                        if let Some(entry) = oracle.get_mut(&candidate) {
                            let new_due = if r == 0 { frame } else { frame + 1 };
                            queue.upsert(candidate, new_due, frame, next_write, 0, false, false, enabled);
                            *entry = (new_due, next_write, false, false);
                            next_write += 1;
                            pass_mutations += 1;
                        }
                    }
                    // Toggle active on 2 slots and unhold 1 slot.
                    for a in 0..2u32 {
                        let s = ((offset as u32) * 17 + a) % (backlog as u32);
                        if let Some(entry) = oracle.get_mut(&s) {
                            entry.2 = a == 0;
                            queue.set_active(s, a == 0);
                        }
                    }
                    let unhold = ((offset as u32) * 23) % (backlog as u32);
                    if let Some(&(due, _, active, true)) = oracle.get(&unhold) {
                        queue.upsert(unhold, due, frame, next_write, 0, active, false, enabled);
                        oracle.insert(unhold, (due, next_write, active, false));
                        next_write += 1;
                        pass_mutations += 1;
                    }
                }
                _ => {}
            }

            let (due_sample, _, _) = queue.sample_due_backlog(frame);
            let (interval, room, spent, cap) = match offset {
                // Frames 51..=53 (`offset == 1..=3`): exhausted budget triggers 3 consecutive deferred passes.
                1..=3 => (36_000, true, 4_000, 8),
                // Burst frames 55-56 (`offset == 5 | 6`): generous cap so 10-burst & backlog both run.
                5 | 6 => (16_667, true, 0, 12),
                // Periodic tight/spent passes.
                _ if offset % 6 == 0 => (16_667, false, 1_000, 10),
                _ if offset % 3 == 0 => (16_667, false, 500, 8),
                _ => (16_667, true, 0, 10),
            };
            let expected_limit = if !room {
                1_000
            } else if (1..=18_000).contains(&interval) && due_sample >= 1024 {
                4_000
            } else if due_sample >= 1024 || interval < 25_000 {
                3_000
            } else {
                2_000
            };

            let (selected, scanned, limit) =
                queue.select(black_box(frame), cap, enabled, interval, room, spent);
            pass_visits += scanned;
            let blocked = enabled && spent >= expected_limit;
            if blocked || selected.is_empty() {
                pass_deferred_frames += 1;
            }
            correct &= limit == enabled.then_some(expected_limit)
                && scanned >= selected.len()
                && (!blocked || scanned == 0);

            let mut distinct = BTreeSet::new();
            for &(slot, stamp) in &selected {
                correct &= slot != rejected_slot;
                rejected_never_selected &= slot != rejected_slot;
                correct &= distinct.insert(slot)
                    && oracle.get(&slot).is_some_and(|&(due, write, active, held)| {
                        due <= frame && write == stamp && !active && !held
                    });
                if slot == skipped_fresh_slot && skipped_fresh_delay.is_none() {
                    skipped_fresh_delay = Some(offset.saturating_sub(4) as usize);
                }
                if (offset == 5 || offset == 6)
                    && (burst_start_slot..burst_start_slot + 10).contains(&slot)
                {
                    burst_in_2 += 1;
                }
                if (slot as usize) < backlog {
                    backlog_drained += 1;
                }
                queue.remove(slot, enabled);
                oracle.remove(&slot);
                pass_mutations += 1;
                pass_completed += 1;
            }
            if pass >= warmup && offset == EPISODE_FRAMES - 1 {
                digest.update(&(pass_completed as u64).to_le_bytes());
                digest.update(&(backlog_drained as u64).to_le_bytes());
            }
        }
        let elapsed = t.elapsed().as_secs_f64() * 1e3;
        ops_per_iter = (pass_mutations + pass_completed) as u64;

        if pass >= warmup {
            samples.push(elapsed);
            total_completed += pass_completed;
            total_deferred_frames += pass_deferred_frames;
            total_mutations += pass_mutations;
            total_visits += pass_visits;
            last_burst_in_2 = burst_in_2;
            last_skipped_delay = skipped_fresh_delay.unwrap_or(EPISODE_FRAMES as usize);
            last_backlog_drained = backlog_drained;
        }
    }

    let mut rej_hash = blake3::Hasher::new();
    rej_hash.update(&[u8::from(rejected_never_selected)]);
    let mut result = make_micro_result(
        SuiteId::Textures,
        LIFECYCLE_WORKLOAD,
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples,
        ops_per_iter.max(1),
        None,
        correct,
        digest.finalize().to_hex()[..16].to_owned(),
        (!correct)
            .then(|| "multi-frame texture queue lifecycle violated oracle invariants".into()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    result.extra.extend([
        ("resources".into(), backlog.to_string()),
        ("budgeted".into(), enabled.to_string()),
        ("indexed_due_cursor".into(), indexed.to_string()),
        ("slots_inspected".into(), total_visits.to_string()),
        ("index_mutations".into(), total_mutations.to_string()),
        ("completed_uploads".into(), total_completed.to_string()),
        ("deferred_frames".into(), total_deferred_frames.to_string()),
        (
            "fresh_burst_within_2_frames".into(),
            last_burst_in_2.to_string(),
        ),
        (
            "skipped_pass_fresh_delay".into(),
            last_skipped_delay.to_string(),
        ),
        (
            "oldest_backlog_drained".into(),
            last_backlog_drained.to_string(),
        ),
        ("eligible_cases".into(), total_completed.to_string()),
        ("rejected_cases".into(), "1".into()),
        (
            "rejected_digest".into(),
            rej_hash.finalize().to_hex()[..16].to_owned(),
        ),
        ("decision_oracle".into(), "due_queue_lifecycle_fairness".into()),
        (
            "production_functions".into(),
            if enabled && indexed {
                "crates/victory-gpu/src/descriptor/host.rs::stream_next,\
                 crates/victory-gpu/src/descriptor/stream_policy.rs::next_due,\
                 crates/victory-gpu/src/descriptor/stream_policy.rs::next_recent,\
                 crates/victory-gpu/src/descriptor/stream_policy.rs::update,\
                 crates/victory-gpu/src/descriptor/stream_policy.rs::sample_due"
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
