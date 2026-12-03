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
    let marker = format!("\n{signature}");
    let start = source.find(&marker)? + 1;
    let tail = &source[start..];
    Some(&tail[..tail.find("\n}")? + 2])
}
