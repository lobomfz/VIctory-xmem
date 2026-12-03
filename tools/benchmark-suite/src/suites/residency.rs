use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_unsupported_result};

/// Residency migration and eviction live in `victory-gpu/src/um/residency.rs`
/// (`#[cfg(windows)]` + patched RADV unified memory). Rather than substituting
/// a mocked CPU simulation, this suite explicitly reports Unsupported when
/// RADV unified memory is absent.
pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![
        super::texture_policy::bench_prefetch_limit(ctx),
        bench_um_page_migration(ctx),
    ]
}

fn bench_um_page_migration(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let reason = if !ctx.gpu.available {
        format!(
            "requires Windows/Wine + RADV unified memory (victory-gpu/src/um/residency.rs); no mocked CPU substitute ({})",
            ctx.gpu.reason
        )
    } else {
        "requires live RADV unified-memory page pool (victory-gpu/src/um/residency.rs); standalone harness not wired without Wine/vkd3d context".to_owned()
    };
    make_unsupported_result(
        SuiteId::Residency,
        "residency/um_page_migration",
        ctx.seed,
        true,
        reason,
    )
}
