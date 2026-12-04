//! Build-only adapters for portable items still embedded in older GPU modules.
//! Fixtures compile the revision's own source. The extraction changes visibility
//! only, and the original source remains in the comparison snapshot.

use std::{fs, path::Path};

pub fn texture_barriers(out: &Path) -> bool {
    let path = Path::new("../../crates/victory-gpu/src/waits.rs");
    let thin = Path::new("../../crates/victory-gpu/src/list/thin.rs");
    let host = Path::new("../../crates/victory-gpu/src/host.rs");
    for path in [path, thin, host] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let Ok(source) = fs::read_to_string(path) else {
        return false;
    };
    let asked = "#[derive(Clone, Copy, PartialEq, Eq, Debug)]\npub(crate) struct Asked";
    let Some((types, planner)) = source.split_once(asked) else {
        return false;
    };
    let Some((_, types)) = types.split_once("pub(crate) const COMPUTE") else {
        return false;
    };
    let types = types.split("#[cfg(windows)]").next().unwrap();
    let Some((planner, _)) = planner.split_once("#[cfg(windows)]\npub(crate) fn precise") else {
        return false;
    };
    let planner = planner.replace("all(windows, feature = \"diagnostics\")", "any()");
    fs::write(
        out.join("barrier_waits.rs"),
        format!("pub(crate) const COMPUTE{types}{asked}{planner}"),
    ).expect("write production barrier parser");
    if source.contains("pub(crate) fn scope_textures")
        && let (Ok(thin), Ok(host)) = (fs::read_to_string(thin), fs::read_to_string(host))
        && let Some((_, codec)) = thin.split_once("const TEXTURE_WAIT_WORDS:")
        && let Some((codec, _)) = codec.split_once("extern \"system\" fn viewports")
        && let (Some(legal), Some(matches)) = (
            item(&host, "pub(crate) fn legal_for(flags: u32, state: u32) -> u32 {"),
            item(&host, "pub(crate) fn barrier_state_matches(flags: u32, current: Option<u32>, before: u32, after: u32) -> bool {"),
        )
    {
        let codec = codec.replace("crate::waits", "waits");
        fs::write(out.join("barrier_codec.rs"), format!("const TEXTURE_WAIT_WORDS:{codec}\n{legal}\n{matches}"))
            .expect("write production thin barrier decoder");
        println!("cargo::rustc-cfg=has_scoped_barrier_planner");
    }
    true
}

pub fn clean_watch_ranges(out: &Path) -> bool {
    let path = Path::new("../../crates/victory-gpu/src/watch.rs");
    println!("cargo:rerun-if-changed={}", path.display());
    let Ok(source) = fs::read_to_string(path) else {
        return false;
    };
    let (Some(bits), Some(blocks), Some(mask), Some(guard)) = (
        item(&source, "impl Bits {"),
        item(&source, "impl Blocks {"),
        item(&source, "fn in_word(at: usize, from: usize, to: usize) -> u64 {"),
        item(&source, "fn guard(start: usize, end: usize) -> Option<Vec<usize>> {"),
    ) else {
        return false;
    };
    let Some(predicate) = guard.lines().find_map(|line| {
        line.trim()
            .strip_prefix("if g.clean.")?
            .strip_suffix(" && !BESIDE.any(first, last) {")
    }) else {
        return false;
    };
    let implementation = match predicate {
        "range(first..last).count() == last - first" => "count_set_bits",
        "covers(first, last)" => "check_bitmap_words",
        _ => return false,
    };
    let generated = format!(
        "use std::ops::{{Bound, RangeBounds}};\n\
         struct Bits([std::sync::atomic::AtomicPtr<BitsPiece>; Bits::PIECES]);\n\
         type BitsPiece = [std::sync::atomic::AtomicU64; Bits::WORDS];\n\
         pub(super) struct Blocks(Bits);\n\
         {bits}\n{blocks}\n{mask}\n\
         pub(super) const IMPLEMENTATION: &str = {implementation:?};\n\
         pub(super) fn setup(clean: std::ops::Range<usize>) -> Blocks {{\n\
             let set = Blocks::new();\n\
             set.insert_all(clean);\n\
             set\n\
         }}\n\
         pub(super) fn clear(set: &Blocks, block: usize) {{ set.remove(block); }}\n\
         pub(super) fn covers(set: &Blocks, first: usize, last: usize) -> bool {{ set.{predicate} }}\n"
    );
    fs::write(out.join("historical_watch.rs"), generated).expect("write write-watch bitmap items");
    true
}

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

