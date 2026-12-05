use std::collections::BTreeSet;
use std::hint::black_box;
use std::time::Instant;

use crate::env::current_rss_bytes;
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_micro_result};

const WORKLOAD: &str = "sync/write_watch_asking_ranges";

#[cfg(has_asking_ranges)]
#[path = "../../../../crates/victory-gpu/src/watch/asking_ranges.rs"]
#[allow(dead_code)]
mod asking_ranges;

#[cfg(not(has_asking_ranges))]
mod legacy {
    use std::ops::Range;

    pub(crate) struct AskingRanges(Vec<(usize, usize)>);

    impl AskingRanges {
        pub(crate) const fn new() -> Self {
            Self(Vec::new())
        }

        pub(crate) fn overlaps_range(&self, first: usize, last: usize) -> bool {
            first < last && self.0.iter().any(|&(a, b)| a < last && first < b)
        }

        pub(crate) fn insert_range(&mut self, first: usize, last: usize) {
            if first < last {
                self.0.push((first, last));
            }
        }

        pub(crate) fn remove_range(&mut self, first: usize, last: usize) {
            if let Some(i) = self.0.iter().position(|&r| r == (first, last)) {
                self.0.swap_remove(i);
            }
        }

        pub(crate) fn normalize_batch(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
            ranges.retain(|&(a, b)| a < b);
            ranges.sort_unstable();
            let mut union: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
            for (first, last) in ranges {
                if let Some((_, end)) = union.last_mut()
                    && first <= *end
                {
                    *end = (*end).max(last);
                } else {
                    union.push((first, last));
                }
            }
            union
        }

        pub(crate) fn overlaps_batch(&self, batch: &[(usize, usize)]) -> bool {
            batch.iter().any(|&(a, b)| self.overlaps_range(a, b))
        }

        pub(crate) fn insert_batch(&mut self, batch: &[(usize, usize)]) {
            for &(a, b) in batch {
                self.insert_range(a, b);
            }
        }

        pub(crate) fn remove_batch(&mut self, batch: &[(usize, usize)]) {
            for &(a, b) in batch {
                self.remove_range(a, b);
            }
        }
    }

    pub(crate) fn build_ahead_runs(
        pieces: &[(usize, usize)],
        gap: usize,
        max_span: usize,
    ) -> Vec<(Range<usize>, (usize, usize))> {
        let mut sorted = pieces.to_vec();
        sorted.sort_unstable();
        let mut runs = Vec::new();
        let mut cur_start = 0usize;
        let mut cur_end = 0usize;
        let mut idx_start = 0usize;
        for (i, &(a, b)) in sorted.iter().enumerate() {
            if a >= b {
                continue;
            }
            if cur_end == 0 {
                idx_start = i;
                cur_start = a;
                cur_end = b;
            } else if a <= cur_end.saturating_add(gap) && b.saturating_sub(cur_start) <= max_span {
                cur_end = cur_end.max(b);
            } else {
                runs.push((idx_start..i, (cur_start, cur_end)));
                idx_start = i;
                cur_start = a;
                cur_end = b;
            }
        }
        if cur_end > cur_start {
            runs.push((idx_start..sorted.len(), (cur_start, cur_end)));
        }
        runs
    }
}

#[cfg(has_asking_ranges)]
use asking_ranges::{AskingRanges, build_ahead_runs};
#[cfg(not(has_asking_ranges))]
use legacy::{AskingRanges, build_ahead_runs};

fn reference_overlaps(held: &[(usize, usize)], first: usize, last: usize) -> bool {
    first < last && held.iter().any(|&(a, b)| a < last && first < b)
}

