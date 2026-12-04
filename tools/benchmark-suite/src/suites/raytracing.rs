use std::hint::black_box;
use std::time::Instant;

use crate::adapter::{AdapterOutcome, BenchmarkAdapter};
use crate::env::current_rss_bytes;
use crate::fixtures::{SynthBvhScene, build_synthetic_bvh_scene};
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_error_result, make_micro_result, make_unsupported_result};

const BVH_NONE: u32 = 0xffff_ffff;

pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    let mut results = vec![
        bench_bvh_build_and_traverse(ctx),
        super::rt_freed_bench::bench(ctx),
        bench_gpu_hw_node_probe(ctx),
    ];
    results.extend(super::rt_freed_bench::index_benches(ctx));
    results.extend(super::rt_freed_bench::gate_benches(ctx));
    results.extend(super::rt_remap_bench::benches(ctx));
    results
}

pub fn traverse_scene(
    adapter: &dyn BenchmarkAdapter,
    scene: &SynthBvhScene,
) -> AdapterOutcome<Result<(u64, u64, Vec<(u32, f32)>), String>> {
    let mut tested_nodes = 0u64;
    let mut hits = 0u64;
    let mut closest = Vec::with_capacity(scene.rays.len());
    let mut stack = Vec::with_capacity(64);
    if scene.nodes.is_empty() || scene.node_kinds.len() != scene.nodes.len() {
        return AdapterOutcome::Ok(Err("invalid empty or malformed BVH scene".to_owned()));
    }

    for &(origin, dir, initial_extent) in &scene.rays {
        let mut best_t = initial_extent;
        let mut best_id = u32::MAX;
        stack.clear();
        stack.push((0usize, scene.node_kinds[0]));

        while let Some((node_idx, kind)) = stack.pop() {
            if node_idx >= scene.nodes.len() {
                return AdapterOutcome::Ok(Err(format!(
                    "BVH node index {node_idx} out of bounds (len={})",
                    scene.nodes.len()
                )));
            }
            tested_nodes += 1;
            let res = match adapter.bvh_intersect_node(
                &scene.nodes[node_idx],
                kind,
                origin,
                dir,
                best_t,
                true,
            ) {
                AdapterOutcome::Ok(r) => r,
                AdapterOutcome::Unsupported(msg) => return AdapterOutcome::Unsupported(msg),
            };
            if kind == 5 || kind == 4 {
                for &cptr in res.iter().rev() {
                    if cptr != BVH_NONE {
                        let cidx = (cptr >> 3) as usize;
                        if cidx >= scene.nodes.len() {
                            return AdapterOutcome::Ok(Err(format!(
                                "BVH child pointer node {cidx} out of bounds (len={})",
                                scene.nodes.len()
                            )));
                        }
                        let ckind = cptr & 7;
                        stack.push((cidx, ckind));
                    }
                }
            } else if kind <= 3 {
                let t_num = f32::from_bits(res[0]);
                let det = f32::from_bits(res[1]);
                if t_num.is_finite() && det != 0.0 {
                    let t = t_num / det;
                    if (0.0..best_t).contains(&t) {
                        best_t = t;
                        best_id = scene.leaf_tri_ids[node_idx][kind as usize];
                    }
                }
            }
        }
        if best_id != u32::MAX {
            hits += 1;
        }
        closest.push((best_id, best_t));
    }

    AdapterOutcome::Ok(Ok((tested_nodes, hits, closest)))
}

fn validate_parity(
    adapter: &dyn BenchmarkAdapter,
    scene: &SynthBvhScene,
    bvh_closest: &[(u32, f32)],
    check_rays: usize,
) -> Result<(), String> {
    for (r_idx, &(origin, dir, extent)) in scene.rays.iter().take(check_rays).enumerate() {
        let mut ref_t = extent;
        let mut ref_id = u32::MAX;
        for tri in &scene.triangles {
            let res = match adapter.bvh_intersect_triangle(&tri.verts, origin, dir, extent) {
                AdapterOutcome::Ok(r) => r,
                AdapterOutcome::Unsupported(msg) => return Err(msg),
            };
            let t_num = res[0];
            let det = res[1];
            if t_num.is_finite() && det != 0.0 {
                let t = t_num / det;
                if (0.0..ref_t).contains(&t) {
                    ref_t = t;
                    ref_id = tri.id;
                }
            }
        }
        let (bvh_id, bvh_t) = bvh_closest[r_idx];
        if ref_id != bvh_id {
            return Err(format!(
                "ray {r_idx} hit parity mismatch: brute-force={ref_id} (t={ref_t:.5}) vs bvh={bvh_id} (t={bvh_t:.5})"
            ));
        }
        if ref_id != u32::MAX && (ref_t - bvh_t).abs() > 1e-4 {
            return Err(format!(
                "ray {r_idx} distance parity mismatch: brute-force={ref_t:.6} vs bvh={bvh_t:.6}"
            ));
        }
    }
    Ok(())
}

