use std::hint::black_box;
use std::time::Instant;

use crate::adapter::AdapterOutcome;
use crate::env::current_rss_bytes;
use crate::fixtures::{guest_load_cluster_container, guard_run_isa, synthetic_shader_corpus};
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_error_result, make_micro_result, make_unsupported_result};

pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![
        bench_translate_corpus(ctx),
        bench_guest_load_clusters(ctx),
        bench_structurise_guard_runs(ctx),
        bench_node_probe_emit(ctx),
        bench_gpu_execute(ctx),
    ]
}

fn bench_translate_corpus(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let corpus = synthetic_shader_corpus();
    let (warmup, measured, repeats) = ctx.micro_counts(2, 6, 14);
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    let mut expected_hashes: Option<Vec<[u8; 32]>> = None;
    let mut correctness_ok = true;
    let mut reason = None;
    let mut total_dxil_bytes = 0u64;
    let mut last_hashes = Vec::new();

    for _ in 0..warmup {
        for (label, container) in &corpus.items {
            match ctx.adapter.translate_shader(container) {
                Ok(out) => {
                    if out.dxil_len < 32 {
                        correctness_ok = false;
                        reason = Some(format!("translated `{label}` too small: {}", out.dxil_len));
                    }
                }
                Err(e) => {
                    return make_error_result(
                        SuiteId::Shaders,
                        "shaders/translate_corpus",
                        ctx.seed,
                        false,
                        format!("translation of `{label}` failed: {e:#}"),
                    );
                }
            }
        }
    }

    let mut samples_ms = Vec::with_capacity(measured);
    for _ in 0..measured {
        let mut iter_hashes = Vec::with_capacity(corpus.items.len());
        let mut iter_bytes = 0u64;
        let t = Instant::now();
        for (_, container) in &corpus.items {
            for _ in 0..repeats {
                match ctx.adapter.translate_shader(black_box(container)) {
                    Ok(out) => {
                        iter_bytes += out.dxil_len as u64;
                        iter_hashes.push(out.digest);
                        black_box(out.user_data_dwords);
                    }
                    Err(e) => {
                        return make_error_result(
                            SuiteId::Shaders,
                            "shaders/translate_corpus",
                            ctx.seed,
                            false,
                            format!("translation failed: {e:#}"),
                        );
                    }
                }
            }
        }
        samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        if let Some(ref exp) = expected_hashes {
            if exp != &iter_hashes {
                correctness_ok = false;
                reason = Some("non-deterministic shader translation output digest".to_owned());
            }
        } else {
            expected_hashes = Some(iter_hashes.clone());
        }
        total_dxil_bytes = iter_bytes;
        last_hashes = iter_hashes;
    }

    let mut h = blake3::Hasher::new();
    for d in &last_hashes {
        h.update(d);
    }
    let digest = h.finalize().to_hex()[..16].to_owned();
    let ops = (corpus.items.len() * repeats) as u64;
    let avg_compile = samples_ms.iter().sum::<f64>() / samples_ms.len().max(1) as f64;

    let mut res = make_micro_result(
        SuiteId::Shaders,
        "shaders/translate_corpus",
        ctx.seed,
        false,
        init_ms,
        avg_compile,
        warmup,
        samples_ms,
        ops,
        Some(total_dxil_bytes),
        correctness_ok,
        digest,
        reason,
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    res.extra
        .insert("dxil_bytes".to_owned(), (total_dxil_bytes / repeats as u64).to_string());
    res
}

fn bench_guest_load_clusters(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let container = guest_load_cluster_container();
    let (warmup, measured, repeats) = ctx.micro_counts(4, 16, 40);
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    for _ in 0..warmup {
        if let Err(e) = ctx.adapter.translate_shader(&container) {
            return make_error_result(
                SuiteId::Shaders,
                "shaders/guest_load_clusters",
                ctx.seed,
                false,
                format!("guest_load_clusters warmup failed: {e:#}"),
            );
        }
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut expected_hash = None;
    let mut correctness_ok = true;
    let mut single_dxil_bytes = 0usize;

    for _ in 0..measured {
        let mut iter_hash = [0u8; 32];
        let t = Instant::now();
        for _ in 0..repeats {
            match ctx.adapter.translate_shader(black_box(&container)) {
                Ok(out) => {
                    single_dxil_bytes = out.dxil_len;
                    iter_hash = out.digest;
                    if out.dxil_len < 64 {
                        correctness_ok = false;
                    }
                }
                Err(e) => {
                    return make_error_result(
                        SuiteId::Shaders,
                        "shaders/guest_load_clusters",
                        ctx.seed,
                        false,
                        format!("guest_load_clusters failed: {e:#}"),
                    );
                }
            }
        }
        samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        if let Some(exp) = expected_hash {
            if exp != iter_hash {
                correctness_ok = false;
            }
        } else {
            expected_hash = Some(iter_hash);
        }
    }

    let avg_compile = samples_ms.iter().sum::<f64>() / samples_ms.len().max(1) as f64;
    let digest = expected_hash
        .map(|h| blake3::Hash::from(h).to_hex()[..16].to_owned())
        .unwrap_or_default();
    let mut res = make_micro_result(
        SuiteId::Shaders,
        "shaders/guest_load_clusters",
        ctx.seed,
        false,
        init_ms,
        avg_compile,
        warmup,
        samples_ms,
        repeats as u64,
        Some((single_dxil_bytes * repeats) as u64),
        correctness_ok,
        digest,
        (!correctness_ok).then(|| "guest_load_clusters DXIL validation failed".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    res.extra
        .insert("dxil_bytes".to_owned(), single_dxil_bytes.to_string());
    res
}

fn bench_structurise_guard_runs(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let cases = [
        ("unmasked", guard_run_isa(0, 512)),
        ("short_runs", guard_run_isa(8, 1)),
        ("long_runs", guard_run_isa(8, 64)),
    ];
    let (warmup, measured, repeats) = ctx.micro_counts(8, 32, 64);
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    for (_, code) in &cases {
        if let Err(e) = ctx.adapter.structurise_program(code, true, 256) {
            return make_error_result(
                SuiteId::Shaders,
                "shaders/structurise_guard_runs",
                ctx.seed,
                false,
                format!("structurisation failed: {e:#}"),
            );
        }
    }
    for _ in 0..warmup {
        for (_, code) in &cases {
            let _ = black_box(ctx.adapter.structurise_program(code, true, 256));
        }
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut expected: Option<u64> = None;
    let mut correctness_ok = true;
    for _ in 0..measured {
        let mut checksum = 0u64;
        let t = Instant::now();
        for _ in 0..repeats {
            for (_, code) in &cases {
                match ctx.adapter.structurise_program(black_box(code), true, 256) {
                    Ok(blocks) => checksum = checksum.wrapping_add(blocks),
                    Err(e) => {
                        return make_error_result(
                            SuiteId::Shaders,
                            "shaders/structurise_guard_runs",
                            ctx.seed,
                            false,
                            format!("structurisation failed: {e:#}"),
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
        SuiteId::Shaders,
        "shaders/structurise_guard_runs",
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples_ms,
        (cases.len() * repeats) as u64,
        None,
        correctness_ok,
        format!("{:016x}", expected.unwrap_or(0)),
        (!correctness_ok).then(|| "block count mismatch across iterations".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    )
}

fn bench_node_probe_emit(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let (warmup, measured, repeats) = ctx.micro_counts(4, 16, 48);
    for _ in 0..warmup {
        if let Err(e) = ctx.adapter.generate_node_probe() {
            return make_error_result(
                SuiteId::Shaders,
                "shaders/node_probe_emit",
                ctx.seed,
                false,
                format!("node_probe emission failed: {e:#}"),
            );
        }
    }
    let mut samples_ms = Vec::with_capacity(measured);
    let mut expected: Option<[u8; 32]> = None;
    let mut correctness_ok = true;
    let mut bytes = 0usize;
    for _ in 0..measured {
        let mut iter_hash = [0u8; 32];
        let mut iter_bytes = 0usize;
        let t = Instant::now();
        for _ in 0..repeats {
            match ctx.adapter.generate_node_probe() {
                Ok((len, digest)) => {
                    iter_bytes += len;
                    iter_hash = digest;
                }
                Err(e) => {
                    return make_error_result(
                        SuiteId::Shaders,
                        "shaders/node_probe_emit",
                        ctx.seed,
                        false,
                        format!("node_probe emission failed: {e:#}"),
                    );
                }
            }
        }
        samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        bytes = iter_bytes;
        if let Some(exp) = expected {
            if exp != iter_hash {
                correctness_ok = false;
            }
        } else {
            expected = Some(iter_hash);
        }
    }
    let avg_compile = samples_ms.iter().sum::<f64>() / samples_ms.len().max(1) as f64;
    let digest = expected
        .map(|h| blake3::Hash::from(h).to_hex()[..16].to_owned())
        .unwrap_or_default();
    let mut res = make_micro_result(
        SuiteId::Shaders,
        "shaders/node_probe_emit",
        ctx.seed,
        false,
        0.0,
        avg_compile,
        warmup,
        samples_ms,
        repeats as u64,
        Some(bytes as u64),
        correctness_ok,
        digest,
        (!correctness_ok).then(|| "node_probe DXIL digest changed across runs".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    res.extra.insert(
        "dxil_bytes".to_owned(),
        (bytes / repeats.max(1)).to_string(),
    );
    res
}

fn bench_gpu_execute(ctx: &RunCtx<'_>) -> BenchmarkResult {
    if !ctx.gpu.available {
        return make_unsupported_result(
            SuiteId::Shaders,
            "shaders/gpu_execute",
            ctx.seed,
            true,
            &ctx.gpu.reason,
        );
    }
    match ctx.adapter.run_gpu_node_probe(ctx.repo_root, ctx.gpu) {
        AdapterOutcome::Unsupported(reason) => {
            make_unsupported_result(SuiteId::Shaders, "shaders/gpu_execute", ctx.seed, true, reason)
        }
        AdapterOutcome::Ok(Ok((ms, info))) => make_micro_result(
            SuiteId::Shaders,
            "shaders/gpu_execute",
            ctx.seed,
            true,
            0.0,
            ms,
            0,
            vec![ms],
            6,
            None,
            true,
            "gpu-node-probe-ok".to_owned(),
            Some(info),
            None,
            None,
            None,
            None,
            current_rss_bytes(),
            None,
        ),
        AdapterOutcome::Ok(Err(e)) => make_error_result(
            SuiteId::Shaders,
            "shaders/gpu_execute",
            ctx.seed,
            true,
            format!("{e:#}"),
        ),
    }
}