pub fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let scoped = cfg!(has_asking_ranges)
        && std::env::var_os("VICTORY_ASK_AHEAD_SCOPED").is_some_and(|v| v == "1");
    let (warmup, measured, held_count) = ctx.micro_counts(64, 128, 256);

    let seed_off = (ctx.seed % 16) as usize;
    let initial_held: Vec<(usize, usize)> = (0..held_count)
        .map(|i| {
            let start = seed_off + i * 32;
            (start, start + 12)
        })
        .collect();
    let queries: Vec<(usize, usize)> = (0..held_count * 2)
        .map(|i| {
            if i % 3 == 0 {
                // Disjoint gap between held ranges.
                let start = seed_off + (i / 3) * 32 + 16;
                (start, start + 8)
            } else if i % 3 == 1 {
                // Past-tail miss.
                let start = seed_off + held_count * 32 + 64 + i;
                (start, start + 4)
            } else {
                // Exact overlap on one held interval.
                let start = seed_off + (i % held_count) * 32 + 4;
                (start, start + 4)
            }
        })
        .collect();

    let ahead_pieces: Vec<(usize, usize)> = (0..64)
        .map(|i| {
            let base = 100_000 + i * 24;
            (base, base + 8)
        })
        .collect();
    let batch_a: Vec<(usize, usize)> = (0..16)
        .map(|i| {
            let base = 200_000 + i * 64;
            (base, base + 16)
        })
        .collect();
    let batch_b: Vec<(usize, usize)> = (0..16)
        .map(|i| {
            let base = 200_000 + i * 64 + 24;
            (base, base + 16)
        })
        .collect();

    let expected_hits: Vec<bool> = queries
        .iter()
        .map(|&(a, b)| reference_overlaps(&initial_held, a, b))
        .collect();
    let expected_runs = build_ahead_runs(&ahead_pieces, 16, 4096);
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    let mut samples_ms = Vec::with_capacity(measured);
    let mut correctness_ok = true;
    let mut digest = blake3::Hasher::new();
    let mut total_blocks = 0u64;
    let mut normalized_batches = 0u64;
    let mut ahead_runs_total = 0u64;

    for pass in 0..warmup + measured {
        let t = Instant::now();
        let mut ranges = AskingRanges::new();
        for &(a, b) in &initial_held {
            ranges.insert_range(a, b);
        }
        let mut hits = 0usize;
        for (idx, &(a, b)) in queries.iter().enumerate() {
            let overlap = ranges.overlaps_range(black_box(a), black_box(b));
            correctness_ok &= overlap == expected_hits[idx];
            hits += usize::from(overlap);
        }

        let runs = build_ahead_runs(black_box(&ahead_pieces), 16, 4096);
        correctness_ok &= runs.len() == expected_runs.len();

        let (norm_a, norm_b) = if scoped {
            (
                AskingRanges::normalize_batch(black_box(batch_a.clone())),
                AskingRanges::normalize_batch(black_box(batch_b.clone())),
            )
        } else {
            // Legacy whole-address-space `hold_all`: (0, usize::MAX).
            (vec![(0, usize::MAX)], vec![(0, usize::MAX)])
        };
        let mut disjoint_blocks = 0usize;
        if ranges.overlaps_batch(&norm_a) {
            disjoint_blocks += 1;
        }
        ranges.insert_batch(&norm_a);
        // Thread B tries concurrent disjoint batch: blocked only if global hold_all `(0, MAX)`.
        if ranges.overlaps_batch(&norm_b) {
            disjoint_blocks += 1;
        } else {
            ranges.insert_batch(&norm_b);
            ranges.remove_batch(&norm_b);
        }
        ranges.remove_batch(&norm_a);
        for &(a, b) in &initial_held {
            ranges.remove_range(a, b);
        }
        correctness_ok &= !ranges.overlaps_range(0, usize::MAX);
        let elapsed = t.elapsed().as_secs_f64() * 1000.0;

        if pass >= warmup {
            samples_ms.push(elapsed);
            total_blocks += disjoint_blocks as u64;
            normalized_batches += 2;
            ahead_runs_total += runs.len() as u64;
            digest.update(&(hits as u64).to_le_bytes());
            digest.update(&(runs.len() as u64).to_le_bytes());
        }
    }

    // Rejected overlapping check: overlap with held range must be rejected uniformly.
    let mut rejected = AskingRanges::new();
    rejected.insert_range(64, 128);
    let overlap_rejected = rejected.overlaps_range(96, 160);
    correctness_ok &= overlap_rejected;
    let mut rej_hash = blake3::Hasher::new();
    rej_hash.update(&[u8::from(overlap_rejected)]);

    let unique_expected = initial_held
        .iter()
        .map(|&(a, _)| a)
        .collect::<BTreeSet<_>>()
        .len();
    correctness_ok &= unique_expected == initial_held.len();

    let mut res = make_micro_result(
        SuiteId::Sync,
        WORKLOAD,
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples_ms,
        (queries.len() + ahead_pieces.len() + held_count * 2) as u64,
        None,
        correctness_ok,
        digest.finalize().to_hex()[..16].to_owned(),
        (!correctness_ok).then(|| "AskingRanges overlap or parity check failed".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    res.extra.extend([
        (
            "has_asking_ranges".into(),
            cfg!(has_asking_ranges).to_string(),
        ),
        ("scoped_ahead_enabled".into(), scoped.to_string()),
        ("disjoint_blocks".into(), total_blocks.to_string()),
        ("batch_normalized".into(), normalized_batches.to_string()),
        ("ahead_runs_built".into(), ahead_runs_total.to_string()),
        ("eligible_cases".into(), queries.len().to_string()),
        ("rejected_cases".into(), "1".into()),
        (
            "rejected_digest".into(),
            rej_hash.finalize().to_hex()[..16].to_owned(),
        ),
        (
            "decision_oracle".into(),
            "write_watch_interval_disjointness".into(),
        ),
        (
            "production_functions".into(),
            if cfg!(has_asking_ranges) {
                "crates/victory-gpu/src/watch/asking_ranges.rs::overlaps_range,\
                 crates/victory-gpu/src/watch/asking_ranges.rs::insert_range,\
                 crates/victory-gpu/src/watch/asking_ranges.rs::remove_range,\
                 crates/victory-gpu/src/watch/asking_ranges.rs::normalize_batch,\
                 crates/victory-gpu/src/watch/asking_ranges.rs::overlaps_batch,\
                 crates/victory-gpu/src/watch/asking_ranges.rs::insert_batch,\
                 crates/victory-gpu/src/watch/asking_ranges.rs::remove_batch,\
                 crates/victory-gpu/src/watch/asking_ranges.rs::build_ahead_runs"
                    .into()
            } else {
                "crates/victory-gpu/src/watch.rs::hold".into()
            },
        ),
    ]);
    res
}
