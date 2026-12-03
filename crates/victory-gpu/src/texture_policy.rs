//! Portable parts of the draw-time texture policy.

/// Read the first and exclusive end record at byte 0x78 of bake constants.
pub(crate) fn bake_record_range(constants: &[u32]) -> Option<(u32, u32)> {
    const RANGE_AT: usize = 0x78 / 4;
    const MOST_RECORDS: u32 = 256;
    match constants.get(RANGE_AT..RANGE_AT + 2) {
        Some(&[first, end]) if end > first && end - first <= MOST_RECORDS => Some((first, end)),
        _ => None,
    }
}

/// The first 1,024 distinct nonzero slots that hold a texture view, in input order.
pub(crate) fn bake_candidates(words: Vec<u32>, names_texture: impl Fn(u32) -> bool) -> Vec<u32> {
    const MOST_SOURCES: usize = 1024;
    let mut seen = std::collections::HashSet::new();
    words
        .into_iter()
        .filter(|&w| w != 0 && seen.insert(w) && names_texture(w))
        .take(MOST_SOURCES)
        .collect()
}

/// A soft per-frame admission limit. A single upload can cross it; unserved
/// slots can be retried on later frames.
pub(crate) fn prefetch_limit(bytes: u64, limited: bool, staging: u64) -> u64 {
    if limited && staging >= 1 << 30 {
        bytes.min(64 << 20)
    } else {
        bytes
    }
}
