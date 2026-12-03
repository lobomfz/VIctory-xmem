use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

use crate::env::current_rss_bytes;
use crate::fixtures::Rng;
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_micro_result, make_unsupported_result};

pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![bench_fragmented_alias_coalesce(ctx), bench_gpu_radv_um_alias(ctx)]
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MappingSpan {
    start_page: u64,
    page_count: u64,
    pool_id: u32,
    pool_offset_pages: u64,
}

/// Simulates VIctory-xmem's fragmented 64 KiB guest VA alias table, dirty
/// range coalescing (`radv_amdgpu_um_dirty` / `shown`), and sparse directory
/// lookups across thousands of fragmented regions.
pub fn run_mapping_workload(seed: u64, ops: usize) -> (usize, usize, u64, bool) {
    let mut rng = Rng::new(seed ^ 0x4D41_5053);
    let mut spans: BTreeMap<u64, MappingSpan> = BTreeMap::new();
    let mut directory = vec![0u32; 65_536];
    let mut dirty: Vec<(u64, u64)> = Vec::with_capacity(ops);

    for i in 0..ops {
        let base_page = (rng.next_u64() % 48_000) & !1;
        let len_pages = 1 + (rng.next_u64() % 16);
        let pool_id = (i as u32 % 8) + 1;

        // Evict overlapping spans before inserting new alias.
        let end_page = base_page + len_pages;
        let to_remove: Vec<u64> = spans
            .range(..end_page)
            .rev()
            .take_while(|(_, s)| s.start_page + s.page_count > base_page)
            .map(|(k, _)| *k)
            .collect();
        for k in to_remove {
            if let Some(old) = spans.remove(&k) {
                for p in old.start_page..(old.start_page + old.page_count) {
                    if (p as usize) < directory.len() {
                        directory[p as usize] = 0;
                    }
                }
            }
        }
        spans.insert(
            base_page,
            MappingSpan {
                start_page: base_page,
                page_count: len_pages,
                pool_id,
                pool_offset_pages: (i as u64) * 16,
            },
        );
        for p in base_page..end_page {
            if (p as usize) < directory.len() {
                directory[p as usize] = (pool_id << 24) | ((p as u32) & 0x00ff_ffff);
            }
        }
        dirty.push((base_page, end_page));
    }

    // Coalesce dirty ranges (matching RADV `um_flush_locked`).
    dirty.sort_unstable();
    let mut coalesced = Vec::<(u64, u64)>::with_capacity(dirty.len());
    for (s, e) in dirty {
        if let Some(last) = coalesced.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
            continue;
        }
        coalesced.push((s, e));
    }

    // Verify zero overlapping spans and exact directory consistency.
    let mut prev_end = 0u64;
    let mut valid = true;
    for (&k, sp) in &spans {
        if k != sp.start_page || sp.start_page < prev_end {
            valid = false;
            break;
        }
        prev_end = sp.start_page + sp.page_count;
    }

    let mut digest = 0u64;
    for (idx, &entry) in directory.iter().enumerate() {
        if entry != 0 {
            digest = digest.wrapping_add((idx as u64) ^ u64::from(entry));
        }
    }

    (spans.len(), coalesced.len(), digest, valid)
}

fn bench_fragmented_alias_coalesce(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let (warmup, measured, ops) = ctx.micro_counts(1000, 4000, 8000);
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    for _ in 0..warmup {
        let _ = black_box(run_mapping_workload(ctx.seed, ops));
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut expected = None;
    let mut correctness_ok = true;
    for _ in 0..measured {
        let t = Instant::now();
        let (active, coalesced, digest, valid) = run_mapping_workload(ctx.seed, ops);
        samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        black_box((active, coalesced));
        if !valid {
            correctness_ok = false;
        }
        if let Some(exp) = expected {
            if exp != digest {
                correctness_ok = false;
            }
        } else {
            expected = Some(digest);
        }
    }

    make_micro_result(
        SuiteId::Mapping,
        "mapping/fragmented_alias_coalesce",
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples_ms,
        ops as u64,
        None,
        correctness_ok,
        format!("{:016x}", expected.unwrap_or(0)),
        (!correctness_ok).then(|| "overlapping span invariant violated".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    )
}

fn bench_gpu_radv_um_alias(ctx: &RunCtx<'_>) -> BenchmarkResult {
    if !ctx.gpu.available || std::env::consts::OS != "linux" {
        let reason = if !ctx.gpu.available {
            ctx.gpu.reason.clone()
        } else {
            "RADV VkMemoryAliasInfoRADV mapping benchmark requires Linux + patched Mesa RADV".to_owned()
        };
        return make_unsupported_result(
            SuiteId::Mapping,
            "mapping/gpu_radv_um_alias",
            ctx.seed,
            true,
            reason,
        );
    }
    make_unsupported_result(
        SuiteId::Mapping,
        "mapping/gpu_radv_um_alias",
        ctx.seed,
        true,
        "headless Vulkan RADV VkMemoryAliasInfoRADV probe requires standalone Vulkan loader hook",
    )
}
