use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_unsupported_result};

#[cfg(all(has_residency_policy, not(historical_residency_policy)))]
#[path = "../../../../crates/victory-gpu/src/um/residency_policy.rs"]
mod production;

#[cfg(historical_residency_policy)]
mod production {
    include!(concat!(env!("OUT_DIR"), "/historical_residency.rs"));
}

const PLAN: &str = "residency/migration_planning";
const ALL_FIT: &str = "residency/migration_planning_all_fit";

/// Residency migration and eviction live in `victory-gpu/src/um/residency.rs`
/// (`#[cfg(windows)]` + patched RADV unified memory). Rather than substituting
/// a mocked CPU simulation, this suite explicitly reports Unsupported when
/// RADV unified memory is absent.
pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![
        super::texture_policy::bench_prefetch_limit(ctx),
        bench_plan(ctx, PLAN, false),
        bench_plan(ctx, ALL_FIT, true),
        bench_um_page_migration(ctx),
    ]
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