fn bench_bvh_build_and_traverse(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let (warmup, measured, (tris, rays)) = match ctx.profile {
        crate::protocol::Profile::Quick => (1usize, 5usize, (512usize, 1024usize)),
        crate::protocol::Profile::Standard => (2, 11, (2048, 4096)),
        crate::protocol::Profile::Full => (3, 19, (4096, 8192)),
    };
    let warmup = ctx.warmup_override.unwrap_or(warmup);

    // Check adapter support before warming/timing.
    let probe_scene = build_synthetic_bvh_scene(ctx.seed, 32, 8);
    match traverse_scene(ctx.adapter, &probe_scene) {
        AdapterOutcome::Ok(Ok(_)) => {}
        AdapterOutcome::Ok(Err(e)) => {
            return make_error_result(
                SuiteId::Raytracing,
                "raytracing/bvh_build_and_traverse",
                ctx.seed,
                false,
                format!("BVH traversal probe failed: {e}"),
            );
        }
        AdapterOutcome::Unsupported(reason) => {
            return make_unsupported_result(
                SuiteId::Raytracing,
                "raytracing/bvh_build_and_traverse",
                ctx.seed,
                false,
                reason,
            );
        }
    }

    for _ in 0..warmup {
        let scene = build_synthetic_bvh_scene(ctx.seed, tris, rays);
        if let AdapterOutcome::Ok(Err(e)) = traverse_scene(ctx.adapter, &scene) {
            return make_error_result(
                SuiteId::Raytracing,
                "raytracing/bvh_build_and_traverse",
                ctx.seed,
                false,
                format!("BVH warmup error: {e}"),
            );
        }
    }

    let mut build_samples = Vec::with_capacity(measured);
    let mut traverse_samples = Vec::with_capacity(measured);
    let mut total_samples = Vec::with_capacity(measured);
    let mut expected_digest = None;
    let mut correctness_ok = true;
    let mut failure_reason = None;
    let mut last_tested_nodes = 0u64;

    for i in 0..measured {
        let bt = Instant::now();
        let scene = build_synthetic_bvh_scene(ctx.seed, tris, rays);
        let build_ms = bt.elapsed().as_secs_f64() * 1000.0;

        let tt = Instant::now();
        let (tested, hits, closest) = match traverse_scene(ctx.adapter, black_box(&scene)) {
            AdapterOutcome::Ok(Ok(v)) => v,
            AdapterOutcome::Ok(Err(e)) => {
                return make_error_result(
                    SuiteId::Raytracing,
                    "raytracing/bvh_build_and_traverse",
                    ctx.seed,
                    false,
                    format!("BVH traversal error: {e}"),
                );
            }
            AdapterOutcome::Unsupported(reason) => {
                return make_unsupported_result(
                    SuiteId::Raytracing,
                    "raytracing/bvh_build_and_traverse",
                    ctx.seed,
                    false,
                    reason,
                );
            }
        };
        let trav_ms = tt.elapsed().as_secs_f64() * 1000.0;

        if i == 0
            && let Err(msg) = validate_parity(ctx.adapter, &scene, &closest, 64.min(rays))
        {
            correctness_ok = false;
            failure_reason = Some(msg);
        }

        let digest = tested ^ (hits << 32);
        if let Some(exp) = expected_digest {
            if exp != digest {
                correctness_ok = false;
                failure_reason = Some("non-deterministic BVH hit/node count".to_owned());
            }
        } else {
            expected_digest = Some(digest);
        }

        last_tested_nodes = tested;
        build_samples.push(build_ms);
        traverse_samples.push(trav_ms);
        total_samples.push(build_ms + trav_ms);
    }

    let avg_build = build_samples.iter().sum::<f64>() / build_samples.len().max(1) as f64;
    let avg_trav = traverse_samples.iter().sum::<f64>() / traverse_samples.len().max(1) as f64;

    make_micro_result(
        SuiteId::Raytracing,
        "raytracing/bvh_build_and_traverse",
        ctx.seed,
        false,
        0.0,
        0.0,
        warmup,
        total_samples,
        last_tested_nodes + rays as u64,
        None,
        correctness_ok,
        format!("{:016x}", expected_digest.unwrap_or(0)),
        failure_reason,
        None,
        Some(avg_build),
        Some(avg_trav),
        None,
        current_rss_bytes(),
        None,
    )
}

fn bench_gpu_hw_node_probe(ctx: &RunCtx<'_>) -> BenchmarkResult {
    if !ctx.gpu.available {
        return make_unsupported_result(
            SuiteId::Raytracing,
            "raytracing/gpu_hw_node_probe",
            ctx.seed,
            true,
            &ctx.gpu.reason,
        );
    }
    match ctx.adapter.run_gpu_node_probe(ctx.repo_root, ctx.gpu) {
        AdapterOutcome::Unsupported(reason) => make_unsupported_result(
            SuiteId::Raytracing,
            "raytracing/gpu_hw_node_probe",
            ctx.seed,
            true,
            reason,
        ),
        AdapterOutcome::Ok(Ok((wall_ms, info))) => {
            let mut probe = make_micro_result(
                SuiteId::Raytracing,
                "raytracing/gpu_hw_node_probe",
                ctx.seed,
                true,
                0.0,
                0.0,
                0,
                Vec::new(),
                1,
                None,
                true,
                "hw-node-probe-ok".to_owned(),
                Some(info),
                None,
                None,
                None,
                None,
                None,
                None,
            );
            probe.micro_metrics = None;
            probe
                .extra
                .insert("process_wall_ms".into(), format!("{wall_ms:.3}"));
            probe
        }
        AdapterOutcome::Ok(Err(e)) => make_error_result(
            SuiteId::Raytracing,
            "raytracing/gpu_hw_node_probe",
            ctx.seed,
            true,
            format!("{e:#}"),
        ),
    }
}
