//! Build-only adapters for portable items still embedded in older GPU modules.
//! Fixtures compile the revision's own source. The extraction changes visibility
//! only, and the original source remains in the comparison snapshot.

use std::{fs, path::Path};

pub fn residency_policy(out: &Path) -> bool {
    let path = Path::new("../../crates/victory-gpu/src/um/residency.rs");
    println!("cargo:rerun-if-changed={}", path.display());
    let Some(source) = fs::read_to_string(path).ok() else {
        return false;
    };
    let Some(output) = residency_items(&source) else {
        return false;
    };
    fs::write(out.join("historical_residency.rs"), output)
        .expect("write historical residency items");
    true
}

pub fn promotion_ranking(out: &Path) -> bool {
    let path = Path::new("../../crates/victory-gpu/src/um/residency.rs");
    println!("cargo:rerun-if-changed={}", path.display());
    let Ok(source) = fs::read_to_string(path) else {
        return false;
    };
    if !source.contains("weight: hits,") {
        return false;
    }
    let mut output = "pub(super) fn baseline_weight(hits: u8) -> u8 { hits }\n".to_owned();
    if let (Some(kind), Some(switch), Some(weight)) = (
        item(&source, "enum AccessRanking {"),
        item(&source, "fn access_ranking() -> AccessRanking {"),
        item(
            &source,
            "fn promotion_weight(hits: u8, now: u64, last_cpu: u64) -> u8 {",
        ),
    ) {
        output.push_str(&format!(
            "use std::sync::OnceLock;\n#[derive(Clone, Copy)]\n{kind}\n{switch}\npub(super) {weight}\npub(super) fn enabled() -> bool {{ matches!(access_ranking(), AccessRanking::On) }}\n"
        ));
    } else {
        output.push_str(
            "pub(super) fn enabled() -> bool { false }\n\
             pub(super) fn promotion_weight(hits: u8, _: u64, _: u64) -> u8 { baseline_weight(hits) }\n"
        );
    }
    fs::write(out.join("historical_ranking.rs"), output).expect("write promotion ranking items");
    true
}

pub fn bake_policy(out: &Path) -> bool {
    let path = Path::new("../../crates/victory-gpu/src/draw.rs");
    println!("cargo:rerun-if-changed={}", path.display());
    let Some(source) = fs::read_to_string(path).ok() else {
        return false;
    };
    let Some(range) = item(
        &source,
        "fn bake_record_range(constants: &[u32]) -> Option<(u32, u32)> {",
    ) else {
        return false;
    };
    let signature = "fn bake_candidates(words: Vec<u32>, names_texture: impl Fn(u32) -> bool) -> ";
    let with_status = item(&source, &format!("{signature}(Vec<u32>, bool) {{"));
    let (body, adapt) = if let Some(body) = with_status {
        (
            body,
            "let (slots, overflow) = bake_candidates(words, names_texture); (slots, Some(overflow))",
        )
    } else if let Some(body) = item(&source, &format!("{signature}Vec<u32> {{")) {
        (body, "(bake_candidates(words, names_texture), None)")
    } else {
        return false;
    };
    let generated = format!(
        "pub(super) {range}\n{body}\npub(super) fn candidates(words: Vec<u32>, names_texture: impl Fn(u32) -> bool) -> (Vec<u32>, Option<bool>) {{ {adapt} }}\n"
    );
    fs::write(out.join("historical_bake.rs"), generated).expect("write historical bake items");
    true
}

pub fn gpu_written_policy(out: &Path) -> bool {
    let texture = Path::new("../../crates/victory-gpu/src/texture.rs");
    let host = Path::new("../../crates/victory-gpu/src/host.rs");
    for path in [texture, host] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let (Ok(source), Ok(host)) = (fs::read_to_string(texture), fs::read_to_string(host)) else {
        return false;
    };
    let (Some(state), Some(implementation), Some(low_bits)) = (
        item(&source, "pub(crate) struct GpuWritten {"),
        item(&source, "impl GpuWritten {"),
        item(&source, "fn low_bits(count: usize) -> u64 {"),
    ) else {
        return false;
    };
    let predicate = "    pub(crate) fn needs_refresh(&self, earlier_in_submission: u64) -> bool {";
    let (helper, refresh, with_precheck) =
        if let Some(method) = indented_item(&source, predicate, "    }") {
            let Some(full) = item(
                &source,
                "fn all_parts_spared(mask: u64, count: usize) -> bool {",
            ) else {
                return false;
            };
            (full, method, true)
        } else if host.contains("if self.texture_due(&upload.staging) {")
            && host.contains("staging.refresh()")
        {
            // The baseline queues every distinct due upload before looking at
            // the GPU-written mask. The fixture supplies unique due uploads.
            (
                "",
                "fn needs_refresh(&self, _: u64) -> bool { true }",
                false,
            )
        } else {
            return false;
        };
    let wrapper = include_str!("historical_gpu_written_fixture.rs");
    let generated = format!(
        "{wrapper}\n{state}\n{implementation}\n{low_bits}\n{helper}\nimpl PreludeUpload {{\n{refresh}\n}}\npub(super) const PRECHECK: bool = {with_precheck};\n"
    );
    fs::write(out.join("historical_gpu_written.rs"), generated).expect("write GPU-written fixture");
    true
}

fn residency_items(source: &str) -> Option<String> {
    let limit = source
        .lines()
        .find(|line| line.starts_with("const RUN: usize = "))?;
    let moves = item(source, "struct Move {")?;
    if moves != "struct Move {\n    id: usize,\n    index: usize,\n    weight: u8,\n}" {
        return None;
    }
    let runs = item(
        source,
        "fn runs(mut moves: Vec<Move>, most: usize) -> Vec<(usize, usize, usize)> {",
    )?;
    let budget = item(
        source,
        "fn next_budget(pages: usize, maximum: usize, move_us: u64, interval_us: u64) -> usize {",
    )?;
    let visible_moves = moves.replace("\n    ", "\n    pub(super) ");
    Some(format!(
        "{limit}\n#[derive(Clone, Copy)]\npub(super) {visible_moves}\npub(super) {runs}\npub(super) {budget}\n"
    ))
}

/// Only used for audited, top-level items whose closing brace starts a line.
fn item<'a>(source: &'a str, signature: &str) -> Option<&'a str> {
    indented_item(source, signature, "}")
}

fn indented_item<'a>(source: &'a str, signature: &str, end: &str) -> Option<&'a str> {
    let marker = format!("\n{signature}");
    let start = source.find(&marker)? + 1;
    let tail = &source[start..];
    let end = format!("\n{end}");
    Some(&tail[..tail.find(&end)? + end.len()])
}
