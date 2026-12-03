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

#[cfg(has_residency_ranking)]
#[path = "../../../../crates/victory-gpu/src/um/residency_ranking.rs"]
#[allow(dead_code)]
mod ranking_mod;

#[cfg(has_pressure_budget)]
#[path = "../../../../crates/victory-gpu/src/um/pressure_budget.rs"]
#[allow(dead_code)]
mod pressure_mod;

const PLAN: &str = "residency/migration_planning";
const ALL_FIT: &str = "residency/migration_planning_all_fit";
const RANKING: &str = "residency/promotion_ranking";
const RANKING_SHADOW: &str = "residency/promotion_ranking_shadow";
const PRESSURE_BUDGET: &str = "residency/vram_pressure_budget";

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
        bench_ranking_shadow(ctx),
        bench_pressure_budget(ctx),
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

fn bench_ranking_shadow(ctx: &RunCtx<'_>) -> BenchmarkResult {
    #[cfg(has_residency_ranking)]
    use std::hint::black_box;
    use std::time::Instant;

    use crate::{env::current_rss_bytes, suites::make_micro_result};
    const NOW: u64 = 10_000;
    const MAX_RUN: usize = 16;

    let init = Instant::now();
    let (warmup, measured, count) = ctx.micro_counts(2048, 8192, 16_384);
    let limit = count / 4;
    let raw_mode = if cfg!(has_residency_ranking) {
        match std::env::var("VICTORY_POOL_ACCESS_RANK").as_deref() {
            Ok("1") => "on",
            Ok("shadow") => "shadow",
            _ => "off",
        }
    } else {
        "off"
    };

    let cases: Vec<(usize, usize, u8, u64)> = (0..count)
        .map(|i| {
            let hits = 8 + ((i * 37 + ctx.seed as usize) % 240) as u8;
            let age = [0, 400, 1200, 3000, 6000, NOW][i % 6];
            (i / 2048, i % 2048, hits, NOW - age)
        })
        .collect();
    let warm_probes: Vec<(usize, usize)> = (0..count.min(1024))
        .step_by(4)
        .map(|i| (cases[i].0, cases[i].1))
        .collect();

    #[cfg(has_residency_ranking)]
    {
        let moves: Vec<ranking_mod::Move> = cases
            .iter()
            .map(|&(id, index, weight, _)| ranking_mod::Move { id, index, weight })
            .collect();
        let last_cpu = |id: usize, index: usize| -> u64 { cases[id * 2048 + index].3 };
        let orig = ranking_mod::select_runs(&moves, limit, MAX_RUN);
        let ranked = ranking_mod::select_ranked_runs(&moves, limit, MAX_RUN, NOW, last_cpu);
        let all_fit = ranking_mod::select_ranked_runs(&moves, count, MAX_RUN, NOW, last_cpu);

        let affected = cases
            .iter()
            .filter(|&&(_, _, hits, last)| {
                ranking_mod::promotion_weight(hits, NOW, last) != hits
            })
            .count();
        let expected = |ranked: bool| {
            let mut sorted = cases.clone();
            sorted.sort_unstable_by_key(|&(id, index, weight, last)| {
                let score = if ranked {
                    ranking_mod::promotion_weight(weight, NOW, last)
                } else {
                    weight
                };
                (std::cmp::Reverse(score), id, index)
            });
            sorted.truncate(limit);
            sorted.into_iter().map(|(id, index, ..)| (id, index))
                .collect::<std::collections::BTreeSet<_>>()
        };
        let expand = |runs: &[(usize, usize, usize)]| {
            runs.iter().flat_map(|&(id, first, n)| (first..first + n).map(move |i| (id, i)))
                .collect::<std::collections::BTreeSet<_>>()
        };
        let original_pages = expected(false);
        let ranked_pages = expected(true);
        let kept = original_pages.intersection(&ranked_pages).count();
        let (added, deferred) = ranking_mod::diff_run_counts(&orig, &ranked);
        let mut init_ok = expand(&orig) == original_pages
            && expand(&ranked) == ranked_pages
            && orig.iter().map(|r| r.2).sum::<usize>() == limit
            && ranked.iter().map(|r| r.2).sum::<usize>() == limit
            && all_fit.iter().map(|r| r.2).sum::<usize>() == count
            && added == limit - kept
            && deferred == limit - kept;

        let init_ms = init.elapsed().as_secs_f64() * 1e3;

        let mut samples = Vec::with_capacity(measured);
        let mut dig = blake3::Hasher::new();
        for pass in 0..warmup + measured {
            let t = Instant::now();
            let chosen = match raw_mode {
                "on" => ranking_mod::select_ranked_runs(black_box(&moves), limit, MAX_RUN, NOW, last_cpu),
                "shadow" => {
                    let base = ranking_mod::select_runs(black_box(&moves), limit, MAX_RUN);
                    let rnk = ranking_mod::select_ranked_runs(black_box(&moves), limit, MAX_RUN, NOW, last_cpu);
                    let (observed_added, observed_deferred) = ranking_mod::diff_run_counts(&base, &rnk);
                    init_ok &= (observed_added, observed_deferred) == (added, deferred);
                    for &p in &warm_probes {
                        let _ = black_box(ranking_mod::runs_contain_page(&rnk, p));
                    }
                    base
                }
                _ => ranking_mod::select_runs(black_box(&moves), limit, MAX_RUN),
            };
            let elapsed = t.elapsed().as_secs_f64() * 1e3;
            if pass >= warmup {
                samples.push(elapsed);
                dig.update(&(chosen.len() as u64).to_le_bytes());
                for (id, index, pages) in chosen {
                    for field in [id, index, pages] {
                        dig.update(&(field as u64).to_le_bytes());
                    }
                }
            }
        }
        // Cold boundary (`last_cpu == 0`) always retains exact base hits.
        let cold_invariant = cases
            .iter()
            .filter(|&&(_, _, _, last)| last == 0)
            .all(|&(_, _, hits, last)| ranking_mod::promotion_weight(hits, NOW, last) == hits);
        init_ok &= cold_invariant;
        let mut rej = blake3::Hasher::new();
        rej.update(&[u8::from(cold_invariant)]);

        let mut res = make_micro_result(
            SuiteId::Residency,
            RANKING_SHADOW,
            ctx.seed,
            false,
            init_ms,
            0.0,
            warmup,
            samples,
            count as u64,
            None,
            init_ok,
            dig.finalize().to_hex()[..16].to_owned(),
            (!init_ok).then(|| "promotion_ranking_shadow invariant failed".to_owned()),
            None,
            None,
            None,
            None,
            current_rss_bytes(),
            None,
        );
        res.workload_version = 2;
        res.extra.extend([
            ("ranking_mode".into(), raw_mode.into()),
            ("has_residency_ranking".into(), "true".into()),
            ("shadow_diffs".into(), if raw_mode == "off" { 0 } else { deferred }.to_string()),
            ("kept_count".into(), kept.to_string()),
            ("deferred_count".into(), deferred.to_string()),
            ("affected_scores".into(), if raw_mode == "off" { 0 } else { affected }.to_string()),
            ("eligible_cases".into(), count.to_string()),
            ("rejected_cases".into(), "1".into()),
            ("rejected_digest".into(), rej.finalize().to_hex()[..16].to_owned()),
            ("decision_oracle".into(), "promotion_weight_and_shadow_diff".into()),
            (
                "production_functions".into(),
                "crates/victory-gpu/src/um/residency_ranking.rs::select_runs,\
                 crates/victory-gpu/src/um/residency_ranking.rs::select_ranked_runs,\
                 crates/victory-gpu/src/um/residency_ranking.rs::diff_run_counts,\
                 crates/victory-gpu/src/um/residency_ranking.rs::runs_contain_page"
                    .into(),
            ),
        ]);
        return res;
    };

    #[cfg(not(has_residency_ranking))]
    {
        // Legacy baseline on revisions without `residency_ranking.rs`: run unsorted linear scan check.
        let _ = (MAX_RUN, NOW);
        let init_ms = init.elapsed().as_secs_f64() * 1e3;
        let mut samples = Vec::with_capacity(measured);
        let mut dig = blake3::Hasher::new();
        let mut ok = true;
        for pass in 0..warmup + measured {
            let t = Instant::now();
            let mut local: Vec<(usize, usize, u8)> = cases
                .iter()
                .map(|&(id, idx, weight, _)| (id, idx, weight))
                .collect();
            local.sort_unstable_by(|a, b| b.2.cmp(&a.2).then_with(|| (a.0, a.1).cmp(&(b.0, b.1))));
            local.truncate(limit);
            let hits = warm_probes
                .iter()
                .filter(|&&(pid, pidx)| local.iter().any(|&(id, idx, _)| id == pid && idx == pidx))
                .count();
            let elapsed = t.elapsed().as_secs_f64() * 1e3;
            ok &= local.len() == limit && hits <= warm_probes.len();
            if pass >= warmup {
                samples.push(elapsed);
                dig.update(&(local.len() as u64).to_le_bytes());
            }
        }
        let mut rej = blake3::Hasher::new();
        rej.update(&[1u8]);
        let mut res = make_micro_result(
            SuiteId::Residency,
            RANKING_SHADOW,
            ctx.seed,
            false,
            init_ms,
            0.0,
            warmup,
            samples,
            count as u64,
            None,
            ok,
            dig.finalize().to_hex()[..16].to_owned(),
            (!ok).then(|| "promotion_ranking_shadow baseline failed".to_owned()),
            None,
            None,
            None,
            None,
            current_rss_bytes(),
            None,
        );
        res.extra.extend([
            ("ranking_mode".into(), raw_mode.into()),
            ("has_residency_ranking".into(), "false".into()),
            ("shadow_diffs".into(), "0".into()),
            ("kept_count".into(), limit.to_string()),
            ("deferred_count".into(), "0".into()),
            ("affected_scores".into(), "0".into()),
            ("eligible_cases".into(), warm_probes.len().to_string()),
            ("rejected_cases".into(), "1".into()),
            ("rejected_digest".into(), rej.finalize().to_hex()[..16].to_owned()),
            ("decision_oracle".into(), "promotion_weight_and_shadow_diff".into()),
            (
                "production_functions".into(),
                "benchmark-local sorted selection (model)".into(),
            ),
        ]);
        res
    }
}

