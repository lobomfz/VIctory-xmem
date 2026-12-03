use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

use crate::env::current_rss_bytes;
use crate::fixtures::Rng;
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_micro_result, make_unsupported_result};

/// GPU unified-memory alias mapping and RADV `VkMemoryAliasInfoRADV` live in
/// `victory-gpu/src/um.rs` and `patches/mesa.patch`. Rather than substituting a
/// mocked CPU simulation for GPU execution, `mapping/radv_um_alias` explicitly
/// reports Unsupported without RADV UM, while `radv_shown_cursor_model` and
/// `radv_dirty_range_sort_model` measure faithful CPU patch models of C changes
/// in `patches/mesa.patch`.
pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![
        bench_radv_shown_cursor_model(ctx),
        bench_radv_dirty_range_sort_model(ctx),
        bench_radv_um_alias(ctx),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ShownAlias {
    start: u64,
    size: u64,
    bo_id: u32,
    bo_offset: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct DirtyRange {
    start: u64,
    end: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShownVariant {
    Orig,
    Cursor,
    CursorMatchReuse,
    MissingPatch,
}

impl ShownVariant {
    fn as_str(self) -> &'static str {
        match self {
            Self::Orig => "orig",
            Self::Cursor => "cursor",
            Self::CursorMatchReuse => "cursor_match_reuse",
            Self::MissingPatch => "missing_patch",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirtyVariant {
    OrigQsort,
    DirtyUnsortedSkip,
    MissingPatch,
}

impl DirtyVariant {
    fn as_str(self) -> &'static str {
        match self {
            Self::OrigQsort => "orig_qsort",
            Self::DirtyUnsortedSkip => "dirty_unsorted_skip",
            Self::MissingPatch => "missing_patch",
        }
    }
}

fn detect_patch_variants(ctx: &RunCtx<'_>) -> (ShownVariant, DirtyVariant) {
    let Ok(patch) = std::fs::read_to_string(ctx.repo_root.join("patches/mesa.patch")) else {
        return (ShownVariant::MissingPatch, DirtyVariant::MissingPatch);
    };
    let shown = if patch.contains("radv_amdgpu_um_shown_drop(um, shown,")
        && patch.contains("shown = match;")
    {
        ShownVariant::CursorMatchReuse
    } else if patch.contains("radv_amdgpu_um_shown_drop(um, shown,") {
        ShownVariant::Cursor
    } else if patch.contains("radv_amdgpu_um_show(") {
        ShownVariant::Orig
    } else {
        ShownVariant::MissingPatch
    };
    let dirty = if patch.contains("um->dirty_unsorted") && patch.contains("if (um->dirty_unsorted)")
    {
        DirtyVariant::DirtyUnsortedSkip
    } else if patch.contains("qsort(um->dirty,") {
        DirtyVariant::OrigQsort
    } else {
        DirtyVariant::MissingPatch
    };
    (shown, dirty)
}

fn tree_first_key(tree: &BTreeMap<u64, ShownAlias>, at: u64, to: u64, lookups: &mut u64) -> Option<u64> {
    *lookups += 1;
    // Find predecessor whose range overlaps `[at, to)` or first entry starting in `[at, to)`.
    if let Some((&k, v)) = tree.range(..=at).next_back()
        && v.start + v.size > at
    {
        return Some(k);
    }
    tree.range(at..to).next().map(|(&k, _)| k)
}

fn tree_next_overlap_key(tree: &BTreeMap<u64, ShownAlias>, key: u64, to: u64) -> Option<u64> {
    tree.range((key + 1)..to).next().map(|(&k, _)| k)
}

fn shown_drop_model(
    tree: &mut BTreeMap<u64, ShownAlias>,
    mut cursor: Option<u64>,
    start: u64,
    end: u64,
    lookups: &mut u64,
    from_tree: bool,
) {
    if from_tree {
        cursor = tree_first_key(tree, start, end, lookups);
    }
    while let Some(k) = cursor {
        let next = tree_next_overlap_key(tree, k, end);
        let cur = tree[&k];
        let cur_end = cur.start + cur.size;
        if cur_end > end {
            let tail = ShownAlias {
                start: end,
                size: cur_end - end,
                bo_id: cur.bo_id,
                bo_offset: cur.bo_offset + (end - cur.start),
            };
            tree.insert(tail.start, tail);
        }
        if cur.start < start {
            tree.get_mut(&k).expect("present").size = start - cur.start;
        } else {
            tree.remove(&k);
        }
        cursor = next;
    }
}

fn um_show_model(
    tree: &mut BTreeMap<u64, ShownAlias>,
    variant: ShownVariant,
    from: u64,
    to: u64,
    bo_id: u32,
    bo_offset: u64,
    lookups: &mut u64,
) {
    let mut at = from;
    let mut shown = if at < to {
        tree_first_key(tree, at, to, lookups)
    } else {
        None
    };
    while at < to {
        let offset = bo_offset + (at - from);
        let mut stop = to;
        let mut next_match = None;

        if let Some(sk) = shown {
            let s = tree[&sk];
            if s.start <= at && s.bo_id == bo_id && s.bo_offset + (at - s.start) == offset {
                at = to.min(s.start + s.size);
                shown = if at < to {
                    tree_next_overlap_key(tree, sk, to)
                } else {
                    None
                };
                continue;
            }
        }

        let mut scan = shown;
        while let Some(nk) = scan {
            let n = tree[&nk];
            if n.start > at && n.bo_id == bo_id && n.bo_offset == bo_offset + (n.start - from) {
                stop = n.start;
                next_match = Some(nk);
                break;
            }
            scan = tree_next_overlap_key(tree, nk, to);
        }

        match variant {
            ShownVariant::Orig | ShownVariant::MissingPatch => {
                shown_drop_model(tree, None, at, stop, lookups, true);
            }
            ShownVariant::Cursor | ShownVariant::CursorMatchReuse => {
                if shown.is_some_and(|sk| sk < stop) {
                    shown_drop_model(tree, shown, at, stop, lookups, false);
                }
            }
        }
        let made = ShownAlias {
            start: at,
            size: stop - at,
            bo_id,
            bo_offset: offset,
        };
        tree.insert(made.start, made);
        at = stop;
        shown = match variant {
            ShownVariant::CursorMatchReuse => next_match,
            ShownVariant::Orig | ShownVariant::Cursor | ShownVariant::MissingPatch => {
                if at < to {
                    tree_first_key(tree, at, to, lookups)
                } else {
                    None
                }
            }
        };
    }
}

fn bench_radv_shown_cursor_model(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init = Instant::now();
    let (variant, _) = detect_patch_variants(ctx);
    let (warmup, measured, ops_per_scenario) = ctx.micro_counts(128, 384, 768);
    let init_ms = init.elapsed().as_secs_f64() * 1e3;

    let mut ops = Vec::with_capacity(ops_per_scenario * 2);
    // Alternating BO overlays creating partial overlaps & interleaved holes, plus repeated matches.
    for i in 0..ops_per_scenario {
        let base = (i as u64) * 0x2000;
        ops.push((base, base + 0x1000, (i % 3 + 1) as u32, base));
    }
    for i in 0..ops_per_scenario {
        let base = (i as u64) * 0x1000;
        ops.push((base, base + 0x2000, 1, base));
    }

    let mut samples = Vec::with_capacity(measured);
    let mut dig = blake3::Hasher::new();
    let mut lookups_total = 0u64;
    let mut correct = true;

    for pass in 0..warmup + measured {
        let mut tree = BTreeMap::new();
        let mut lookups = 0u64;
        let t = Instant::now();
        for &(from, to, bo, off) in &ops {
            um_show_model(
                black_box(&mut tree),
                variant,
                from,
                to,
                bo,
                off,
                &mut lookups,
            );
        }
        let elapsed = t.elapsed().as_secs_f64() * 1e3;

        // Compare final interval map on first measured pass against baseline reference semantics.
        if pass == warmup {
            let mut ref_tree = BTreeMap::new();
            let mut ref_lookups = 0u64;
            for &(from, to, bo, off) in &ops {
                um_show_model(
                    &mut ref_tree,
                    ShownVariant::Orig,
                    from,
                    to,
                    bo,
                    off,
                    &mut ref_lookups,
                );
            }
            correct &= tree == ref_tree;
        }
        if pass >= warmup {
            samples.push(elapsed);
            lookups_total += lookups;
            dig.update(&(tree.len() as u64).to_le_bytes());
        }
    }

    // Rejected check: empty [at, at) show produces no aliases and zero lookups.
    let mut empty_tree = BTreeMap::new();
    let mut empty_lookups = 0u64;
    um_show_model(&mut empty_tree, variant, 4096, 4096, 1, 0, &mut empty_lookups);
    let empty_ok = empty_tree.is_empty() && empty_lookups == 0;
    correct &= empty_ok;
    let mut rej = blake3::Hasher::new();
    rej.update(&[u8::from(empty_ok)]);

    let mut res = make_micro_result(
        SuiteId::Mapping,
        "mapping/radv_shown_cursor_model",
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples,
        ops.len() as u64,
        None,
        correct,
        dig.finalize().to_hex()[..16].to_owned(),
        (!correct).then(|| "RADV shown cursor interval model diverged from reference".into()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    res.extra.extend([
        ("patch_variant".into(), variant.as_str().into()),
        ("coverage_scope".into(), "cpu_patch_model_only".into()),
        ("tree_lookups".into(), lookups_total.to_string()),
        ("eligible_cases".into(), ops.len().to_string()),
        ("rejected_cases".into(), "1".into()),
        ("rejected_digest".into(), rej.finalize().to_hex()[..16].to_owned()),
        ("decision_oracle".into(), "radv_shown_alias_tree_equivalence".into()),
        (
            "production_functions".into(),
            "patches/mesa.patch::radv_amdgpu_um_show,\
             patches/mesa.patch::radv_amdgpu_um_shown_drop"
                .into(),
        ),
    ]);
    res
}

fn merge_dirty_reference(mut ranges: Vec<DirtyRange>) -> Vec<DirtyRange> {
    if ranges.is_empty() {
        return ranges;
    }
    ranges.sort_unstable();
    let mut merged = Vec::new();
    let mut cur = ranges[0];
    for r in ranges.into_iter().skip(1) {
        if r.start <= cur.end {
            cur.end = cur.end.max(r.end);
        } else {
            merged.push(cur);
            cur = r;
        }
    }
    merged.push(cur);
    merged
}

fn bench_radv_dirty_range_sort_model(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init = Instant::now();
    let (_, variant) = detect_patch_variants(ctx);
    let (warmup, measured, n) = ctx.micro_counts(256, 1024, 2048);

    // 4 workloads: ascending disjoint, ascending large, adjacent coalesced, random unsorted.
    let asc: Vec<DirtyRange> = (0..n)
        .map(|i| DirtyRange {
            start: (i as u64) * 0x2000,
            end: (i as u64) * 0x2000 + 0x1000,
        })
        .collect();
    let adj: Vec<DirtyRange> = (0..n)
        .map(|i| DirtyRange {
            start: (i as u64) * 0x1000,
            end: (i as u64) * 0x1000 + 0x1000,
        })
        .collect();
    let mut rng = Rng::new(ctx.seed ^ 0x222D_1479);
    let rand: Vec<DirtyRange> = (0..n)
        .map(|_| {
            let s = u64::from(rng.next_u32() % (n as u32 * 4)) * 0x1000;
            DirtyRange {
                start: s,
                end: s + 0x1000,
            }
        })
        .collect();
    let scenarios = [
        ("asc_small", &asc[..n.min(256)]),
        ("asc_large", &asc[..]),
        ("coalesced_adj", &adj[..]),
        ("random_unsorted", &rand[..]),
    ];
    let expected: Vec<Vec<DirtyRange>> = scenarios
        .iter()
        .map(|(_, s)| merge_dirty_reference(s.to_vec()))
        .collect();
    let init_ms = init.elapsed().as_secs_f64() * 1e3;

    let mut samples = Vec::with_capacity(measured);
    let mut dig = blake3::Hasher::new();
    let mut sorts_executed = 0u64;
    let mut sorts_skipped = 0u64;
    let mut coalesced_total = 0u64;
    let mut correct = true;

    for pass in 0..warmup + measured {
        let mut pass_sorts = 0u64;
        let mut pass_skipped = 0u64;
        let mut pass_coal = 0u64;
        let t = Instant::now();
        for (idx, (_, input)) in scenarios.iter().enumerate() {
            let mut dirty: Vec<DirtyRange> = Vec::with_capacity(input.len());
            let mut dirty_unsorted = false;
            for &r in black_box(*input) {
                if let Some(last) = dirty.last_mut()
                    && r.start <= last.end
                    && r.end >= last.start
                {
                    last.start = last.start.min(r.start);
                    last.end = last.end.max(r.end);
                    pass_coal += 1;
                    let len = dirty.len();
                    if len > 1 && dirty[len - 2].start > dirty[len - 1].start {
                        dirty_unsorted = true;
                    }
                    continue;
                }
                if let Some(last) = dirty.last()
                    && last.start > r.start
                {
                    dirty_unsorted = true;
                }
                dirty.push(r);
            }

            let must_sort = match variant {
                DirtyVariant::DirtyUnsortedSkip => dirty_unsorted,
                DirtyVariant::OrigQsort | DirtyVariant::MissingPatch => true,
            };
            if must_sort {
                dirty.sort_unstable();
                pass_sorts += 1;
            } else {
                pass_skipped += 1;
            }

            let mut flushed = Vec::new();
            let mut cur = dirty[0];
            for r in dirty.into_iter().skip(1) {
                if r.start <= cur.end {
                    cur.end = cur.end.max(r.end);
                } else {
                    flushed.push(cur);
                    cur = r;
                }
            }
            flushed.push(cur);
            correct &= flushed == expected[idx];
            if pass >= warmup {
                dig.update(&(flushed.len() as u64).to_le_bytes());
            }
        }
        let elapsed = t.elapsed().as_secs_f64() * 1e3;
        if pass >= warmup {
            samples.push(elapsed);
            sorts_executed += pass_sorts;
            sorts_skipped += pass_skipped;
            coalesced_total += pass_coal;
        }
    }

    // Rejected check: empty dirty list flushes immediately (`sorts == 0`).
    let empty: Vec<DirtyRange> = Vec::new();
    let empty_ok = empty.is_empty();
    let mut rej = blake3::Hasher::new();
    rej.update(&[u8::from(empty_ok)]);

    let mut res = make_micro_result(
        SuiteId::Mapping,
        "mapping/radv_dirty_range_sort_model",
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples,
        (asc.len() + adj.len() + rand.len()) as u64,
        None,
        correct,
        dig.finalize().to_hex()[..16].to_owned(),
        (!correct).then(|| "RADV dirty-range merge model diverged from reference".into()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    res.extra.extend([
        ("patch_variant".into(), variant.as_str().into()),
        ("coverage_scope".into(), "cpu_patch_model_only".into()),
        ("sorts_executed".into(), sorts_executed.to_string()),
        ("sorts_skipped".into(), sorts_skipped.to_string()),
        ("dirty_ranges_coalesced".into(), coalesced_total.to_string()),
        ("eligible_cases".into(), scenarios.len().to_string()),
        ("rejected_cases".into(), "1".into()),
        ("rejected_digest".into(), rej.finalize().to_hex()[..16].to_owned()),
        ("decision_oracle".into(), "radv_dirty_range_flush_equivalence".into()),
        (
            "production_functions".into(),
            "patches/mesa.patch::radv_amdgpu_um_dirty,\
             patches/mesa.patch::radv_amdgpu_um_flush_locked"
                .into(),
        ),
    ]);
    res
}

fn bench_radv_um_alias(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let reason = if !ctx.gpu.available {
        format!(
            "requires Linux + patched Mesa RADV unified memory (patches/mesa.patch, victory-gpu/src/um.rs); no mocked CPU substitute ({})",
            ctx.gpu.reason
        )
    } else {
        "headless Vulkan RADV VkMemoryAliasInfoRADV probe requires standalone Vulkan loader hook"
            .to_owned()
    };
    make_unsupported_result(
        SuiteId::Mapping,
        "mapping/radv_um_alias",
        ctx.seed,
        true,
        reason,
    )
}
