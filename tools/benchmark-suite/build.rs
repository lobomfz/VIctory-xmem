use std::path::Path;
use std::process::Command;

mod historical;

fn main() {
    fingerprint(
        "HARNESS_HASH",
        &[
            "Cargo.toml",
            "build.rs",
            "historical.rs",
            "historical_gpu_written_fixture.rs",
            "historical_span_fixture.rs",
            "historical_queue_fixture.rs",
            "src",
        ],
    );
    fingerprint("PROTOCOL_HASH", &["src/protocol.rs", "src/json.rs"]);
    fingerprint(
        "WORKLOAD_HASH",
        &["src/fixtures.rs", "src/suites", "src/dxil_inspect.rs"],
    );
    fingerprint(
        "METHODOLOGY_HASH",
        &[
            "src/lib.rs",
            "src/compare.rs",
            "src/stats.rs",
            "src/env.rs",
            "src/gpu_bridge.rs",
        ],
    );
    fingerprint(
        "ADAPTER_HASH",
        &[
            "src/adapter.rs",
            "src/adapters",
            "historical.rs",
            "historical_gpu_written_fixture.rs",
            "historical_span_fixture.rs",
            "historical_queue_fixture.rs",
        ],
    );
    fingerprint(
        "DEPENDENCIES_HASH",
        &["../../Cargo.lock", "../../Cargo.toml", "Cargo.toml"],
    );
    println!(
        "cargo:rustc-env=BENCH_TARGET={}",
        std::env::var("TARGET").unwrap()
    );

    println!("cargo::rustc-check-cfg=cfg(has_pub_bvh)");
    println!("cargo::rustc-check-cfg=cfg(has_rt_freed_batch)");
    println!("cargo::rustc-check-cfg=cfg(has_rt_freed_index)");
    println!("cargo::rustc-check-cfg=cfg(has_rt_freed_gate)");
    println!("cargo::rustc-check-cfg=cfg(has_rt_freed_visit)");
    println!("cargo::rustc-check-cfg=cfg(has_rt_freed_defaults)");
    println!("cargo::rustc-check-cfg=cfg(has_rt_remap_snapshots)");
    let rt_freed = Path::new("../../crates/victory-gpu/src/hwrt/freed.rs");
    track_optional_source(rt_freed);
    if rt_freed.is_file() {
        println!("cargo::rustc-cfg=has_rt_freed_batch");
        if let Ok(source) = std::fs::read_to_string(rt_freed) {
            if source.contains("struct AddressMap<") {
                println!("cargo::rustc-cfg=has_rt_freed_index");
            }
            if source.contains("struct Gate {") {
                println!("cargo::rustc-cfg=has_rt_freed_gate");
            }
            if source.contains("fn visit(&self,") || source.contains("fn visit<'a>(") {
                println!("cargo::rustc-cfg=has_rt_freed_visit");
            }
            if source.contains("fn enabled(value: Option<&std::ffi::OsStr>)") {
                println!("cargo::rustc-cfg=has_rt_freed_defaults");
            }
        }
    }
    println!("cargo::rustc-check-cfg=cfg(has_texture_policy)");
    println!("cargo::rustc-check-cfg=cfg(historical_bake_policy)");
    let texture_policy = Path::new("../../crates/victory-gpu/src/texture_policy.rs");
    let out = std::env::var_os("OUT_DIR").expect("Cargo build output directory");
    println!("cargo::rustc-check-cfg=cfg(has_gpu_written_policy)");
    if historical::gpu_written_policy(Path::new(&out)) {
        println!("cargo::rustc-cfg=has_gpu_written_policy");
    }
    println!("cargo::rustc-check-cfg=cfg(has_span_policy)");
    if historical::span_policy(Path::new(&out)) {
        println!("cargo::rustc-cfg=has_span_policy");
    }
    println!("cargo::rustc-check-cfg=cfg(has_texture_queue)");
    if historical::texture_queue(Path::new(&out)) {
        println!("cargo::rustc-cfg=has_texture_queue");
    }
    println!("cargo::rustc-check-cfg=cfg(has_clean_watch_ranges)");
    if historical::clean_watch_ranges(Path::new(&out)) {
        println!("cargo::rustc-cfg=has_clean_watch_ranges");
    }
    println!("cargo::rustc-check-cfg=cfg(has_barrier_planner)");
    println!("cargo::rustc-check-cfg=cfg(has_scoped_barrier_planner)");
    if historical::texture_barriers(Path::new(&out)) {
        println!("cargo::rustc-cfg=has_barrier_planner");
    }
    track_optional_source(texture_policy);
    if texture_policy.is_file() {
        println!("cargo::rustc-cfg=has_texture_policy");
    }
    if historical::bake_policy(Path::new(&out)) {
        println!("cargo::rustc-cfg=historical_bake_policy");
    }

    println!("cargo::rustc-check-cfg=cfg(has_residency_policy)");
    println!("cargo::rustc-check-cfg=cfg(historical_residency_policy)");
    println!("cargo::rustc-check-cfg=cfg(has_promotion_ranking)");
    println!("cargo::rustc-check-cfg=cfg(has_residency_ranking)");
    println!("cargo::rustc-check-cfg=cfg(has_residency_shadow)");
    println!("cargo::rustc-check-cfg=cfg(has_pressure_budget)");
    println!("cargo::rustc-check-cfg=cfg(has_front_plan)");
    println!("cargo::rustc-check-cfg=cfg(has_stream_policy)");
    println!("cargo::rustc-check-cfg=cfg(has_asking_ranges)");
    println!("cargo::rustc-check-cfg=cfg(has_mesa_patch)");

    if historical::promotion_ranking(Path::new(&out)) {
        println!("cargo::rustc-cfg=has_promotion_ranking");
    }
    let residency_policy = Path::new("../../crates/victory-gpu/src/um/residency_policy.rs");
    track_optional_source(residency_policy);
    if residency_policy.is_file() {
        println!("cargo::rustc-cfg=has_residency_policy");
    } else if historical::residency_policy(Path::new(&out)) {
        println!("cargo::rustc-cfg=has_residency_policy");
        println!("cargo::rustc-cfg=historical_residency_policy");
    }

    for (cfg_name, rel_path) in [
        (
            "has_residency_ranking",
            "../../crates/victory-gpu/src/um/residency_ranking.rs",
        ),
        (
            "has_residency_shadow",
            "../../crates/victory-gpu/src/um/residency/shadow.rs",
        ),
        (
            "has_pressure_budget",
            "../../crates/victory-gpu/src/um/pressure_budget.rs",
        ),
        (
            "has_front_plan",
            "../../crates/victory-gpu/src/host/front_plan.rs",
        ),
        (
            "has_stream_policy",
            "../../crates/victory-gpu/src/descriptor/stream_policy.rs",
        ),
        (
            "has_asking_ranges",
            "../../crates/victory-gpu/src/watch/asking_ranges.rs",
        ),
        ("has_mesa_patch", "../../patches/mesa.patch"),
        (
            "has_rt_remap_snapshots",
            "../../crates/victory-gpu/src/hwrt/remap.rs",
        ),
    ] {
        let p = Path::new(rel_path);
        track_optional_source(p);
        if p.is_file() {
            println!("cargo::rustc-cfg={cfg_name}");
        }
    }

    let shader_lib = Path::new("../../crates/victory-shader/src/lib.rs");
    println!("cargo:rerun-if-changed={}", shader_lib.display());
    if let Ok(text) = std::fs::read_to_string(shader_lib)
        && text.lines().any(|line| line.trim() == "pub mod bvh;")
    {
        println!("cargo:rustc-cfg=has_pub_bvh");
    }

    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let rustc_version = Command::new(rustc)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=BENCH_RUSTC_VERSION={rustc_version}");
}

fn track_optional_source(path: &Path) {
    let watched = if path.exists() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    println!("cargo:rerun-if-changed={}", watched.display());
}

fn fingerprint(name: &str, paths: &[&str]) {
    let mut hash = 0xcbf2_9ce4_8422_2325;
    for path in paths {
        hash_tree(Path::new(path), &mut hash);
    }
    println!("cargo:rustc-env=BENCH_{name}=fnv1a64-{hash:016x}");
}

fn hash_tree(path: &Path, hash: &mut u64) {
    println!("cargo:rerun-if-changed={}", path.display());
    if path.is_dir() {
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .expect("list benchmark harness sources")
            .map(|entry| entry.expect("read benchmark harness entry").path())
            .collect();
        entries.sort();
        for entry in entries {
            hash_tree(&entry, hash);
        }
    } else {
        let name = path
            .to_str()
            .expect("UTF-8 benchmark harness path")
            .replace('\\', "/");
        let bytes = std::fs::read(path).expect("read benchmark harness source");
        for field in [name.as_bytes(), bytes.as_slice()] {
            for byte in (field.len() as u64).to_le_bytes().iter().chain(field) {
                *hash = (*hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
}
