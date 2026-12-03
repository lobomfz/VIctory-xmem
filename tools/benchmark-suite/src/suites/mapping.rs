use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_unsupported_result};

/// GPU unified-memory alias mapping and RADV `VkMemoryAliasInfoRADV` live in
/// `victory-gpu/src/um.rs` and `patches/mesa.patch`. Rather than substituting a
/// mocked CPU simulation, this suite explicitly reports Unsupported without RADV UM.
pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    vec![bench_radv_um_alias(ctx)]
}

fn bench_radv_um_alias(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let reason = if !ctx.gpu.available {
        format!(
            "requires Linux + patched Mesa RADV unified memory (patches/mesa.patch, victory-gpu/src/um.rs); no mocked CPU substitute ({})",
            ctx.gpu.reason
        )
    } else {
        "headless Vulkan RADV VkMemoryAliasInfoRADV probe requires standalone Vulkan loader hook"
            .to_owned()
    };
    make_unsupported_result(
        SuiteId::Mapping,
        "mapping/radv_um_alias",
        ctx.seed,
        true,
        reason,
    )
}
