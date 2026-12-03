use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_unsupported_result};

#[cfg(all(has_residency_policy, not(historical_residency_policy)))]
#[path = "../../../../crates/victory-gpu/src/um/residency_policy.rs"]
mod production;

#[cfg(historical_residency_policy)]
mod production {
    include!(concat!(env!("OUT_DIR"), "/historical_residency.rs"));
}

#[cfg(all(has_promotion_ranking, has_residency_policy))]
mod ranking {
    include!(concat!(env!("OUT_DIR"), "/historical_ranking.rs"));
}

const PLAN: &str = "residency/migration_planning";
const ALL_FIT: &str = "residency/migration_planning_all_fit";
const RANKING: &str = "residency/promotion_ranking";

/// Residency migration and eviction live in `victory-gpu/src/um/residency.rs`
/// (`#[cfg(windows)]` + patched RADV unified memory). Rather than substituting
/// a mocked CPU simulation, this suite explicitly reports Unsupported when
/// RADV unified memory is absent.
pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![
        super::texture_policy::bench_prefetch_limit(ctx),
        bench_plan(ctx, PLAN, false),
        bench_plan(ctx, ALL_FIT, true),
        bench_ranking(ctx),
        bench_um_page_migration(ctx),
    ]
}

#[cfg(not(all(has_promotion_ranking, has_residency_policy)))]
fn bench_ranking(ctx: &RunCtx<'_>) -> BenchmarkResult {
    make_unsupported_result(
        SuiteId::Residency,
        RANKING,
        ctx.seed,
        false,
        "revision has no supported promotion score and migration planner",
    )
}

