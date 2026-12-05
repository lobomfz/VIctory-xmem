use std::hint::black_box;
use std::time::Instant;

use crate::dxil_inspect::{DxilMetrics, inspect_dxil};
use crate::env::current_rss_bytes;
use crate::fixtures::{
    guard_run_isa, guest_load_cluster_extended_qualifying_containers,
    guest_load_cluster_extended_rejected_containers, guest_load_cluster_qualifying_containers,
    guest_load_cluster_rejected_containers, synthetic_shader_corpus,
    uniform_guest_load_qualifying_containers, uniform_guest_load_rejected_containers,
    uniform_smem_wide_qualifying_containers, uniform_smem_wide_rejected_containers,
};
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_error_result, make_micro_result, make_unsupported_result};

pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![
        bench_translate_corpus(ctx),
        bench_guest_load_clusters(ctx),
        bench_guest_load_clusters_extended(ctx),
        bench_uniform_guest_loads(ctx),
        bench_uniform_smem_and_wide_loads(ctx),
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

    let mut struct_valid = correctness_ok;
    let mut corpus_insts = 0u64;
    for (_, container) in &corpus.items {
        if let Ok(dxil) = ctx.adapter.translate_shader_dxil(container) {
            match inspect_dxil(&dxil) {
                Ok(m) if m.structural_valid && m.total_instructions > 0 => {
                    corpus_insts += m.total_instructions;
                }
                _ => struct_valid = false,
            }
        }
    }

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
        correctness_ok && struct_valid,
        digest,
        reason,
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    res.extra.insert(
        "dxil_bytes".to_owned(),
        (total_dxil_bytes / repeats as u64).to_string(),
    );
    res.extra
        .insert("dxil_instructions".to_owned(), corpus_insts.to_string());
    res.extra
        .insert("structural_valid".to_owned(), struct_valid.to_string());
    res
}

