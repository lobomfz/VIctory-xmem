use std::hint::black_box;
use std::time::Instant;

use crate::env::current_rss_bytes;
use crate::fixtures::Rng;
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_micro_result, make_unsupported_result};

const PAGE_BYTES: u64 = 65_536;
const SETTLED_STRIKES: u8 = 4;

#[derive(Clone)]
struct PageEntry {
    in_vram: bool,
    heat: u32,
    strikes: u8,
    settled_ram: bool,
}

/// Exercises VIctory-xmem's 64 KiB page residency policy (promotion of GPU-hot
/// pages, pressure eviction, CPU-touch demotion strikes settling into RAM,
/// and bounded pass budgets) across fragmented page pools.
pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![bench_page_migration(ctx), bench_gpu_um_migration(ctx)]
}

fn run_residency_simulation(
    seed: u64,
    page_count: usize,
    vram_budget_pages: usize,
    move_budget_pages: usize,
    passes: usize,
) -> (usize, usize, u64, bool) {
    let mut rng = Rng::new(seed ^ 0x5245_5349);
    let mut pages = vec![
        PageEntry {
            in_vram: false,
            heat: 0,
            strikes: 0,
            settled_ram: false,
        };
        page_count
    ];
    let mut vram_used = 0usize;
    let mut total_moves = 0usize;

    for pass in 0..passes {
        // Record fragmented GPU heat & occasional CPU touch demotions.
        for _ in 0..(page_count / 4) {
            let idx = (rng.next_u32() as usize) % page_count;
            pages[idx].heat = pages[idx].heat.saturating_add(1 + (rng.next_u32() & 3));
        }
        for _ in 0..(page_count / 32) {
            let idx = (rng.next_u32() as usize) % page_count;
            let p = &mut pages[idx];
            if p.in_vram {
                p.in_vram = false;
                vram_used -= 1;
                p.strikes = p.strikes.saturating_add(1);
                if p.strikes >= SETTLED_STRIKES {
                    p.settled_ram = true;
                }
                total_moves += 1;
            }
        }

        // Gather candidates only on migration pass, matching residency.rs cadence.
        let mut down: Vec<(u32, usize)> = Vec::new();
        let mut up: Vec<(u32, usize)> = Vec::new();
        for (idx, p) in pages.iter_mut().enumerate() {
            p.heat /= 2;
            if p.in_vram {
                if p.heat == 0 || vram_used > vram_budget_pages {
                    down.push((p.heat, idx));
                }
            } else if !p.settled_ram && p.heat > 0 {
                up.push((p.heat, idx));
            }
        }

        let mut moved = 0usize;
        if vram_used > vram_budget_pages {
            down.sort_unstable_by_key(|&(h, idx)| (h, idx));
            for (_, idx) in down {
                if vram_used <= vram_budget_pages || moved >= move_budget_pages {
                    break;
                }
                if pages[idx].in_vram {
                    pages[idx].in_vram = false;
                    vram_used -= 1;
                    moved += 1;
                }
            }
        }
        up.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, idx) in up {
            if vram_used >= vram_budget_pages || moved >= move_budget_pages {
                break;
            }
            if !pages[idx].in_vram && !pages[idx].settled_ram {
                pages[idx].in_vram = true;
                vram_used += 1;
                moved += 1;
            }
        }
        total_moves += moved;
        let _ = pass;
    }

    let counted_vram = pages.iter().filter(|p| p.in_vram).count();
    let settled = pages.iter().filter(|p| p.settled_ram).count();
    let valid = counted_vram == vram_used
        && counted_vram <= vram_budget_pages
        && pages.iter().all(|p| !(p.in_vram && p.settled_ram));
    let mut digest = 0u64;
    for (i, p) in pages.iter().enumerate() {
        if p.in_vram {
            digest = digest.wrapping_add((i as u64).wrapping_mul(31) ^ u64::from(p.strikes));
        }
    }
    (total_moves, settled, digest, valid)
}

fn bench_page_migration(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let (warmup, measured, page_count) = ctx.micro_counts(4096, 16384, 32768);
    let vram_budget = page_count / 3;
    let move_budget = 512; // 32 MiB / 64 KiB
    let passes = 12usize;
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    for _ in 0..warmup {
        let _ = black_box(run_residency_simulation(
            ctx.seed,
            page_count,
            vram_budget,
            move_budget,
            passes,
        ));
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut expected_digest = None;
    let mut correctness_ok = true;
    let mut last_moves = 0usize;
    for _ in 0..measured {
        let t = Instant::now();
        let (moves, _settled, digest, valid) = run_residency_simulation(
            ctx.seed,
            page_count,
            vram_budget,
            move_budget,
            passes,
        );
        samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        last_moves = moves;
        if !valid {
            correctness_ok = false;
        }
        if let Some(exp) = expected_digest {
            if exp != digest {
                correctness_ok = false;
            }
        } else {
            expected_digest = Some(digest);
        }
    }

    make_micro_result(
        SuiteId::Residency,
        "residency/page_migration_and_eviction",
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples_ms,
        (page_count * passes) as u64,
        Some((last_moves as u64) * PAGE_BYTES),
        correctness_ok,
        format!("{:016x}", expected_digest.unwrap_or(0)),
        (!correctness_ok).then(|| "page conservation or budget invariant violated".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    )
}

fn bench_gpu_um_migration(ctx: &RunCtx<'_>) -> BenchmarkResult {
    if !ctx.gpu.available || std::env::consts::OS != "linux" {
        let reason = if !ctx.gpu.available {
            ctx.gpu.reason.clone()
        } else {
            "RADV unified-memory PLACE ioctl requires Linux + patched Mesa RADV".to_owned()
        };
        return make_unsupported_result(
            SuiteId::Residency,
            "residency/gpu_um_migration",
            ctx.seed,
            true,
            reason,
        );
    }
    make_unsupported_result(
        SuiteId::Residency,
        "residency/gpu_um_migration",
        ctx.seed,
        true,
        "standalone headless RADV PLACE microbenchmark not wired without Wine/vkd3d context",
    )
}