pub fn span_policy(out: &Path) -> bool {
    let draw = Path::new("../../crates/victory-gpu/src/draw.rs");
    let host = Path::new("../../crates/victory-gpu/src/host.rs");
    for path in [draw, host] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let (Ok(draw), Ok(host)) = (fs::read_to_string(draw), fs::read_to_string(host)) else {
        return false;
    };
    let Some(by_copy) = host
        .split("\npub(crate) type ByCopy<T> =")
        .nth(1)
        .and_then(|tail| tail.split_once(';').map(|(alias, _)| alias))
    else {
        return false;
    };
    let Some(hasher) = item(&host, "impl std::hash::Hasher for AddressHash {") else {
        return false;
    };
    if by_copy.trim()
        != "std::collections::HashMap<usize, T, std::hash::BuildHasherDefault<AddressHash>>"
        || !host.contains("\npub(crate) struct AddressHash(u64);")
        || !draw.contains("\nstruct HeapRanges<T>(Vec<Option<(T, u64, u64)>>);")
    {
        return false;
    }
    let Some(ranges) = item(&draw, "impl<T> HeapRanges<T> {") else {
        return false;
    };
    let Some(fold) = ["    ", "        "].into_iter().find_map(|indent| {
        indented_item(
            &draw,
            &format!("{indent}for (shadow, from, to) in ranges.ranges() {{"),
            &format!("{indent}}}"),
        )
    }) else {
        return false;
    };
    let generated = if let (Some(copy), Some(index), Some(remember), Some(publish)) = (
        item(&draw, "struct CopySpan {"),
        item(&draw, "impl SpanIndex {"),
        item(&draw, "fn remember_buffer_range("),
        indented_item(
            &draw,
            "        let valid = index.ordered().into_iter().all(|(slot, (key, from, to), members)| {",
            "        });",
        ),
    ) {
        let index = index.replace("crate::host::", "host::");
        let remember = remember.replace("std::sync::Arc<crate::shadow::Shadow>", "Shadow");
        format!(
            "#[derive(Default)]\n{copy}\ntype CopyRange = (usize, u64, u64);\n#[derive(Default)]\nstruct SpanIndex(host::ByCopy<CopySpan>);\n{index}\n{remember}\n\
             fn apply(ranges: &mut HeapRanges<Shadow>, index: &mut Option<SpanIndex>, slot: u32, range: Option<ShadowRange>) {{ remember_buffer_range(ranges, index, slot, range); }}\n\
             fn start_index() -> Option<SpanIndex> {{ std::env::var_os(\"VICTORY_HEAP_SPAN_INDEX\").is_some_and(|v| v == \"1\").then(SpanIndex::default) }}\n\
             fn publish_index(ranges: &HeapRanges<Shadow>, index: &mut SpanIndex) -> Option<Plan> {{
                 let mut spans = host::ByCopy::default(); let mut views = 0u32;
                 {publish}
                 valid.then_some(Plan(spans, views))
             }}\n"
        )
    } else if !draw.contains("struct SpanIndex(") {
        "type SpanIndex = ();
         fn start_index() -> Option<SpanIndex> { None }
         fn apply(ranges: &mut HeapRanges<Shadow>, _: &mut Option<SpanIndex>, slot: u32, range: Option<ShadowRange>) { ranges.set(slot, range); }
         fn publish_index(_: &HeapRanges<Shadow>, _: &mut SpanIndex) -> Option<Plan> { None }".to_owned()
    } else {
        return false;
    };
    let wrapper = include_str!("historical_span_fixture.rs");
    let generated = format!(
        "mod host {{ #[derive(Default)] pub(crate) struct AddressHash(u64); pub(crate) type ByCopy<T> = {by_copy}; {hasher} }}
         #[derive(Default)] struct HeapRanges<T>(Vec<Option<(T, u64, u64)>>);
         #[allow(dead_code)] {ranges}
         fn full_fold(ranges: &HeapRanges<Shadow>) -> Plan {{
             let mut spans = host::ByCopy::default(); let mut views = 0u32;
             {fold} Plan(spans, views)
         }}
         {generated}
         {wrapper}
        "
    );
    fs::write(out.join("historical_span.rs"), generated).expect("write descriptor span fixture");
    true
}

