//! Portable staging admission policy.

/// A soft per-frame admission limit. A single upload can cross it; unserved
/// slots can be retried on later frames.
pub(crate) fn prefetch_limit(bytes: u64, limited: bool, staging: u64) -> u64 {
    if limited && staging >= 1 << 30 {
        bytes.min(64 << 20)
    } else {
        bytes
    }
}