#[cfg(all(has_promotion_ranking, has_residency_policy))]
fn bench_ranking(ctx: &RunCtx<'_>) -> BenchmarkResult {
    use std::{hint::black_box, time::Instant};

    use crate::{env::current_rss_bytes, suites::make_micro_result};
    use production::{Move, runs};
    const NOW: u64 = 10_000;

    let init = Instant::now();
    let (warmup, measured, count) = ctx.micro_counts(4096, 16_384, 49_152);
    let limit = count / 4;
    let enabled = ranking::enabled();
    let cases: Vec<_> = (0..count)
        .map(|i| {
            let hits = ((i / 16 * 97 + ctx.seed as usize % 256) % 256) as u8;
            let age = [0, 999, 1000, 2499, 2500, 4999, 5000, NOW][i % 8];
            (
                Move {
                    id: i / 2048,
                    index: i % 2048,
                    weight: hits,
                },
                NOW - age,
            )
        })
        .collect();
    let input: Vec<_> = cases.iter().map(|(entry, _)| *entry).collect();
    let weights: Vec<_> = cases
        .iter()
        .map(|(entry, last)| {
            let age = NOW - last;
            let penalty = u8::from(age < 1000) * 2 + u8::from(age < 2500) + u8::from(age < 5000);
            if enabled && *last != 0 {
                entry.weight.saturating_sub(penalty)
            } else {
                entry.weight
            }
        })
        .collect();
    let mut sorted = weights.clone();
    sorted.sort_unstable_by_key(|&weight| std::cmp::Reverse(weight));
    let cutoff = sorted[limit - 1];
    let required = sorted.iter().filter(|&&weight| weight > cutoff).count();
    let score = |moves: &mut [Move]| {
        if enabled {
            for (entry, &(_, observed)) in moves.iter_mut().zip(black_box(&cases)) {
                entry.weight = ranking::promotion_weight(entry.weight, NOW, observed);
            }
        } else {
            for entry in moves {
                entry.weight = ranking::baseline_weight(entry.weight);
            }
        }
    };
    let mut verified_scores = input.clone();
    score(&mut verified_scores);
    let affected_scores = verified_scores
        .iter()
        .zip(&input)
        .filter(|(ranked, raw)| ranked.weight != raw.weight)
        .count();
    let mut rejected_digest = blake3::Hasher::new();
    let mut rejected = 0;
    for (entry, &(_, last)) in verified_scores.iter().zip(&cases) {
        if NOW - last >= 5000 {
            rejected_digest.update(&[entry.weight]);
            rejected += 1;
        }
    }
    let init_ms = init.elapsed().as_secs_f64() * 1e3;
    let mut samples = Vec::with_capacity(measured);
    let mut correct = verified_scores
        .iter()
        .map(|entry| entry.weight)
        .eq(weights.iter().copied());
    let mut selected_digest = None;
    let mut recently_touched_selected = 0;
    for pass in 0..warmup + measured {
        let mut moves = input.clone();
        let start = Instant::now();
        score(&mut moves);
        let planned = runs(black_box(moves), black_box(limit));
        let elapsed = start.elapsed().as_secs_f64() * 1e3;
        if pass >= warmup {
            samples.push(elapsed);
        }
        let mut digest = blake3::Hasher::new();
        let mut top = 0;
        let mut selected = 0;
        recently_touched_selected = 0;
        let mut previous = None;
        for (pool, first, length) in planned {
            for page in first..first + length {
                let i = pool * 2048 + page;
                let Some(&score) = weights.get(i) else {
                    correct = false;
                    continue;
                };
                correct &= score >= cutoff && previous.is_none_or(|prior| prior < i);
                digest.update(&(i as u64).to_le_bytes());
                previous = Some(i);
                top += usize::from(score > cutoff);
                selected += 1;
                recently_touched_selected += usize::from(NOW - cases[i].1 <= 999);
            }
        }
        correct &= selected == limit && top == required;
        let digest = digest.finalize();
        correct &= *selected_digest.get_or_insert(digest) == digest;
    }
    let mut result = make_micro_result(
        SuiteId::Residency,
        RANKING,
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples,
        count as u64,
        None,
        correct,
        selected_digest
            .expect("nonzero measurement profile")
            .to_hex()
            .to_string(),
        (!correct)
            .then(|| "promotion scores or selected page priorities disagree with reference".into()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    result.extra.extend([
        ("ranking_enabled".into(), enabled.to_string()),
        ("affected_scores".into(), affected_scores.to_string()),
        ("eligible_cases".into(), (count - rejected).to_string()),
        ("rejected_cases".into(), rejected.to_string()),
        (
            "rejected_digest".into(),
            rejected_digest.finalize().to_hex().to_string(),
        ),
        (
            "decision_oracle".into(),
            "promotion_weight_and_budget".into(),
        ),
        (
            "promotions_with_recent_cpu_evidence".into(),
            recently_touched_selected.to_string(),
        ),
    ]);
    let source = if cfg!(historical_residency_policy) {
        "crates/victory-gpu/src/um/residency.rs"
    } else {
        "crates/victory-gpu/src/um/residency_policy.rs"
    };
    let mut paths = format!("{source}::runs");
    if enabled {
        paths.push_str(",crates/victory-gpu/src/um/residency.rs::promotion_weight");
    }
    result.extra.insert("production_functions".into(), paths);
    result
}

#[cfg(not(has_residency_policy))]
fn bench_plan(ctx: &RunCtx<'_>, name: &str, _: bool) -> BenchmarkResult {
    make_unsupported_result(
        SuiteId::Residency,
        name,
        ctx.seed,
        false,
        "revision has no portable production residency planner",
    )
}

#[cfg(has_residency_policy)]
fn bench_plan(ctx: &RunCtx<'_>, name: &str, all_fit: bool) -> BenchmarkResult {
    use std::{hint::black_box, time::Instant};

    use crate::{env::current_rss_bytes, suites::make_micro_result};
    use production::{Move, next_budget, runs};

    let (warmup, measured, count) = ctx.micro_counts(4096, 16_384, 49_152);
    let init = Instant::now();
    let start = (ctx.seed % count as u64) as usize;
    // Multiplication by five permutes these counts. There is no tie at the
    // selection boundary because the entire highest-weight bucket fits.
    let workload: Vec<_> = (0..count)
        .map(|i| {
            let page = (i * 5 + start) % count;
            Move {
                id: page / 2048,
                index: page % 2048,
                weight: ((page / 16) % 4) as u8,
            }
        })
        .collect();
    let expected: Vec<_> = (0..count)
        .filter(|page| all_fit || (page / 16) % 4 == 3)
        .map(|page| (page / 2048, page % 2048))
        .collect();
    let max = expected.len();
    let init_ms = init.elapsed().as_secs_f64() * 1e3;
    let mut samples = Vec::with_capacity(measured);
    let mut correct = true;
    for pass in 0..warmup + measured {
        let input = workload.clone();
        let now = Instant::now();
        let chosen = runs(black_box(input), black_box(max));
        let next = next_budget(black_box(max), max, 501, 50_001);
        let elapsed = now.elapsed().as_secs_f64() * 1e3;
        if pass >= warmup {
            samples.push(elapsed);
        }
        correct &= next == max / 2 && verify_runs(&chosen, &expected);
    }
    let mut hash = blake3::Hasher::new();
    for &(pool, page) in &expected {
        hash.update(&(pool as u64).to_le_bytes());
        hash.update(&(page as u64).to_le_bytes());
    }
    let mut result = make_micro_result(
        SuiteId::Residency,
        name,
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples,
        1,
        None,
        correct,
        hash.finalize().to_hex().to_string(),
        (!correct).then(|| "migration plan or next budget differs from reference".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    result
        .extra
        .insert("candidate_pages".into(), count.to_string());
    result
        .extra
        .insert("selected_pages".into(), max.to_string());
    let source = if cfg!(historical_residency_policy) {
        "crates/victory-gpu/src/um/residency.rs"
    } else {
        "crates/victory-gpu/src/um/residency_policy.rs"
    };
    result.extra.insert(
        "production_functions".into(),
        format!("{source}::runs,{source}::next_budget"),
    );
    result
}

#[cfg(has_residency_policy)]
fn verify_runs(runs: &[(usize, usize, usize)], expected: &[(usize, usize)]) -> bool {
    runs.iter().all(|&(_, _, count)| (1..=16).contains(&count))
        && runs.windows(2).all(|pair| {
            let (id, first, len) = pair[0];
            let (next_id, next_first, _) = pair[1];
            (id, first) < (next_id, next_first)
                && (id != next_id || first + len != next_first || len == 16)
        })
        && runs
            .iter()
            .flat_map(|&(id, first, len)| (first..first + len).map(move |page| (id, page)))
            .eq(expected.iter().copied())
}

#[cfg(all(test, has_residency_policy))]
mod tests {
    use super::*;
    use production::{Move, next_budget, runs};

    #[test]
    fn residency_planner_handles_run_caps_and_adaptive_budget_boundaries() {
        let candidates: Vec<_> = (0..41)
            .rev()
            .map(|index| Move {
                id: 8,
                index,
                weight: 4,
            })
            .collect();
        let expected: Vec<_> = (0..41).map(|index| (8, index)).collect();
        assert!(verify_runs(&runs(candidates, 41), &expected));
        assert!(!verify_runs(
            &[(8, 0, 17), (8, 17, 16), (8, 33, 8)],
            &expected
        ));
        assert!(!verify_runs(
            &[(8, 0, 8), (8, 8, 16), (8, 24, 16), (8, 40, 1)],
            &expected
        ));
        for (pages, maximum, move_us, interval, expected) in [
            (256, 512, 500, 33_000, 288),
            (512, 512, 501, 50_000, 512),
            (512, 512, 501, 50_001, 256),
            (256, 512, 2000, 40_000, 256),
            (256, 512, 2001, 40_000, 128),
            (12, 12, 3000, 50_000, 12),
        ] {
            assert_eq!(next_budget(pages, maximum, move_us, interval), expected);
        }
    }
}

fn bench_um_page_migration(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let reason = if !ctx.gpu.available {
        format!(
            "requires Windows/Wine + RADV unified memory (victory-gpu/src/um/residency.rs); no mocked CPU substitute ({})",
            ctx.gpu.reason
        )
    } else {
        "requires live RADV unified-memory page pool (victory-gpu/src/um/residency.rs); standalone harness not wired without Wine/vkd3d context".to_owned()
    };
    make_unsupported_result(
        SuiteId::Residency,
        "residency/um_page_migration",
        ctx.seed,
        true,
        reason,
    )
}