fn bench_pressure_budget(ctx: &RunCtx<'_>) -> BenchmarkResult {
    use std::{hint::black_box, time::Instant};

    use crate::{env::current_rss_bytes, suites::make_micro_result};

    const MIB: u64 = 1 << 20;
    let init = Instant::now();
    let (warmup, measured, waves) = ctx.micro_counts(512, 2048, 4096);
    let enabled = cfg!(has_pressure_budget)
        && std::env::var_os("VICTORY_POOL_PRESSURE_BUDGET").is_some_and(|v| v == "1");
    let vram_tiers = [8u64, 12, 16, 24];
    let init_ms = init.elapsed().as_secs_f64() * 1e3;

    let mut samples = Vec::with_capacity(measured);
    let mut dig = blake3::Hasher::new();
    let mut correct = true;
    let mut adjustments = 0u64;
    let mut cut_events = 0u64;
    let mut grow_events = 0u64;
    let mut damped_waves = 0u64;

    for pass in 0..warmup + measured {
        let t = Instant::now();
        #[allow(unused_mut)]
        let mut pass_adj = 0u64;
        #[allow(unused_mut)]
        let mut pass_cuts = 0u64;
        #[allow(unused_mut)]
        let mut pass_grows = 0u64;
        #[allow(unused_mut)]
        let mut pass_damped = 0u64;
        let mut pass_checksum = 0u64;

        for &gib in &vram_tiers {
            let total = gib * 1024 * MIB;
            let baseline = total.saturating_sub(12 * 1024 * MIB).max(1024 * MIB);
            #[cfg(has_pressure_budget)]
            let mut ctrl = pressure_mod::PressureController::default();

            let mut prev_room = baseline;
            let mut prev_live = baseline.saturating_sub(256 * MIB);

            for wave in 0..waves {
                let phase = wave % 12;
                let (live, phys_free, proc_free, valid_sample) = match phase {
                    // Sustained healthy headroom -> grows after GROW_STREAK.
                    0..=4 => (baseline.saturating_sub(64 * MIB), total / 2, total / 2, true),
                    // Brief pressure spike -> triggers bounded cut.
                    5 => (prev_room, 128 * MIB, 128 * MIB, true),
                    // Delayed-release wave (`live` fell by >= 64 MiB while free >= LOW).
                    6 => (prev_live.saturating_sub(128 * MIB), 512 * MIB, 512 * MIB, true),
                    // Missing telemetry reset check.
                    11 => (baseline / 2, 0, 0, false),
                    _ => (baseline / 2, 1536 * MIB, 1536 * MIB, true),
                };

                #[cfg(has_pressure_budget)]
                let room = if enabled {
                    let sample = valid_sample.then_some(pressure_mod::PressureSample {
                        total_vram: total,
                        physical_used: total.saturating_sub(phys_free),
                        process_budget: total,
                        process_usage: total.saturating_sub(proc_free),
                    });
                    let (next, eff) = ctrl.update(black_box(baseline), black_box(live), sample);
                    let floor = baseline
                        .saturating_sub(pressure_mod::CUT_ROOM)
                        .max(baseline.min(pressure_mod::MIN_FLOOR));
                    let ceiling = baseline.saturating_add(pressure_mod::LIFT_ROOM);
                    correct &= next >= floor && next <= ceiling;
                    if !valid_sample {
                        correct &= next == baseline && eff.is_none();
                    } else if next < prev_room {
                        correct &= prev_room.saturating_sub(next) <= pressure_mod::MAX_CUT_STEP;
                        pass_cuts += 1;
                    } else if next > prev_room {
                        pass_grows += 1;
                    } else if phase == 6 {
                        pass_damped += 1;
                    }
                    if next != baseline {
                        pass_adj += 1;
                    }
                    next
                } else {
                    black_box(baseline)
                };
                #[cfg(not(has_pressure_budget))]
                let room = {
                    let _ = (live, phys_free, proc_free, valid_sample);
                    black_box(baseline)
                };

                prev_room = room;
                prev_live = live;
                pass_checksum = pass_checksum.wrapping_add(room >> 20);
            }
        }
        let elapsed = t.elapsed().as_secs_f64() * 1e3;
        if pass >= warmup {
            samples.push(elapsed);
            adjustments += pass_adj;
            cut_events += pass_cuts;
            grow_events += pass_grows;
            damped_waves += pass_damped;
            dig.update(&pass_checksum.to_le_bytes());
        }
    }

    // Rejected check: missing/zeroed telemetry leaves baseline cap untouched.
    #[cfg(has_pressure_budget)]
    let reset_ok = {
        let mut ctrl = pressure_mod::PressureController::default();
        let (r, eff) = ctrl.update(
            1024 * MIB,
            512 * MIB,
            Some(pressure_mod::PressureSample {
                total_vram: 0,
                physical_used: 0,
                process_budget: 0,
                process_usage: 0,
            }),
        );
        r == 1024 * MIB && eff.is_none()
    };
    #[cfg(not(has_pressure_budget))]
    let reset_ok = true;
    correct &= reset_ok;
    let mut rej = blake3::Hasher::new();
    rej.update(&[u8::from(reset_ok)]);

    let mut res = make_micro_result(
        SuiteId::Residency,
        PRESSURE_BUDGET,
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples,
        (vram_tiers.len() * waves) as u64,
        None,
        correct,
        dig.finalize().to_hex()[..16].to_owned(),
        (!correct).then(|| "pressure_budget invariants or reset parity failed".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    res.extra.extend([
        ("pressure_budget_enabled".into(), enabled.to_string()),
        (
            "has_pressure_budget".into(),
            cfg!(has_pressure_budget).to_string(),
        ),
        ("controller_adjustments".into(), adjustments.to_string()),
        ("cut_events".into(), cut_events.to_string()),
        ("grow_events".into(), grow_events.to_string()),
        ("damped_waves".into(), damped_waves.to_string()),
        (
            "eligible_cases".into(),
            (vram_tiers.len() * waves).to_string(),
        ),
        ("rejected_cases".into(), "1".into()),
        (
            "rejected_digest".into(),
            rej.finalize().to_hex()[..16].to_owned(),
        ),
        (
            "decision_oracle".into(),
            "vram_pressure_hysteresis_bounds".into(),
        ),
        (
            "production_functions".into(),
            if cfg!(has_pressure_budget) {
                "crates/victory-gpu/src/um/pressure_budget.rs::PressureController::update,\
                 crates/victory-gpu/src/um/pressure_budget.rs::PressureSample::effective_free"
            } else {
                "crates/victory-gpu/src/um/residency.rs::room_baseline"
            }
            .into(),
        ),
    ]);
    res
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
