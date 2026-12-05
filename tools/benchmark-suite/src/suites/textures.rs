use std::hint::black_box;
use std::time::Instant;

use crate::env::current_rss_bytes;
use crate::fixtures::{synthetic_streaming_jobs, synthetic_texture_jobs};
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_error_result, make_micro_result, make_unsupported_result};

pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![
        bench_layout_thousands(ctx),
        bench_tile_detile_streaming(ctx),
        super::texture_policy::bench_bake_sources(ctx),
        super::gpu_written_policy::bench(ctx),
        super::texture_queue::bench(ctx),
        super::texture_queue::bench_lifecycle(ctx),
        bench_gpu_upload(ctx),
    ]
}

fn bench_layout_thousands(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let (warmup, measured, count) = ctx.micro_counts(4096, 16_384, 50_000);
    let jobs = synthetic_texture_jobs(ctx.seed, count);
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    for _ in 0..warmup {
        if let Err(e) = ctx.adapter.texture_layout_batch(&jobs) {
            return make_error_result(
                SuiteId::Textures,
                "textures/layout_thousands",
                ctx.seed,
                false,
                format!("texture layout failed: {e:#}"),
            );
        }
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut expected = None;
    let mut correctness_ok = true;
    for _ in 0..measured {
        let t = Instant::now();
        match ctx.adapter.texture_layout_batch(black_box(&jobs)) {
            Ok(out) => {
                samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                if out.size_bytes == 0 {
                    correctness_ok = false;
                }
                if let Some(exp) = expected {
                    if exp != out.checksum {
                        correctness_ok = false;
                    }
                } else {
                    expected = Some(out.checksum);
                }
            }
            Err(e) => {
                return make_error_result(
                    SuiteId::Textures,
                    "textures/layout_thousands",
                    ctx.seed,
                    false,
                    format!("texture layout failed: {e:#}"),
                );
            }
        }
    }

    make_micro_result(
        SuiteId::Textures,
        "textures/layout_thousands",
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples_ms,
        count as u64,
        None,
        correctness_ok,
        format!("{:016x}", expected.unwrap_or(0)),
        (!correctness_ok).then(|| "layout checksum mismatch".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    )
}

fn bench_tile_detile_streaming(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let (warmup, measured, count) = ctx.micro_counts(24, 96, 192);
    let (jobs, payloads) = synthetic_streaming_jobs(ctx.seed, count);
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    for _ in 0..warmup {
        match ctx.adapter.texture_tile_detile_batch(&jobs, &payloads) {
            Ok(out) => {
                if !out.exact_roundtrip {
                    return make_error_result(
                        SuiteId::Textures,
                        "textures/tile_detile_streaming",
                        ctx.seed,
                        false,
                        "tile->detile roundtrip mismatch during warmup",
                    );
                }
            }
            Err(e) => {
                return make_error_result(
                    SuiteId::Textures,
                    "textures/tile_detile_streaming",
                    ctx.seed,
                    false,
                    format!("tile/detile failed: {e:#}"),
                );
            }
        }
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut expected = None;
    let mut correctness_ok = true;
    let mut bytes_processed = 0u64;
    for _ in 0..measured {
        let t = Instant::now();
        match ctx
            .adapter
            .texture_tile_detile_batch(black_box(&jobs), black_box(&payloads))
        {
            Ok(out) => {
                samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                bytes_processed = out.bytes_processed;
                if !out.exact_roundtrip {
                    correctness_ok = false;
                }
                if let Some(exp) = expected {
                    if exp != out.checksum {
                        correctness_ok = false;
                    }
                } else {
                    expected = Some(out.checksum);
                }
            }
            Err(e) => {
                return make_error_result(
                    SuiteId::Textures,
                    "textures/tile_detile_streaming",
                    ctx.seed,
                    false,
                    format!("tile/detile failed: {e:#}"),
                );
            }
        }
    }

    make_micro_result(
        SuiteId::Textures,
        "textures/tile_detile_streaming",
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples_ms,
        count as u64,
        Some(bytes_processed),
        correctness_ok,
        format!("{:016x}", expected.unwrap_or(0)),
        (!correctness_ok).then(|| "tile/detile roundtrip bytes differed".to_owned()),
        None,
        None,
        None,
        Some(count as u64),
        current_rss_bytes(),
        None,
    )
}

fn bench_gpu_upload(ctx: &RunCtx<'_>) -> BenchmarkResult {
    make_unsupported_result(
        SuiteId::Textures,
        "textures/gpu_upload",
        ctx.seed,
        true,
        if ctx.gpu.available {
            "standalone D3D12 copy-queue texture upload probe requires Windows host device"
        } else {
            &ctx.gpu.reason
        },
    )
}