pub fn texture_queue(out: &Path) -> bool {
    let descriptors = Path::new("../../crates/victory-gpu/src/descriptor/host.rs");
    let draw = Path::new("../../crates/victory-gpu/src/draw.rs");
    let stream_policy = Path::new("../../crates/victory-gpu/src/descriptor/stream_policy.rs");
    for path in [descriptors, draw, stream_policy] {
        let watched = if path.exists() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        println!("cargo:rerun-if-changed={}", watched.display());
    }
    let (Ok(source), Ok(draw)) = (fs::read_to_string(descriptors), fs::read_to_string(draw)) else {
        return false;
    };
    let (Some(waiting), Some(scan), Some(order)) = (
        item(&source, "struct Waiting {"),
        indented_item(
            &source,
            "    fn scan(&self, frame: u64, collect: bool) -> (Due, [u64; 7]) {",
            "    }",
        ),
        indented_item(
            &source,
            "    fn in_order([mut again, mut fresh]: Due, max: usize, frame: u64) -> Vec<(u32, u64)> {",
            "    }",
        ),
    ) else {
        return false;
    };
    let has_policy = stream_policy.is_file();
    let generated = if has_policy {
        let Ok(policy_path) = stream_policy.canonicalize() else {
            return false;
        };
        let Some(next) = indented_item(
            &source,
            "    fn stream_next(&mut self, frame: u64, remaining: usize) -> (Option<(u32, u64, u64)>, usize) {",
            "    }",
        ) else {
            return false;
        };
        let adapted_next = next.replace("crate::descriptor::stream_policy", "stream_policy");
        format!(
            "#[path = {policy_path:?}]\n\
             #[allow(dead_code)]\n\
             pub(super) mod stream_policy;\n\
             type Cursor = stream_policy::DueCursor;\n\
             use stream_policy::{{sample_due, texture_stream_micros, texture_stream_spent}};\n\
             impl TextureQueue {{ {adapted_next} }}\n\
             const BUDGETED: bool = true;\n\
             const INDEXED_DUE_CURSOR: bool = true;\n"
        )
    } else if let (Some(next), Some(budget), Some(spent)) = (
        indented_item(
            &source,
            "    fn stream_next(&mut self, frame: u64, remaining: usize) -> (Option<(u32, u64, u64)>, usize) {",
            "    }",
        ),
        item(
            &draw,
            "fn texture_stream_micros(interval: u64, pending: usize, room: bool) -> u64 {",
        ),
        item(
            &draw,
            "fn texture_stream_spent(frame: u64, previous: (u64, u64), limit: u64) -> Option<u64> {",
        ),
    ) {
        format!(
            "type Cursor = Option<u32>;\n\
             fn sample_due(_: &std::collections::BTreeSet<(u64, u32)>, total_slots: usize, _: u64) -> (usize, bool, usize) {{ (total_slots, total_slots >= 1024, total_slots) }}\n\
             impl TextureQueue {{ {next} }}\n{budget}\n{spent}\n\
             const BUDGETED: bool = true;\n\
             const INDEXED_DUE_CURSOR: bool = false;\n"
        )
    } else if !source.contains("fn stream_next(") {
        // Adapts the old scan/sort path (including `#295` `by_due`) to the common fixture;
        // the dummy methods are compile-only for the unreachable budgeted branch.
        "type Cursor = Option<u32>;\n\
         fn sample_due(_: &std::collections::BTreeSet<(u64, u32)>, total_slots: usize, _: u64) -> (usize, bool, usize) { (total_slots, total_slots >= 1024, total_slots) }\n\
         impl TextureQueue { fn stream_next(&mut self, _: u64, _: usize) -> (Option<(u32, u64, u64)>, usize) { unreachable!() } }\n\
         fn texture_stream_micros(_: u64, _: usize, _: bool) -> u64 { unreachable!() }\n\
         fn texture_stream_spent(_: u64, _: (u64, u64), _: u64) -> Option<u64> { unreachable!() }\n\
         const BUDGETED: bool = false;\n\
         const INDEXED_DUE_CURSOR: bool = false;\n".to_owned()
    } else {
        return false;
    };
    let ready_index = if source.contains("stream_ready:") && has_policy {
        "type ReadyIndex = stream_policy::ReadyIndex;
         fn update_ready(ready: &mut ReadyIndex, slot: u32, due: u64, written: u64, add: bool) {
             ready.update(slot, due, written, add);
         }"
    } else {
        "type ReadyIndex = ();
         fn update_ready(_: &mut ReadyIndex, _: u32, _: u64, _: u64, _: bool) {}"
    };
    let wrapper = include_str!("historical_queue_fixture.rs");
    let indexed_scan = scan.contains(".by_due.range(");
    let queue_held = if scan.contains("QUEUE_HELD[") {
        // Historical RT branches also record held-slot census diagnostics.
        let Some((_, declaration)) = source.split_once("\npub(crate) static QUEUE_HELD:") else {
            return false;
        };
        let Some((declaration, _)) = declaration.split_once(";\n") else {
            return false;
        };
        format!("static QUEUE_HELD:{declaration};")
    } else {
        String::new()
    };
    let output = format!(
        "type Due = [Vec<(u64, u32, u64)>; 2];\nconst INDEXED_SCAN: bool = {indexed_scan};\n{queue_held}\n#[allow(dead_code)]\n{waiting}\nimpl TextureQueue {{ {scan}\n{order} }}\n{generated}\n{ready_index}\n{wrapper}"
    );
    fs::write(out.join("historical_queue.rs"), output).expect("write historical texture queue");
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