fn inspect_shader_batch(
    ctx: &RunCtx<'_>,
    qualifying: &[(&'static str, Vec<u8>)],
    rejected: &[(&'static str, Vec<u8>)],
) -> Result<(DxilMetrics, String, String, bool, Vec<(String, String)>), String> {
    let mut qual_agg = DxilMetrics {
        structural_valid: true,
        ..DxilMetrics::default()
    };
    let mut qual_hash = blake3::Hasher::new();
    let mut case_digests = Vec::new();
    for (label, bytes) in qualifying {
        let dxil = ctx
            .adapter
            .translate_shader_dxil(bytes)
            .map_err(|e| format!("inspect `{label}` failed: {e:#}"))?;
        qual_hash.update(&dxil);
        case_digests.push((format!("qualifying_case/{label}"), blake3::hash(&dxil).to_hex().to_string()));
        let m = inspect_dxil(&dxil).map_err(|e| format!("bitcode `{label}` invalid: {e:#}"))?;
        qual_agg.accumulate(&m);
    }

    let mut rej_agg = DxilMetrics {
        structural_valid: true,
        ..DxilMetrics::default()
    };
    let mut rej_hash = blake3::Hasher::new();
    for (label, bytes) in rejected {
        let dxil = ctx
            .adapter
            .translate_shader_dxil(bytes)
            .map_err(|e| format!("inspect `{label}` failed: {e:#}"))?;
        rej_hash.update(&dxil);
        case_digests.push((format!("rejected_case/{label}"), blake3::hash(&dxil).to_hex().to_string()));
        let m = inspect_dxil(&dxil).map_err(|e| format!("bitcode `{label}` invalid: {e:#}"))?;
        rej_agg.accumulate(&m);
    }

    let valid = qual_agg.structural_valid && rej_agg.structural_valid;
    let qd = qual_hash.finalize().to_hex()[..16].to_owned();
    let rd = rej_hash.finalize().to_hex()[..16].to_owned();
    Ok((qual_agg, qd, rd, valid, case_digests))
}

fn record_dxil_extra(
    res: &mut BenchmarkResult,
    eligible_cases: usize,
    rejected_cases: usize,
    m: &DxilMetrics,
    qual_digest: &str,
    rejected_digest: &str,
    structural_valid: bool,
) {
    res.extra
        .insert("eligible_cases".to_owned(), eligible_cases.to_string());
    res.extra
        .insert("rejected_cases".to_owned(), rejected_cases.to_string());
    res.extra
        .insert("dxil_bytes".to_owned(), m.dxil_bytes.to_string());
    res.extra.insert(
        "dxil_instructions".to_owned(),
        m.total_instructions.to_string(),
    );
    res.extra
        .insert("basic_blocks".to_owned(), m.basic_blocks.to_string());
    res.extra.insert(
        "handle_from_heap_total".to_owned(),
        m.handle_from_heap_total.to_string(),
    );
    res.extra.insert(
        "handle_from_heap_uniform".to_owned(),
        m.handle_from_heap_uniform.to_string(),
    );
    res.extra.insert(
        "handle_from_heap_nonuniform".to_owned(),
        m.handle_from_heap_nonuniform.to_string(),
    );
    res.extra
        .insert("directory_loads".to_owned(), m.directory_loads.to_string());
    res.extra.insert(
        "guest_raw_buffer_loads".to_owned(),
        m.guest_raw_buffer_loads.to_string(),
    );
    res.extra
        .insert("qualifying_digest".to_owned(), qual_digest.to_owned());
    res.extra
        .insert("rejected_digest".to_owned(), rejected_digest.to_owned());
    res.extra
        .insert("structural_valid".to_owned(), structural_valid.to_string());
}

fn bench_dxil_batch(
    ctx: &RunCtx<'_>,
    name: &'static str,
    repeats_base: usize,
    qualifying: Vec<(&'static str, Vec<u8>)>,
    rejected: Vec<(&'static str, Vec<u8>)>,
) -> BenchmarkResult {
    let init_t = Instant::now();
    let all_cases: Vec<&(&'static str, Vec<u8>)> =
        qualifying.iter().chain(rejected.iter()).collect();
    let (warmup, measured, repeats) = ctx.micro_counts(3, 12, repeats_base);
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    for _ in 0..warmup {
        for (label, bytes) in &all_cases {
            if let Err(e) = ctx.adapter.translate_shader(bytes) {
                return make_error_result(
                    SuiteId::Shaders,
                    name,
                    ctx.seed,
                    false,
                    format!("{name} warmup `{label}` failed: {e:#}"),
                );
            }
        }
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut expected_hashes: Option<Vec<[u8; 32]>> = None;
    let mut correctness_ok = true;
    let mut last_hashes = Vec::new();
    let mut iter_dxil_bytes = 0usize;

    for _ in 0..measured {
        let mut iter_hashes = Vec::with_capacity(all_cases.len());
        let mut bytes_sum = 0usize;
        let t = Instant::now();
        for _ in 0..repeats {
            iter_hashes.clear();
            for (label, bytes) in &all_cases {
                match ctx.adapter.translate_shader(black_box(bytes)) {
                    Ok(out) => {
                        bytes_sum += out.dxil_len;
                        iter_hashes.push(out.digest);
                        if out.dxil_len < 64 {
                            correctness_ok = false;
                        }
                    }
                    Err(e) => {
                        return make_error_result(
                            SuiteId::Shaders,
                            name,
                            ctx.seed,
                            false,
                            format!("{name} `{label}` failed: {e:#}"),
                        );
                    }
                }
            }
        }
        samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        iter_dxil_bytes = bytes_sum;
        if let Some(ref exp) = expected_hashes {
            if exp != &iter_hashes {
                correctness_ok = false;
            }
        } else {
            expected_hashes = Some(iter_hashes.clone());
        }
        last_hashes = iter_hashes;
    }

    // Separate un-timed verification & instruction/handle inspection pass.
    let inspect = inspect_shader_batch(ctx, &qualifying, &rejected);
    let (metrics, qual_digest, rejected_digest, structural_valid, case_digests) = match inspect {
        Ok(v) => v,
        Err(msg) => {
            return make_error_result(SuiteId::Shaders, name, ctx.seed, false, msg);
        }
    };
    correctness_ok &= structural_valid && metrics.total_instructions > 0;

    let mut hasher = blake3::Hasher::new();
    for d in &last_hashes {
        hasher.update(d);
    }
    let avg_compile = samples_ms.iter().sum::<f64>() / samples_ms.len().max(1) as f64;
    let digest = hasher.finalize().to_hex()[..16].to_owned();
    let mut res = make_micro_result(
        SuiteId::Shaders,
        name,
        ctx.seed,
        false,
        init_ms,
        avg_compile,
        warmup,
        samples_ms,
        (repeats * all_cases.len()) as u64,
        Some(iter_dxil_bytes as u64),
        correctness_ok,
        digest,
        (!correctness_ok).then(|| format!("{name} DXIL validation failed")),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    record_dxil_extra(
        &mut res,
        qualifying.len(),
        rejected.len(),
        &metrics,
        &qual_digest,
        &rejected_digest,
        structural_valid,
    );
    res.extra.extend(case_digests);
    res
}

fn bench_guest_load_clusters(ctx: &RunCtx<'_>) -> BenchmarkResult {
    bench_dxil_batch(
        ctx,
        "shaders/guest_load_clusters",
        10,
        guest_load_cluster_qualifying_containers(),
        guest_load_cluster_rejected_containers(),
    )
}

fn bench_guest_load_clusters_extended(ctx: &RunCtx<'_>) -> BenchmarkResult {
    bench_dxil_batch(
        ctx,
        "shaders/guest_load_clusters_extended",
        10,
        guest_load_cluster_extended_qualifying_containers(),
        guest_load_cluster_extended_rejected_containers(),
    )
}

fn bench_uniform_guest_loads(ctx: &RunCtx<'_>) -> BenchmarkResult {
    bench_dxil_batch(
        ctx,
        "shaders/uniform_guest_loads",
        24,
        uniform_guest_load_qualifying_containers(),
        uniform_guest_load_rejected_containers(),
    )
}

fn bench_uniform_smem_and_wide_loads(ctx: &RunCtx<'_>) -> BenchmarkResult {
    bench_dxil_batch(
        ctx,
        "shaders/uniform_smem_and_wide_loads",
        24,
        uniform_smem_wide_qualifying_containers(),
        uniform_smem_wide_rejected_containers(),
    )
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
    res.extra.insert(
        "structural_valid".to_owned(),
        (correctness_ok && bytes > 0).to_string(),
    );
    res
}

fn bench_gpu_execute(ctx: &RunCtx<'_>) -> BenchmarkResult {
    if let Some(root) = std::env::var_os("BENCH_EXPORT_DXIL_DIR") {
        if let Err(e) = export_portable_dxil(ctx, std::path::Path::new(&root)) {
            return make_error_result(SuiteId::Shaders, "shaders/gpu_execute", ctx.seed, true,
                format!("portable DXIL export failed: {e:#}"));
        }
    }
    make_unsupported_result(
        SuiteId::Shaders,
        "shaders/gpu_execute",
        ctx.seed,
        true,
        "translated shader execution and output parity are not wired; the separate hardware node probe checks only its own shader",
    )
}


// opt-in export only: the GPU workload remains unsupported until a real execution oracle is wired
fn export_portable_dxil(ctx: &RunCtx<'_>, root: &std::path::Path) -> anyhow::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(root)?;
    let run = tempfile::Builder::new().prefix("dxil-").tempdir_in(root)?;
    let revision = crate::env::git_revision(ctx.repo_root);
    anyhow::ensure!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()), "export requires a known revision");
    let source_evidence = if std::env::var_os("BENCH_GIT_COMMIT").is_some() {
        anyhow::ensure!(std::env::var("BENCH_GIT_DIRTY").is_ok_and(|value| value == "0"), "export requires a clean pinned snapshot");
        "harness_pinned_clean_snapshot"
    } else {
        let status = std::process::Command::new("git")
            .args(["status", "--porcelain", "--untracked-files=normal"])
            .current_dir(ctx.repo_root).output()?;
        anyhow::ensure!(status.status.success() && status.stdout.is_empty(), "export requires a clean git checkout");
        "clean_git_checkout"
    };
    let selected = std::env::var("BENCH_EXPORT_DXIL_FIXTURE").ok();
    let mut files = Vec::new();
    let mut add = |group: &str, label: &str, container: &[u8]| -> anyhow::Result<()> {
        let name = format!("{group}-{label}");
        anyhow::ensure!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'), "unsafe fixture name");
        if selected.as_ref().is_some_and(|s| s != &name) { return Ok(()); }
        let dxil = ctx.adapter.translate_shader_dxil(container)
            .map_err(|e| anyhow::anyhow!("translate {name}: {e:#}"))?;
        let path = run.path().join(format!("{name}.dxil"));
        anyhow::ensure!(!path.exists(), "duplicate fixture {name}");
        std::fs::write(&path, &dxil)?;
        std::fs::write(run.path().join(format!("{name}.guest.bin")), container)?;
        files.push(format!("{name}\t{}\t{}\t{}", container.len(), dxil.len(), blake3::hash(&dxil).to_hex()));
        Ok(())
    };
    for (label, container) in synthetic_shader_corpus().items {
        add("corpus", label, &container)?;
    }
    add("portable", "root_uav", &crate::fixtures::portable_root_uav())?;
    for (name, crosses_page) in [("guest_pages", false), ("guest_pages_crossing", true)] {
        if selected.as_deref().is_some_and(|s| s.strip_prefix("portable-") == Some(name)) {
            add("portable", name, &crate::fixtures::portable_guest_pages(crosses_page))?;
        }
    }
    for (group, items) in [
        ("cluster-eligible", guest_load_cluster_qualifying_containers()),
        ("cluster-rejected", guest_load_cluster_rejected_containers()),
        ("extended-eligible", guest_load_cluster_extended_qualifying_containers()),
        ("extended-rejected", guest_load_cluster_extended_rejected_containers()),
        ("uniform-eligible", uniform_guest_load_qualifying_containers()),
        ("uniform-rejected", uniform_guest_load_rejected_containers()),
        ("smem-eligible", uniform_smem_wide_qualifying_containers()),
        ("smem-rejected", uniform_smem_wide_rejected_containers()),
    ] {
        for (label, container) in items {
            add(group, label, &container)?;
        }
    }
    anyhow::ensure!(!files.is_empty(), "no selected DXIL fixture matched");
    std::fs::write(run.path().join("revision.txt"), format!("{revision}\n"))?;
    std::fs::write(run.path().join("seed.txt"), format!("{}\n", ctx.seed))?;
    std::fs::write(run.path().join("source-evidence.txt"), format!("{source_evidence}\n"))?;
    let mut switches: Vec<_> = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).filter(|(k, _)| k.to_ascii_uppercase().starts_with("VICTORY_")).collect();
    switches.sort();
    let mut switch_file = std::fs::File::create(run.path().join("shader-switches.txt"))?;
    for (key, value) in switches { writeln!(switch_file, "{key}={value}")?; }
    drop(switch_file);
    let mut index = std::fs::File::create(run.path().join("index.tsv"))?;
    writeln!(index, "fixture\tguest_bytes\tdxil_bytes\tdxil_blake3")?;
    for row in files { writeln!(index, "{row}")?; }
    drop(index);
    // persist only after every fixture and index was written
    let path = run.keep();
    eprintln!("Portable DXIL fixtures: {}", path.display());
    Ok(())
}
