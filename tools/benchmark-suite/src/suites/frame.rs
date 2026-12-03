use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

use crate::adapter::AdapterOutcome;
use crate::env::current_rss_bytes;
use crate::fixtures::{
    build_synthetic_bvh_scene, synthetic_shader_corpus, synthetic_streaming_jobs,
    synthetic_texture_jobs,
};
use crate::protocol::{BenchStatus, BenchmarkResult, FrameSample, Profile, SuiteId, workload_version};
use crate::stats::summarize_frames;
use crate::suites::RunCtx;
use crate::suites::mapping::run_mapping_workload;
use crate::suites::raytracing::traverse_scene;
use crate::suites::sync::run_worker_fence_sync;

pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![bench_synthetic_frame_workload(ctx)]
}

/// Repeated synthetic frame workload executing real production subsystems
/// (descriptors, texture layout + detile streaming, BVH build + traversal,
/// shader translation/cache, mapping coalescing, and fence/queue sync)
/// with zero artificial delays.
fn bench_synthetic_frame_workload(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let (default_warmup, measured_frames) = ctx.profile.frame_counts();
    let warmup_frames = ctx.warmup_override.unwrap_or(default_warmup);

    let (tex_count, stream_count, tri_count, ray_count, desc_slots, map_ops, sync_tasks) =
        match ctx.profile {
            Profile::Quick => (128usize, 6usize, 256usize, 256usize, 512usize, 128usize, 32usize),
            Profile::Standard => (256, 12, 512, 512, 1024, 256, 64),
            Profile::Full => (512, 20, 1024, 1024, 2048, 512, 96),
        };

    let tex_jobs = synthetic_texture_jobs(ctx.seed, tex_count);
    let (stream_jobs, stream_payloads) = synthetic_streaming_jobs(ctx.seed, stream_count);
    let corpus = synthetic_shader_corpus();
    let cache_dir = match tempfile::tempdir() {
        Ok(d) => d,
        Err(e) => {
            return crate::suites::make_error_result(
                SuiteId::Frame,
                "frame/synthetic_workload",
                ctx.seed,
                false,
                format!("tempdir error: {e}"),
            );
        }
    };
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    // One-time compile phase measurement (translating 1 shader to prime host pipeline).
    let compile_t = Instant::now();
    if let Err(e) = ctx.adapter.translate_shader(&corpus.items[1].1) {
        return crate::suites::make_error_result(
            SuiteId::Frame,
            "frame/synthetic_workload",
            ctx.seed,
            false,
            format!("shader compile failed: {e:#}"),
        );
    }
    let compile_ms = compile_t.elapsed().as_secs_f64() * 1000.0;

    let execute_frame = |frame_idx: usize| -> Result<(FrameSample, u64), String> {
        let frame_t = Instant::now();
        let mut checksum = 0u64;

        // 1. Shader descriptor tracking (+ D3D12.X heap copy when on Windows target)
        let shader_bytes = &corpus.items[frame_idx % corpus.items.len()].1;
        checksum ^= ctx
            .adapter
            .track_shader_descriptors(shader_bytes)
            .map_err(|e| format!("descriptor tracking failed: {e:#}"))?;
        match ctx
            .adapter
            .descriptor_heap_exercise(desc_slots, 128, desc_slots / 2)
        {
            AdapterOutcome::Ok(Ok(out)) => checksum ^= out.checksum,
            AdapterOutcome::Ok(Err(e)) => return Err(format!("descriptors failed: {e:#}")),
            AdapterOutcome::Unsupported(_) => {}
        }

        // 2. Texture layouts + real detile streaming queue
        let lay = ctx
            .adapter
            .texture_layout_batch(&tex_jobs)
            .map_err(|e| format!("texture layout failed: {e:#}"))?;
        let det = ctx
            .adapter
            .texture_tile_detile_batch(&stream_jobs, &stream_payloads)
            .map_err(|e| format!("texture streaming failed: {e:#}"))?;
        if !det.exact_roundtrip {
            return Err("texture streaming roundtrip corruption".to_owned());
        }
        checksum ^= lay.checksum.wrapping_add(det.checksum);

        // 3. BVH build + ray traversal (if exposed on this fork/commit)
        let scene = build_synthetic_bvh_scene(ctx.seed ^ (frame_idx as u64 & 3), tri_count, ray_count);
        if let Ok((tested, hits, _)) = traverse_scene(ctx.adapter, &scene) {
            checksum ^= tested.wrapping_add(hits << 16);
        }

        // 4. Periodic shader cache lookup / translation
        let shader_ref = [&corpus.items[frame_idx % corpus.items.len()].1[..]];
        let cache_ck = ctx
            .adapter
            .pipeline_cache_roundtrip(cache_dir.path(), &shader_ref)
            .map_err(|e| format!("pipeline cache failed: {e:#}"))?;
        checksum ^= cache_ck;

        // 5. Mapping directory update
        let (_, _, map_ck, map_ok) = run_mapping_workload(ctx.seed ^ (frame_idx as u64 & 7), map_ops);
        if !map_ok {
            return Err("mapping invariant failed".to_owned());
        }
        checksum ^= map_ck;

        let cpu_only_elapsed_ms = frame_t.elapsed().as_secs_f64() * 1000.0;

        // 6. Real worker-pool / XTaskQueue + fence synchronization stage
        let sync_ms = match ctx.adapter.sync_fence_and_queue(sync_tasks, 4) {
            AdapterOutcome::Ok(Ok(out)) => {
                if out.tasks_completed != sync_tasks {
                    return Err("sync task count mismatch".to_owned());
                }
                checksum ^= out.fence_signals;
                out.sync_ms
            }
            AdapterOutcome::Ok(Err(e)) => return Err(format!("sync failed: {e:#}")),
            AdapterOutcome::Unsupported(_) => {
                let (done, fence, ms) = run_worker_fence_sync(sync_tasks, 2);
                if done != sync_tasks {
                    return Err("worker sync count mismatch".to_owned());
                }
                checksum ^= fence;
                ms
            }
        };

        let frame_ms = frame_t.elapsed().as_secs_f64() * 1000.0;
        let sample = FrameSample {
            round: ctx.round,
            frame_index: frame_idx,
            frame_ms,
            cpu_ms: cpu_only_elapsed_ms,
            gpu_ms: None,
            sync_ms,
            rss_bytes: current_rss_bytes(),
            vram_bytes: None,
        };
        Ok((sample, checksum))
    };

    for w in 0..warmup_frames {
        match execute_frame(w) {
            Ok((s, ck)) => {
                black_box((s.frame_ms, ck));
            }
            Err(err) => {
                return crate::suites::make_error_result(
                    SuiteId::Frame,
                    "frame/synthetic_workload",
                    ctx.seed,
                    false,
                    err,
                );
            }
        }
    }

    let mut frame_samples = Vec::with_capacity(measured_frames);
    let mut samples_ms = Vec::with_capacity(measured_frames);
    let mut running_digest = 0u64;
    for f in 0..measured_frames {
        match execute_frame(f) {
            Ok((s, ck)) => {
                samples_ms.push(s.frame_ms);
                frame_samples.push(s);
                running_digest ^= ck.rotate_left((f % 64) as u32);
            }
            Err(err) => {
                return crate::suites::make_error_result(
                    SuiteId::Frame,
                    "frame/synthetic_workload",
                    ctx.seed,
                    false,
                    err,
                );
            }
        }
    }

    let frame_metrics = summarize_frames(&frame_samples);
    BenchmarkResult {
        suite: SuiteId::Frame.as_str().to_owned(),
        name: "frame/synthetic_workload".to_owned(),
        workload_version: workload_version(SuiteId::Frame),
        seed: ctx.seed,
        is_gpu: false,
        status: BenchStatus::Passed,
        reason: (!ctx.gpu.available).then(|| format!("CPU subsystems only ({})", ctx.gpu.reason)),
        correctness_ok: true,
        correctness_digest: format!("{running_digest:016x}"),
        init_ms,
        compile_ms,
        warmup_iters: warmup_frames,
        measured_iters: measured_frames,
        samples_ms,
        frame_metrics: Some(frame_metrics),
        micro_metrics: None,
        frame_samples,
        extra: BTreeMap::new(),
    }
}
