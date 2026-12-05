use std::hint::black_box;
use std::time::Instant;

use crate::adapter::AdapterOutcome;
use crate::env::current_rss_bytes;
use crate::fixtures::Rng;
use crate::gpu_bridge::RTBENCH_CASES;
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_error_result, make_micro_result, make_unsupported_result};

pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    let mut results = vec![
        bench_bandwidth_and_pointer_chase(ctx),
        bench_pipeline_cache(ctx),
        super::front_plan_bench::bench(ctx),
    ];
    results.extend(bench_gpu_guest_access(ctx));
    results
}

fn bench_bandwidth_and_pointer_chase(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let (warmup, measured, mb) = ctx.micro_counts(8, 32, 64);
    let words_len = mb * 1024 * 1024 / 8;
    let mut rng = Rng::new(ctx.seed ^ 0x4D45_4D4F);
    let mut src = Vec::<u64>::with_capacity(words_len);
    for i in 0..words_len {
        src.push(rng.next_u64() ^ (i as u64));
    }
    let mut dst = vec![0u64; words_len];

    // Strided pointer-chase table (2 MiB cache-busting stride permutation)
    let chase_len = 262_144usize; // 2 MiB of u64 indices
    let mut chase = vec![0usize; chase_len];
    let stride = 97usize; // coprime to power-of-two chase_len
    for i in 0..chase_len {
        chase[i] = (i + stride) % chase_len;
    }
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    let run_once = |src: &[u64], dst: &mut [u64]| -> (u64, u64) {
        dst.copy_from_slice(src);
        let mut sum = 0u64;
        for &w in dst.iter().step_by(64) {
            sum = sum.wrapping_add(w);
        }
        let mut idx = 0usize;
        for _ in 0..131_072 {
            idx = chase[idx];
            sum = sum.wrapping_add(idx as u64);
        }
        (sum, idx as u64)
    };

    let mut expected_sum = None;
    for _ in 0..warmup {
        let (s, _) = run_once(&src, &mut dst);
        black_box(s);
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut correctness_ok = true;
    for _ in 0..measured {
        let t = Instant::now();
        let (sum, _) = run_once(black_box(&src), black_box(&mut dst));
        samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        if dst != src {
            correctness_ok = false;
        }
        if let Some(exp) = expected_sum {
            if exp != sum {
                correctness_ok = false;
            }
        } else {
            expected_sum = Some(sum);
        }
    }

    let bytes = (words_len * 8 * 2) as u64; // read + write
    let ops = (words_len / 64 + 131_072) as u64;
    make_micro_result(
        SuiteId::Memory,
        "memory/bandwidth_seq_and_strided",
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples_ms,
        ops,
        Some(bytes),
        correctness_ok,
        format!("{:016x}", expected_sum.unwrap_or(0)),
        (!correctness_ok).then(|| "memory copy or pointer-chase checksum mismatch".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    )
}

fn bench_pipeline_cache(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let (warmup, measured, blob_count) = ctx.micro_counts(16, 48, 96);
    let mut rng = Rng::new(ctx.seed ^ 0x4341_4348);
    let blobs: Vec<Vec<u8>> = (0..blob_count)
        .map(|i| {
            let len = 4096 + (i % 4) * 2048;
            let mut b = vec![0u8; len];
            for chunk in b.chunks_exact_mut(8) {
                chunk.copy_from_slice(&rng.next_u64().to_le_bytes());
            }
            b
        })
        .collect();
    let refs: Vec<&[u8]> = blobs.iter().map(Vec::as_slice).collect();
    let total_bytes: u64 = blobs.iter().map(|b| b.len() as u64).sum();
    let tmp = match tempfile::tempdir() {
        Ok(d) => d,
        Err(e) => {
            return make_error_result(
                SuiteId::Memory,
                "memory/pipeline_cache_blake3",
                ctx.seed,
                false,
                format!("tempdir failed: {e}"),
            );
        }
    };
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    // Warm-up populates the content-addressed cache; measured iterations time
    // BLAKE3 key computation + cache hit lookups under `ensure_outside_repo`.
    for _ in 0..warmup {
        if let Err(e) = ctx.adapter.pipeline_cache_roundtrip(tmp.path(), &refs) {
            return make_error_result(
                SuiteId::Memory,
                "memory/pipeline_cache_blake3",
                ctx.seed,
                false,
                format!("pipeline cache error: {e:#}"),
            );
        }
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut expected = None;
    let mut correctness_ok = true;
    for _ in 0..measured {
        let t = Instant::now();
        match ctx.adapter.pipeline_cache_roundtrip(tmp.path(), &refs) {
            Ok(ck) => {
                samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                if let Some(exp) = expected {
                    if exp != ck {
                        correctness_ok = false;
                    }
                } else {
                    expected = Some(ck);
                }
            }
            Err(e) => {
                return make_error_result(
                    SuiteId::Memory,
                    "memory/pipeline_cache_blake3",
                    ctx.seed,
                    false,
                    format!("pipeline cache error: {e:#}"),
                );
            }
        }
    }

    make_micro_result(
        SuiteId::Memory,
        "memory/pipeline_cache_blake3",
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples_ms,
        blob_count as u64,
        Some(total_bytes),
        correctness_ok,
        format!("{:016x}", expected.unwrap_or(0)),
        (!correctness_ok).then(|| "cache byte-size checksum mismatch".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    )
}

fn bench_gpu_guest_access(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    let unavailable = |reason: &str| {
        RTBENCH_CASES
            .iter()
            .map(|name| {
                make_unsupported_result(
                    SuiteId::Memory,
                    &format!("memory/{name}"),
                    ctx.seed,
                    true,
                    reason,
                )
            })
            .collect()
    };
    if !ctx.gpu.available {
        return unavailable(&ctx.gpu.reason);
    }
    match ctx.adapter.run_gpu_rtbench(ctx.repo_root, ctx.gpu) {
        AdapterOutcome::Unsupported(reason) => unavailable(&reason),
        AdapterOutcome::Ok(Ok(run)) => RTBENCH_CASES
            .into_iter()
            .zip(run.samples_ms)
            .map(|(name, samples)| {
                let gpu_avg = crate::stats::mean(&samples);
                let mut result = make_micro_result(
                    SuiteId::Memory,
                    &format!("memory/{name}"),
                    ctx.seed,
                    true,
                    0.0,
                    0.0,
                    1,
                    samples,
                    u64::from(run.threads) * u64::from(run.steps),
                    None,
                    true,
                    run.digest.clone(),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                );
                if let Some(metrics) = &mut result.micro_metrics {
                    metrics.gpu_time_ms = Some(gpu_avg);
                    metrics.cpu_time_ms = 0.0;
                }
                result.extra.extend([
                    ("gpu_mode".into(), run.mode.clone()),
                    ("gpu_adapter".into(), run.adapter.clone()),
                    ("gpu_device_id".into(), run.device_id.clone()),
                    (
                        "gpu_workload".into(),
                        format!("{}x{}x{}", run.nodes, run.threads, run.steps),
                    ),
                    ("time_source".into(), "d3d12_queue_timestamps".into()),
                    ("validated_lanes".into(), "8".into()),
                ]);
                result
            })
            .collect(),
        AdapterOutcome::Ok(Err(e)) => RTBENCH_CASES
            .iter()
            .map(|name| {
                make_error_result(
                    SuiteId::Memory,
                    &format!("memory/{name}"),
                    ctx.seed,
                    true,
                    format!("{e:#}"),
                )
            })
            .collect(),
    }
}
