use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

use crate::adapter::AdapterOutcome;
use crate::env::current_rss_bytes;
use crate::fixtures::{
    SynthBvhScene, TextureJob, build_synthetic_bvh_scene, synthetic_shader_corpus,
    synthetic_streaming_jobs, synthetic_texture_jobs,
};
use crate::protocol::{
    BenchStatus, BenchmarkResult, FrameSample, Profile, SuiteId, workload_version,
};
use crate::stats::summarize_frames;
use crate::suites::RunCtx;
use crate::suites::raytracing::traverse_scene;
use crate::suites::sync::run_worker_fence_sync;

pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![bench_synthetic_frame_workload(ctx)]
}

struct FrameOutput {
    sample: FrameSample,
    stages: [bool; 3],
    values: [u64; 10],
    closest: Vec<(u32, f32)>,
    shader: [u8; 32],
}

/// Repeated synthetic frame workload executing real production subsystems
/// (descriptors, texture layout + detile streaming, BVH build + traversal,
/// shader translation/cache, mapping coalescing, and fence/queue sync)
/// with zero artificial delays.
fn bench_synthetic_frame_workload(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let (default_warmup, measured_frames) = ctx.profile.frame_counts();
    let warmup_frames = ctx.warmup_override.unwrap_or(default_warmup);

    let (tex_count, stream_count, tri_count, ray_count, desc_slots, sync_tasks) = match ctx.profile
    {
        Profile::Quick => (128usize, 6usize, 256usize, 256usize, 512usize, 32usize),
        Profile::Standard => (256, 12, 512, 512, 1024, 64),
        Profile::Full => (512, 20, 1024, 1024, 2048, 96),
    };

    let tex_jobs = synthetic_texture_jobs(ctx.seed, tex_count);
    let (stream_jobs, stream_payloads) = synthetic_streaming_jobs(ctx.seed, stream_count);
    let corpus = synthetic_shader_corpus();
    let scenes = std::array::from_fn::<_, 4, _>(|i| {
        build_synthetic_bvh_scene(ctx.seed ^ i as u64, tri_count, ray_count)
    });
    let fixtures = fixture_digest(
        &tex_jobs,
        &stream_jobs,
        &stream_payloads,
        &corpus.items,
        &scenes,
    );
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

    let execute_frame = |frame_idx: usize| -> Result<FrameOutput, String> {
        let frame_t = Instant::now();
        let mut values = [0; 10];
        let mut stages = [false; 3];
        let mut closest = Vec::new();

        // 1. Shader descriptor tracking (+ D3D12.X heap copy when on Windows target)
        let shader_bytes = &corpus.items[frame_idx % corpus.items.len()].1;
        values[0] = ctx
            .adapter
            .track_shader_descriptors(shader_bytes)
            .map_err(|e| format!("descriptor tracking failed: {e:#}"))?;
        match ctx
            .adapter
            .descriptor_heap_exercise(desc_slots, 128, desc_slots / 2)
        {
            AdapterOutcome::Ok(Ok(out)) => {
                if out.slots_written != desc_slots + 128 || out.slots_copied != desc_slots / 2 {
                    return Err("descriptor operation count mismatch".to_owned());
                }
                values[1] = out.checksum;
                stages[0] = true;
            }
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
        values[2..6].copy_from_slice(&[
            lay.checksum,
            lay.size_bytes,
            det.checksum,
            det.bytes_processed,
        ]);

        // 3. BVH build + ray traversal (explicit Unsupported vs Err check — never swallow errors)
        match traverse_scene(ctx.adapter, &scenes[frame_idx % scenes.len()]) {
            AdapterOutcome::Ok(Ok((_, hits, rays))) => {
                if rays.len() != ray_count {
                    return Err("BVH ray count mismatch".to_owned());
                }
                values[6] = hits;
                closest = rays;
                stages[1] = true;
            }
            AdapterOutcome::Ok(Err(e)) => return Err(format!("BVH traversal failed: {e}")),
            AdapterOutcome::Unsupported(_) => {}
        }

        // 4. Real shader translation + pipeline cache lookup
        let shader_out = ctx
            .adapter
            .translate_shader(shader_bytes)
            .map_err(|e| format!("frame shader translate failed: {e:#}"))?;
        if shader_out.dxil_len < 64 {
            return Err("frame shader translation produced truncated DXIL".to_owned());
        }
        let shader_bytes_ref = [&shader_bytes[..]];
        let cache_ck = ctx
            .adapter
            .pipeline_cache_roundtrip(cache_dir.path(), &shader_bytes_ref)
            .map_err(|e| format!("pipeline cache failed: {e:#}"))?;
        values[7] = cache_ck;

        let cpu_only_elapsed_ms = frame_t.elapsed().as_secs_f64() * 1000.0;

        // 5. Real worker-pool / XTaskQueue + fence synchronization stage
        let sync_ms = match ctx.adapter.sync_fence_and_queue(sync_tasks, 4) {
            AdapterOutcome::Ok(Ok(out)) => {
                if out.tasks_completed != sync_tasks {
                    return Err("sync task count mismatch".to_owned());
                }
                values[8] = out.fence_signals;
                values[9] = out.tasks_completed as u64;
                stages[2] = true;
                out.sync_ms
            }
            AdapterOutcome::Ok(Err(e)) => return Err(format!("sync failed: {e:#}")),
            AdapterOutcome::Unsupported(_) => {
                let (done, fence, ms) = run_worker_fence_sync(sync_tasks, 2);
                if done != sync_tasks {
                    return Err("worker sync count mismatch".to_owned());
                }
                values[8] = fence;
                values[9] = done as u64;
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
        Ok(FrameOutput {
            sample,
            stages,
            values,
            closest,
            shader: shader_out.digest,
        })
    };

    let mut frame_samples = Vec::with_capacity(measured_frames);
    let mut samples_ms = Vec::with_capacity(measured_frames);
    let mut non_shader_digest = blake3::Hasher::new();
    let mut shader_digest = blake3::Hasher::new();
    let mut measured_shaders = vec![None; corpus.items.len()];
    let mut plan = None;
    for pass in 0..warmup_frames + measured_frames {
        let f = if pass < warmup_frames {
            pass
        } else {
            pass - warmup_frames
        };
        let output = match execute_frame(f) {
            Ok(output) if *plan.get_or_insert(output.stages) == output.stages => output,
            result => {
                let reason = result
                    .err()
                    .unwrap_or_else(|| "frame execution plan changed within a run".to_owned());
                return crate::suites::make_error_result(
                    SuiteId::Frame,
                    "frame/synthetic_workload",
                    ctx.seed,
                    false,
                    reason,
                );
            }
        };
        if pass < warmup_frames {
            black_box(output);
            continue;
        }
        samples_ms.push(output.sample.frame_ms);
        frame_samples.push(output.sample);
        for value in output.values {
            non_shader_digest.update(&value.to_le_bytes());
        }
        for (id, distance) in output.closest {
            non_shader_digest.update(&id.to_le_bytes());
            non_shader_digest.update(&distance.to_bits().to_le_bytes());
        }
        shader_digest.update(&output.shader);
        let observed = &mut measured_shaders[f % corpus.items.len()];
        if *observed.get_or_insert(output.shader) != output.shader {
            return crate::suites::make_error_result(
                SuiteId::Frame,
                "frame/synthetic_workload",
                ctx.seed,
                false,
                "frame DXIL digest changed between measurements",
            );
        }
    }

    // Separate un-timed structural verification of translated shader output.
    let shader_struct_valid =
        corpus
            .items
            .iter()
            .zip(measured_shaders)
            .all(|((_, bytes), observed)| {
                ctx.adapter.translate_shader_dxil(bytes).is_ok_and(|dxil| {
                    observed.is_none_or(|digest| digest == *blake3::hash(&dxil).as_bytes())
                        && crate::dxil_inspect::inspect_dxil(&dxil)
                            .is_ok_and(|m| m.structural_valid && m.total_instructions > 0)
                })
            });

    let [com_desc_active, bvh_active, com_sync_active] = plan.expect("nonzero frame profile");
    let mut active_stages = vec![
        "descriptors_track",
        "textures_layout_detile",
        "shader_translate",
        "pipeline_cache",
    ];
    let mut unsupported_stages = vec!["gpu_render_pass"];
    if bvh_active {
        active_stages.push("bvh_traverse");
    } else {
        unsupported_stages.push("bvh_traverse");
    }
    if com_desc_active {
        active_stages.push("d3d12x_descriptor_heaps");
    } else {
        unsupported_stages.push("d3d12x_descriptor_heaps");
    }
    if com_sync_active {
        active_stages.push("xasync_d3d12x_fence");
    } else {
        active_stages.push("synthetic_worker_fence_sync");
        unsupported_stages.push("xasync_d3d12x_fence");
    }

    let mut extra = BTreeMap::new();
    extra.insert("active_stages".to_owned(), active_stages.join(","));
    extra.insert(
        "unsupported_stages".to_owned(),
        unsupported_stages.join(","),
    );
    let non_shader_digest = non_shader_digest.finalize();
    extra.insert(
        "non_shader_digest".into(),
        non_shader_digest.to_hex().to_string(),
    );
    extra.insert("fixture_hash".into(), fixtures);
    extra.insert("operation_counts".into(), format!(
        "layouts={tex_count};detile={stream_count};triangles={};rays={};descriptor_writes={};descriptor_copies={};sync_tasks={sync_tasks};sync_workers={};shader_translations=1;cache_lookups=1",
        if bvh_active { tri_count } else { 0 }, if bvh_active { ray_count } else { 0 },
        if com_desc_active { desc_slots + 128 } else { 0 }, if com_desc_active { desc_slots / 2 } else { 0 },
        if com_sync_active { "adapter" } else { "2" },
    ));
    extra.insert(
        "structural_valid".to_owned(),
        shader_struct_valid.to_string(),
    );

    let frame_metrics = summarize_frames(&frame_samples);
    BenchmarkResult {
        suite: SuiteId::Frame.as_str().to_owned(),
        name: "frame/synthetic_workload".to_owned(),
        workload_version: workload_version(SuiteId::Frame),
        seed: ctx.seed,
        is_gpu: false,
        status: if shader_struct_valid {
            BenchStatus::Passed
        } else {
            BenchStatus::FailedCorrectness
        },
        reason: (!shader_struct_valid)
            .then(|| "frame shader DXIL structural verification failed".to_owned())
            .or_else(|| {
                (!ctx.gpu.available).then(|| format!("CPU subsystems only ({})", ctx.gpu.reason))
            }),
        correctness_ok: shader_struct_valid,
        correctness_digest: blake3::Hasher::new()
            .update(non_shader_digest.as_bytes())
            .update(shader_digest.finalize().as_bytes())
            .finalize()
            .to_hex()
            .to_string(),
        init_ms,
        compile_ms,
        warmup_iters: warmup_frames,
        measured_iters: measured_frames,
        samples_ms,
        run_medians_ms: Vec::new(),
        frame_metrics: Some(frame_metrics),
        micro_metrics: None,
        frame_samples,
        extra,
    }
}

fn fixture_digest(
    layout: &[TextureJob],
    streaming: &[TextureJob],
    payloads: &[Vec<u8>],
    shaders: &[(&str, Vec<u8>)],
    scenes: &[SynthBvhScene],
) -> String {
    let mut hash = blake3::Hasher::new();
    let mut field = |bytes: &[u8]| {
        hash.update(&(bytes.len() as u64).to_le_bytes())
            .update(bytes);
    };
    for jobs in [layout, streaming] {
        field(&(jobs.len() as u64).to_le_bytes());
        for j in jobs {
            let d = &j.desc;
            for value in [
                d.dimension as u32,
                d.width,
                d.height,
                d.depth_or_array,
                d.mips,
                d.format,
                d.samples,
                d.swizzle.0,
                j.pipes.pipes_log2,
                j.pipes.packers_log2,
                j.pipe_bank_xor,
                u32::from(j.priority),
            ] {
                field(&value.to_le_bytes());
            }
        }
    }
    for payload in payloads {
        field(payload);
    }
    for (name, bytes) in shaders {
        field(name.as_bytes());
        field(bytes);
    }
    for scene in scenes {
        for node in &scene.nodes {
            for word in node {
                field(&word.to_le_bytes());
            }
        }
        for kind in &scene.node_kinds {
            field(&kind.to_le_bytes());
        }
        for ids in &scene.leaf_tri_ids {
            for id in ids {
                field(&id.to_le_bytes());
            }
        }
        for &(origin, direction, extent) in &scene.rays {
            for value in origin.into_iter().chain(direction).chain([extent]) {
                field(&value.to_bits().to_le_bytes());
            }
        }
    }
    hash.finalize().to_hex().to_string()
}
