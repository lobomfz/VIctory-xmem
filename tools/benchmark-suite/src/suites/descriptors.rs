use std::hint::black_box;
use std::time::Instant;

use crate::adapter::AdapterOutcome;
use crate::env::current_rss_bytes;
use crate::fixtures::synthetic_shader_corpus;
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_error_result, make_micro_result, make_unsupported_result};

pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![
        bench_shader_resource_tracking(ctx),
        bench_d3d12x_heap_and_copy(ctx),
        super::descriptor_spans::bench(ctx),
    ]
}

fn bench_shader_resource_tracking(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let corpus = synthetic_shader_corpus();
    let (warmup, measured, repeats) = ctx.micro_counts(4, 16, 40);
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    for _ in 0..warmup {
        for (_, container) in &corpus.items {
            if let Err(e) = ctx.adapter.track_shader_descriptors(container) {
                return make_error_result(
                    SuiteId::Descriptors,
                    "descriptors/shader_resource_tracking",
                    ctx.seed,
                    false,
                    format!("resource tracking warmup failed: {e:#}"),
                );
            }
        }
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut expected = None;
    let mut correctness_ok = true;
    for _ in 0..measured {
        let mut checksum = 0u64;
        let t = Instant::now();
        for _ in 0..repeats {
            for (_, container) in &corpus.items {
                match ctx.adapter.track_shader_descriptors(black_box(container)) {
                    Ok(sig) => checksum = checksum.wrapping_add(sig),
                    Err(e) => {
                        return make_error_result(
                            SuiteId::Descriptors,
                            "descriptors/shader_resource_tracking",
                            ctx.seed,
                            false,
                            format!("resource tracking failed: {e:#}"),
                        );
                    }
                }
            }
        }
        samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        if let Some(exp) = expected {
            if exp != checksum {
                correctness_ok = false;
            }
        } else {
            expected = Some(checksum);
        }
    }

    make_micro_result(
        SuiteId::Descriptors,
        "descriptors/shader_resource_tracking",
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples_ms,
        (corpus.items.len() * repeats) as u64,
        None,
        correctness_ok,
        format!("{:016x}", expected.unwrap_or(0)),
        (!correctness_ok).then(|| "resource tracking checksum mismatch".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    )
}

fn bench_d3d12x_heap_and_copy(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let (warmup, measured, view_slots) = ctx.micro_counts(4096, 16384, 32768);
    let sampler_slots = 2048usize;
    let copy_count = view_slots;

    for _ in 0..warmup {
        match ctx
            .adapter
            .descriptor_heap_exercise(view_slots, sampler_slots, copy_count)
        {
            AdapterOutcome::Unsupported(reason) => {
                return make_unsupported_result(
                    SuiteId::Descriptors,
                    "descriptors/d3d12x_heap_and_copy",
                    ctx.seed,
                    false,
                    reason,
                );
            }
            AdapterOutcome::Ok(Err(e)) => {
                return make_error_result(
                    SuiteId::Descriptors,
                    "descriptors/d3d12x_heap_and_copy",
                    ctx.seed,
                    false,
                    format!("descriptor heap warmup failed: {e:#}"),
                );
            }
            AdapterOutcome::Ok(Ok(_)) => {}
        }
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut expected = None;
    let mut correctness_ok = true;
    let mut total_ops = 0u64;
    let mut total_bytes = 0u64;

    for _ in 0..measured {
        let t = Instant::now();
        match ctx
            .adapter
            .descriptor_heap_exercise(view_slots, sampler_slots, copy_count)
        {
            AdapterOutcome::Unsupported(reason) => {
                return make_unsupported_result(
                    SuiteId::Descriptors,
                    "descriptors/d3d12x_heap_and_copy",
                    ctx.seed,
                    false,
                    reason,
                );
            }
            AdapterOutcome::Ok(Ok(out)) => {
                samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                total_ops = (out.slots_written + out.slots_copied) as u64;
                total_bytes = (view_slots as u64 * 32 * 2) + (sampler_slots as u64 * 16);
                if let Some(exp) = expected {
                    if exp != out.checksum {
                        correctness_ok = false;
                    }
                } else {
                    expected = Some(out.checksum);
                }
            }
            AdapterOutcome::Ok(Err(e)) => {
                return make_error_result(
                    SuiteId::Descriptors,
                    "descriptors/d3d12x_heap_and_copy",
                    ctx.seed,
                    false,
                    format!("descriptor heap error: {e:#}"),
                );
            }
        }
    }

    make_micro_result(
        SuiteId::Descriptors,
        "descriptors/d3d12x_heap_and_copy",
        ctx.seed,
        false,
        0.0,
        0.0,
        warmup,
        samples_ms,
        total_ops,
        Some(total_bytes),
        correctness_ok,
        format!("{:016x}", expected.unwrap_or(0)),
        (!correctness_ok).then(|| "descriptor record checksum mismatch".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    )
}
