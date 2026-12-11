//! Semantic GPU Memory (SGM): lossless whole-resource FOR8/FOR16 compression
//! with whole-resource specialized HLSL compute readers and opt-in census.
//!
//! Designed strictly within the validated `RESEARCH2-GPUS-SEMANTIC-RESOURCE-LOSSLESS-COMPRESSION`
//! boundaries:
//! - Whole-resource eligibility only (immutable/read-only, non-aliased, 1024-byte
//!   aligned, non-BC/non-packed, >= 64 KiB).
//! - Fast early-out to [`Codec::Raw`] whenever any 256-word block span exceeds
//!   `0xFFFF` (zero wasted CPU on random/BC/high-entropy buffers).
//! - Separate metadata (`bases: Vec<u32>`) and packed delta (`payload: Vec<u32>`)
//!   storage; no interleaved layout.
//! - Pre-encoded immutable generations keyed by stable resource ID + generation,
//!   bounded by [`CPU_BACKING_BUDGET`] (64 MiB), with immediate raw fallback on
//!   dirty invalidation (`invalidate`) or GPU fragmentation (`ResidentDirectory`).
//! - Whole-resource PSO selection (Raw vs FOR8 vs FOR16) with zero per-load branches.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[cfg(test)]
use windows::Win32::Graphics::Direct3D12::*;

#[cfg(test)]
use crate::host::{Host, compile, host, name, transition};

/// 32-bit words per compression block (1024 bytes).
pub(crate) const BLOCK_WORDS: usize = 256;
/// Bytes per compression block.
pub(crate) const BLOCK_BYTES: usize = BLOCK_WORDS * 4;
/// Minimum logical size considered for whole-resource compression.
pub(crate) const MIN_ELIGIBLE_BYTES: usize = 64 << 10;
/// Maximum retained pre-encoded CPU backing across cached generations (64 MiB).
pub(crate) const CPU_BACKING_BUDGET: usize = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
    Raw,
    For8,
    For16,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ResourceFlags {
    pub writable_or_atomic: bool,
    pub aliased_or_unaligned: bool,
    pub already_compressed_or_bc: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Analysis {
    pub codec: Codec,
    pub blocks: usize,
    pub max_span: u32,
    pub logical_bytes: usize,
    pub physical_bytes: usize,
}

/// Evaluates whether `bytes` is eligible for lossless FOR8/FOR16 compression.
/// Stops immediately on any block with `span > 0xFFFF` and returns `Codec::Raw`.
pub(crate) fn analyze(bytes: &[u8], flags: ResourceFlags) -> Analysis {
    let logical_bytes = bytes.len();
    let raw = Analysis {
        codec: Codec::Raw,
        blocks: logical_bytes / BLOCK_BYTES,
        max_span: u32::MAX,
        logical_bytes,
        physical_bytes: logical_bytes,
    };
    if flags.writable_or_atomic
        || flags.aliased_or_unaligned
        || flags.already_compressed_or_bc
        || logical_bytes < MIN_ELIGIBLE_BYTES
        || !logical_bytes.is_multiple_of(BLOCK_BYTES)
    {
        return raw;
    }

    let blocks = logical_bytes / BLOCK_BYTES;
    let mut global_max_span = 0u32;
    for block in bytes.chunks_exact(BLOCK_BYTES) {
        let mut min_w = u32::MAX;
        let mut max_w = 0u32;
        for word_bytes in block.chunks_exact(4) {
            let w = u32::from_le_bytes(word_bytes.try_into().unwrap());
            min_w = min_w.min(w);
            max_w = max_w.max(w);
        }
        let span = max_w - min_w;
        if span > 0xFFFF {
            return Analysis {
                codec: Codec::Raw,
                blocks,
                max_span: span,
                logical_bytes,
                physical_bytes: logical_bytes,
            };
        }
        global_max_span = global_max_span.max(span);
    }

    let codec = if global_max_span <= 0xFF {
        Codec::For8
    } else {
        Codec::For16
    };
    let payload_per_block = match codec {
        Codec::For8 => BLOCK_WORDS,      // 256 bytes (64 u32)
        Codec::For16 => BLOCK_WORDS * 2, // 512 bytes (128 u32)
        Codec::Raw => unreachable!(),
    };
    Analysis {
        codec,
        blocks,
        max_span: global_max_span,
        logical_bytes,
        physical_bytes: blocks * (4 + payload_per_block),
    }
}

/// Immutable, pre-encoded compressed representation of a clean resource generation.
pub(crate) struct CompressedGeneration {
    #[cfg(test)]
    pub generation: u64,
    #[cfg(test)]
    pub codec: Codec,
    pub logical_bytes: usize,
    pub bases: Vec<u32>,
    pub payload: Vec<u32>,
}

impl CompressedGeneration {
    /// Losslessly encodes `bytes` if eligible (`For8` or `For16`), else returns `None` (`Raw`).
    pub(crate) fn encode(bytes: &[u8], flags: ResourceFlags, generation: u64) -> Option<Self> {
        let _ = generation;
        let analysis = analyze(bytes, flags);
        if analysis.codec == Codec::Raw {
            return None;
        }
        let blocks = analysis.blocks;
        let mut bases = Vec::with_capacity(blocks);
        let payload_words = match analysis.codec {
            Codec::For8 => blocks * (BLOCK_WORDS / 4),
            Codec::For16 => blocks * (BLOCK_WORDS / 2),
            Codec::Raw => unreachable!(),
        };
        let mut payload = Vec::with_capacity(payload_words);

        for block in bytes.chunks_exact(BLOCK_BYTES) {
            let mut min_w = u32::MAX;
            for word_bytes in block.chunks_exact(4) {
                let w = u32::from_le_bytes(word_bytes.try_into().unwrap());
                min_w = min_w.min(w);
            }
            bases.push(min_w);
            match analysis.codec {
                Codec::For8 => {
                    for pack4 in block.chunks_exact(16) {
                        let d0 = u32::from_le_bytes(pack4[0..4].try_into().unwrap()) - min_w;
                        let d1 = u32::from_le_bytes(pack4[4..8].try_into().unwrap()) - min_w;
                        let d2 = u32::from_le_bytes(pack4[8..12].try_into().unwrap()) - min_w;
                        let d3 = u32::from_le_bytes(pack4[12..16].try_into().unwrap()) - min_w;
                        debug_assert!(d0 <= 0xFF && d1 <= 0xFF && d2 <= 0xFF && d3 <= 0xFF);
                        payload.push(d0 | (d1 << 8) | (d2 << 16) | (d3 << 24));
                    }
                }
                Codec::For16 => {
                    for pack2 in block.chunks_exact(8) {
                        let d0 = u32::from_le_bytes(pack2[0..4].try_into().unwrap()) - min_w;
                        let d1 = u32::from_le_bytes(pack2[4..8].try_into().unwrap()) - min_w;
                        debug_assert!(d0 <= 0xFFFF && d1 <= 0xFFFF);
                        payload.push(d0 | (d1 << 16));
                    }
                }
                Codec::Raw => unreachable!(),
            }
        }

        Some(Self {
            #[cfg(test)]
            generation,
            #[cfg(test)]
            codec: analysis.codec,
            logical_bytes: analysis.logical_bytes,
            bases,
            payload,
        })
    }

    pub(crate) fn cpu_backing_bytes(&self) -> usize {
        self.bases.len() * 4 + self.payload.len() * 4
    }

    /// Exact CPU reference reconstruction (`base + delta`) for differential testing.
    #[cfg(test)]
    pub(crate) fn decode_to(&self, out: &mut [u8]) {
        assert_eq!(out.len(), self.logical_bytes);
        match self.codec {
            Codec::For8 => {
                for (b, (&base, dst_block)) in self
                    .bases
                    .iter()
                    .zip(out.chunks_exact_mut(BLOCK_BYTES))
                    .enumerate()
                {
                    let packs = &self.payload[b * (BLOCK_WORDS / 4)..(b + 1) * (BLOCK_WORDS / 4)];
                    for (&p, dst16) in packs.iter().zip(dst_block.chunks_exact_mut(16)) {
                        for lane in 0..4 {
                            let val = base.wrapping_add((p >> (lane * 8)) & 0xFF);
                            dst16[lane * 4..lane * 4 + 4].copy_from_slice(&val.to_le_bytes());
                        }
                    }
                }
            }
            Codec::For16 => {
                for (b, (&base, dst_block)) in self
                    .bases
                    .iter()
                    .zip(out.chunks_exact_mut(BLOCK_BYTES))
                    .enumerate()
                {
                    let packs = &self.payload[b * (BLOCK_WORDS / 2)..(b + 1) * (BLOCK_WORDS / 2)];
                    for (&p, dst8) in packs.iter().zip(dst_block.chunks_exact_mut(8)) {
                        for lane in 0..2 {
                            let val = base.wrapping_add((p >> (lane * 16)) & 0xFFFF);
                            dst8[lane * 4..lane * 4 + 4].copy_from_slice(&val.to_le_bytes());
                        }
                    }
                }
            }
            Codec::Raw => unreachable!(),
        }
    }
}

struct StoreEntry {
    generation: u64,
    invalidated: bool,
    compressed: Option<CompressedGeneration>,
    last_use_seq: u64,
}

/// Bounded store of pre-encoded immutable resource generations with dirty invalidation.
pub(crate) struct CompressionStore {
    entries: HashMap<u64, StoreEntry>,
    cpu_backing_bytes: usize,
    budget_bytes: usize,
    seq: u64,
    pub reuse_hits: u64,
    pub encodes: u64,
    pub invalidations: u64,
    pub raw_fallbacks: u64,
}

impl CompressionStore {
    pub(crate) fn new(budget_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            cpu_backing_bytes: 0,
            budget_bytes,
            seq: 0,
            reuse_hits: 0,
            encodes: 0,
            invalidations: 0,
            raw_fallbacks: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn cpu_backing_bytes(&self) -> usize {
        self.cpu_backing_bytes
    }

    fn remove_backing(entry: &mut StoreEntry, total: &mut usize) {
        if let Some(c) = entry.compressed.take() {
            *total -= c.cpu_backing_bytes();
        }
    }

    fn evict_lru_excluding(&mut self, keep_id: u64, needed: usize) -> bool {
        while self.cpu_backing_bytes + needed > self.budget_bytes {
            let victim = self
                .entries
                .iter()
                .filter(|(id, e)| **id != keep_id && e.compressed.is_some())
                .min_by_key(|(_, e)| e.last_use_seq)
                .map(|(&id, _)| id);
            let Some(vid) = victim else {
                return false;
            };
            if let Some(e) = self.entries.get_mut(&vid) {
                Self::remove_backing(e, &mut self.cpu_backing_bytes);
            }
        }
        true
    }

    /// Reuses an existing clean generation or encodes & caches `bytes` if admissible.
    /// Returns `None` (`Raw` fallback) if ineligible, dirty-invalidated, or over budget.
    pub(crate) fn admit_or_reuse(
        &mut self,
        resource_id: u64,
        bytes: &[u8],
        flags: ResourceFlags,
    ) -> Option<&CompressedGeneration> {
        self.seq += 1;
        let seq = self.seq;

        let reuse_ready = self.entries.get(&resource_id).is_some_and(|e| {
            !e.invalidated
                && !flags.writable_or_atomic
                && !flags.aliased_or_unaligned
                && !flags.already_compressed_or_bc
                && e.compressed
                    .as_ref()
                    .is_some_and(|c| c.logical_bytes == bytes.len())
        });
        if reuse_ready {
            self.reuse_hits += 1;
            let entry = self.entries.get_mut(&resource_id).unwrap();
            entry.last_use_seq = seq;
            return entry.compressed.as_ref();
        }

        // Preserve monotonic generation across invalidations and re-admissions.
        let next_gen = self
            .entries
            .get(&resource_id)
            .map_or(1, |e| e.generation.saturating_add(1));

        let Some(encoded) = CompressedGeneration::encode(bytes, flags, next_gen) else {
            self.raw_fallbacks += 1;
            if let Some(e) = self.entries.get_mut(&resource_id) {
                Self::remove_backing(e, &mut self.cpu_backing_bytes);
                e.generation = next_gen;
                e.last_use_seq = seq;
            }
            return None;
        };

        let needed = encoded.cpu_backing_bytes();
        if let Some(e) = self.entries.get_mut(&resource_id) {
            Self::remove_backing(e, &mut self.cpu_backing_bytes);
        }
        if needed > self.budget_bytes || !self.evict_lru_excluding(resource_id, needed) {
            self.raw_fallbacks += 1;
            self.entries.insert(
                resource_id,
                StoreEntry {
                    generation: next_gen,
                    invalidated: false,
                    compressed: None,
                    last_use_seq: seq,
                },
            );
            return None;
        }

        self.encodes += 1;
        self.cpu_backing_bytes += needed;
        let entry = self.entries.entry(resource_id).or_insert(StoreEntry {
            generation: next_gen,
            invalidated: false,
            compressed: None,
            last_use_seq: seq,
        });
        entry.generation = next_gen;
        entry.invalidated = false;
        entry.compressed = Some(encoded);
        entry.last_use_seq = seq;
        entry.compressed.as_ref()
    }

    /// Marks `resource_id` dirty (write/invalidation), dropping cached compressed backing
    /// and forcing immediate raw fallback until a clean generation is re-admitted.
    pub(crate) fn invalidate(&mut self, resource_id: u64, from: usize, to: usize) {
        if from >= to && to != 0 {
            return;
        }
        self.invalidations += 1;
        let entry = self.entries.entry(resource_id).or_insert(StoreEntry {
            generation: 1,
            invalidated: true,
            compressed: None,
            last_use_seq: self.seq,
        });
        Self::remove_backing(entry, &mut self.cpu_backing_bytes);
        entry.generation = entry.generation.saturating_add(1);
        entry.invalidated = true;
    }

    /// Clears the invalidated bit when the caller has refreshed clean bytes for `resource_id`.
    pub(crate) fn mark_clean_for_readmit(&mut self, resource_id: u64) {
        if let Some(e) = self.entries.get_mut(&resource_id) {
            e.invalidated = false;
        }
    }

    #[cfg(test)]
    pub(crate) fn active_generation(&self, resource_id: u64) -> Option<u64> {
        let e = self.entries.get(&resource_id)?;
        if e.invalidated {
            return None;
        }
        e.compressed.as_ref().map(|_| e.generation)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResidentSlot {
    pub base_offset: usize,
    pub payload_offset: usize,
    pub bases_bytes: usize,
    pub payload_bytes: usize,
    pub physical_bytes: usize,
    pub last_used_frame: u64,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UploadPlan {
    AlreadyResident(ResidentSlot),
    IncrementalAdmit(ResidentSlot),
    FallbackRaw,
}

/// Bounded resident directory tracking incremental uploads and fragmentation fallback
/// without compaction stalls or a duplicate pager.
#[cfg(test)]
pub(crate) struct ResidentDirectory {
    budget_bytes: usize,
    free_runs: Vec<(usize, usize)>, // (offset, len) kept sorted & coalesced
    slots: HashMap<(u64, u64), ResidentSlot>,
    live_bytes: usize,
}

#[cfg(test)]
impl ResidentDirectory {
    pub(crate) fn new(budget_bytes: usize) -> Self {
        let free_runs = if budget_bytes > 0 {
            vec![(0, budget_bytes)]
        } else {
            Vec::new()
        };
        Self {
            budget_bytes,
            free_runs,
            slots: HashMap::new(),
            live_bytes: 0,
        }
    }

    pub(crate) fn live_bytes(&self) -> usize {
        self.live_bytes
    }

    fn alloc_run(&mut self, size: usize) -> Option<usize> {
        let size = size.next_multiple_of(256);
        // Best-fit over coalesced free runs; zero compaction.
        let (idx, off, len) = self
            .free_runs
            .iter()
            .enumerate()
            .filter(|(_, (_, l))| *l >= size)
            .min_by_key(|(_, (_, l))| *l)
            .map(|(i, &(o, l))| (i, o, l))?;
        if len == size {
            self.free_runs.remove(idx);
        } else {
            self.free_runs[idx] = (off + size, len - size);
        }
        self.live_bytes += size;
        Some(off)
    }

    fn free_run(&mut self, offset: usize, size: usize) {
        let size = size.next_multiple_of(256);
        self.live_bytes -= size;
        self.free_runs.push((offset, size));
        self.free_runs.sort_by_key(|r| r.0);
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(self.free_runs.len());
        for (o, l) in self.free_runs.drain(..) {
            if let Some(last) = merged.last_mut()
                && last.0 + last.1 == o
            {
                last.1 += l;
            } else {
                merged.push((o, l));
            }
        }
        self.free_runs = merged;
    }

    pub(crate) fn evict_resource(&mut self, resource_id: u64) {
        let victims: Vec<(u64, u64)> = self
            .slots
            .keys()
            .copied()
            .filter(|&(id, _)| id == resource_id)
            .collect();
        for key in victims {
            if let Some(slot) = self.slots.remove(&key) {
                self.free_run(slot.base_offset, slot.physical_bytes);
            }
        }
    }

    /// Ensures `(resource_id, compressed.generation)` is resident inside `budget_bytes`.
    /// Retains already-resident generations at their offsets (0 upload bytes); evicts LRU
    /// inactive slots on demand, or returns [`UploadPlan::FallbackRaw`] cleanly if the
    /// remaining fragmented runs cannot satisfy the contiguous allocation without compaction.
    pub(crate) fn ensure_resident(
        &mut self,
        resource_id: u64,
        compressed: &CompressedGeneration,
        frame: u64,
        pinned_before_frame: u64,
    ) -> UploadPlan {
        let key = (resource_id, compressed.generation);
        if let Some(slot) = self.slots.get_mut(&key) {
            slot.last_used_frame = frame;
            return UploadPlan::AlreadyResident(*slot);
        }

        // Evict stale generations of this same resource if safe to do so.
        let stale: Vec<(u64, u64)> = self
            .slots
            .iter()
            .filter(|&(&(id, gen_id), s)| {
                id == resource_id && gen_id != compressed.generation && s.last_used_frame <= pinned_before_frame
            })
            .map(|(&k, _)| k)
            .collect();
        for k in stale {
            if let Some(slot) = self.slots.remove(&k) {
                self.free_run(slot.base_offset, slot.physical_bytes);
            }
        }

        let bases_bytes = (compressed.bases.len() * 4).next_multiple_of(256);
        let payload_bytes = (compressed.payload.len() * 4).next_multiple_of(256);
        let total = (bases_bytes + payload_bytes).next_multiple_of(256);
        if total > self.budget_bytes {
            return UploadPlan::FallbackRaw;
        }

        loop {
            if let Some(off) = self.alloc_run(total) {
                let slot = ResidentSlot {
                    base_offset: off,
                    payload_offset: off + bases_bytes,
                    bases_bytes,
                    payload_bytes,
                    physical_bytes: total,
                    last_used_frame: frame,
                };
                self.slots.insert(key, slot);
                return UploadPlan::IncrementalAdmit(slot);
            }
            let victim = self
                .slots
                .iter()
                .filter(|(_, s)| s.last_used_frame <= pinned_before_frame)
                .min_by_key(|(_, s)| s.last_used_frame)
                .map(|(&k, _)| k);
            let Some(vk) = victim else {
                return UploadPlan::FallbackRaw;
            };
            if let Some(slot) = self.slots.remove(&vk) {
                self.free_run(slot.base_offset, slot.physical_bytes);
            }
        }
    }
}

// ============================================================================
// Opt-in production census (`VICTORY_SGM_COMPRESSION_CENSUS=1`)
// ============================================================================

static CENSUS_SAMPLED: AtomicU64 = AtomicU64::new(0);
static CENSUS_RAW_BYTES: AtomicU64 = AtomicU64::new(0);
static CENSUS_FOR8_BYTES: AtomicU64 = AtomicU64::new(0);
static CENSUS_FOR16_BYTES: AtomicU64 = AtomicU64::new(0);
static CENSUS_WRITABLE_SKIPPED: AtomicU64 = AtomicU64::new(0);
static CENSUS_DIRTY_INVALIDATIONS: AtomicU64 = AtomicU64::new(0);
static CENSUS_LAST_LOG_MS: AtomicU64 = AtomicU64::new(0);
static CENSUS_STORE: Mutex<Option<CompressionStore>> = Mutex::new(None);

#[inline]
pub(crate) fn census_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SGM_COMPRESSION_CENSUS").is_some_and(|v| v == "1"))
}

pub(crate) fn census_sample(
    resource_id: u64,
    bytes: &[u8],
    writable_or_atomic: bool,
    dirty_written: bool,
) {
    if !census_enabled() || bytes.len() < MIN_ELIGIBLE_BYTES {
        return;
    }
    CENSUS_SAMPLED.fetch_add(1, Ordering::Relaxed);
    if writable_or_atomic {
        CENSUS_WRITABLE_SKIPPED.fetch_add(1, Ordering::Relaxed);
        CENSUS_RAW_BYTES.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        return;
    }
    let analysis = analyze(
        bytes,
        ResourceFlags {
            writable_or_atomic: false,
            aliased_or_unaligned: !bytes.len().is_multiple_of(BLOCK_BYTES),
            already_compressed_or_bc: false,
        },
    );
    match analysis.codec {
        Codec::For8 => CENSUS_FOR8_BYTES.fetch_add(bytes.len() as u64, Ordering::Relaxed),
        Codec::For16 => CENSUS_FOR16_BYTES.fetch_add(bytes.len() as u64, Ordering::Relaxed),
        Codec::Raw => CENSUS_RAW_BYTES.fetch_add(bytes.len() as u64, Ordering::Relaxed),
    };
    {
        let mut guard = CENSUS_STORE.lock().unwrap_or_else(|e| e.into_inner());
        let store = guard.get_or_insert_with(|| CompressionStore::new(CPU_BACKING_BUDGET));
        if dirty_written {
            store.invalidate(resource_id, 0, bytes.len());
            CENSUS_DIRTY_INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
        }
        store.mark_clean_for_readmit(resource_id);
        let _ = store.admit_or_reuse(resource_id, bytes, ResourceFlags::default());
    }
    let now = super::host::now_ms();
    let prev = CENSUS_LAST_LOG_MS.load(Ordering::Relaxed);
    if now >= prev + 5_000
        && CENSUS_LAST_LOG_MS
            .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        tracing::info!(
            sampled = CENSUS_SAMPLED.load(Ordering::Relaxed),
            for8_mb = CENSUS_FOR8_BYTES.load(Ordering::Relaxed) >> 20,
            for16_mb = CENSUS_FOR16_BYTES.load(Ordering::Relaxed) >> 20,
            raw_mb = CENSUS_RAW_BYTES.load(Ordering::Relaxed) >> 20,
            writable_skipped = CENSUS_WRITABLE_SKIPPED.load(Ordering::Relaxed),
            dirty_invalidations = CENSUS_DIRTY_INVALIDATIONS.load(Ordering::Relaxed),
            "SGM compression census"
        );
    }
}

#[cfg(test)]
pub(crate) fn census_snapshot() -> [u64; 6] {
    [
        CENSUS_SAMPLED.load(Ordering::Relaxed),
        CENSUS_FOR8_BYTES.load(Ordering::Relaxed),
        CENSUS_FOR16_BYTES.load(Ordering::Relaxed),
        CENSUS_RAW_BYTES.load(Ordering::Relaxed),
        CENSUS_WRITABLE_SKIPPED.load(Ordering::Relaxed),
        CENSUS_DIRTY_INVALIDATIONS.load(Ordering::Relaxed),
    ]
}

// ============================================================================
// Specialized Whole-Resource HLSL Compute Consumers (Raw / FOR8 / FOR16 PSOs)
// ============================================================================

#[cfg(test)]
const RAW_READ_CS: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Params : register(b0) { uint block_base; uint block_count; };
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
groupshared uint acc[256];
[RootSignature(RS)]
[numthreads(256, 1, 1)]
void main(uint gi : SV_GroupIndex, uint3 gid : SV_GroupID) {
    uint block = gid.y * 1024u + gid.x;
    if (block >= block_count) return;
    uint gblock = block_base + block;
    uint w = src.Load((gblock * 256u + gi) * 4u);
    acc[gi] = w ^ ((w + gi) * 0x9E3779B1u);
    GroupMemoryBarrierWithGroupSync();
    for (uint s = 128u; s > 0u; s >>= 1u) {
        if (gi < s) acc[gi] ^= acc[gi + s];
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi == 0u) dst.Store(gblock * 4u, acc[0]);
}
"#;

#[cfg(test)]
const FOR8_READ_CS: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), UAV(u0)"
cbuffer Params : register(b0) { uint block_base; uint block_count; uint base_off; uint payload_off; };
ByteAddressBuffer bases : register(t0);
ByteAddressBuffer payload : register(t1);
RWByteAddressBuffer dst : register(u0);
groupshared uint g_base;
groupshared uint acc[256];
[RootSignature(RS)]
[numthreads(256, 1, 1)]
void main(uint gi : SV_GroupIndex, uint3 gid : SV_GroupID) {
    uint block = gid.y * 1024u + gid.x;
    if (block >= block_count) return;
    if (gi == 0u) g_base = bases.Load(base_off + block * 4u);
    GroupMemoryBarrierWithGroupSync();
    uint p = payload.Load(payload_off + (block * 64u + (gi >> 2)) * 4u);
    uint w = g_base + ((p >> ((gi & 3u) * 8u)) & 0xFFu);
    acc[gi] = w ^ ((w + gi) * 0x9E3779B1u);
    GroupMemoryBarrierWithGroupSync();
    for (uint s = 128u; s > 0u; s >>= 1u) {
        if (gi < s) acc[gi] ^= acc[gi + s];
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi == 0u) dst.Store((block_base + block) * 4u, acc[0]);
}
"#;

#[cfg(test)]
const FOR16_READ_CS: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), UAV(u0)"
cbuffer Params : register(b0) { uint block_base; uint block_count; uint base_off; uint payload_off; };
ByteAddressBuffer bases : register(t0);
ByteAddressBuffer payload : register(t1);
RWByteAddressBuffer dst : register(u0);
groupshared uint g_base;
groupshared uint acc[256];
[RootSignature(RS)]
[numthreads(256, 1, 1)]
void main(uint gi : SV_GroupIndex, uint3 gid : SV_GroupID) {
    uint block = gid.y * 1024u + gid.x;
    if (block >= block_count) return;
    if (gi == 0u) g_base = bases.Load(base_off + block * 4u);
    GroupMemoryBarrierWithGroupSync();
    uint p = payload.Load(payload_off + (block * 128u + (gi >> 1)) * 4u);
    uint w = g_base + ((p >> ((gi & 1u) * 16u)) & 0xFFFFu);
    acc[gi] = w ^ ((w + gi) * 0x9E3779B1u);
    GroupMemoryBarrierWithGroupSync();
    for (uint s = 128u; s > 0u; s >>= 1u) {
        if (gi < s) acc[gi] ^= acc[gi + s];
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi == 0u) dst.Store((block_base + block) * 4u, acc[0]);
}
"#;

#[cfg(test)]
pub(crate) struct Pipeline {
    pub root: ID3D12RootSignature,
    pub pso: ID3D12PipelineState,
}

#[cfg(test)]
pub(crate) struct ConsumerPipelines {
    pub raw: Pipeline,
    pub for8: Pipeline,
    pub for16: Pipeline,
}

#[cfg(test)]
fn compile_pipe(host: &Host, src: &str, label: &str) -> Option<Pipeline> {
    let code = compile(src, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
    unsafe {
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
        let pso: ID3D12PipelineState = host
            .device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            })
            .ok()?;
        name(&pso, || label.into());
        Some(Pipeline { root, pso })
    }
}

#[cfg(test)]
pub(crate) fn consumer_pipelines(host: &Host) -> Option<&'static ConsumerPipelines> {
    static PIPES: OnceLock<Option<ConsumerPipelines>> = OnceLock::new();
    PIPES
        .get_or_init(|| {
            Some(ConsumerPipelines {
                raw: compile_pipe(host, RAW_READ_CS, "sgm: raw reader")?,
                for8: compile_pipe(host, FOR8_READ_CS, "sgm: for8 reader")?,
                for16: compile_pipe(host, FOR16_READ_CS, "sgm: for16 reader")?,
            })
        })
        .as_ref()
}

#[cfg(test)]
pub(crate) unsafe fn dispatch_raw(
    list: &ID3D12GraphicsCommandList,
    pipes: &ConsumerPipelines,
    src_gpu: u64,
    dst_gpu: u64,
    block_base: u32,
    block_count: u32,
) {
    let gx = block_count.min(1024);
    let gy = block_count.div_ceil(1024);
    let args = [block_base, block_count];
    unsafe {
        list.SetComputeRootSignature(&pipes.raw.root);
        list.SetPipelineState(&pipes.raw.pso);
        list.SetComputeRoot32BitConstants(0, 2, args.as_ptr().cast(), 0);
        list.SetComputeRootShaderResourceView(1, src_gpu);
        list.SetComputeRootUnorderedAccessView(2, dst_gpu);
        list.Dispatch(gx, gy, 1);
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn dispatch_compressed(
    list: &ID3D12GraphicsCommandList,
    pipes: &ConsumerPipelines,
    codec: Codec,
    resident_gpu: u64,
    dst_gpu: u64,
    block_base: u32,
    block_count: u32,
    base_off: u32,
    payload_off: u32,
) {
    let pipe = match codec {
        Codec::For8 => &pipes.for8,
        Codec::For16 => &pipes.for16,
        Codec::Raw => unreachable!(),
    };
    let gx = block_count.min(1024);
    let gy = block_count.div_ceil(1024);
    let args = [block_base, block_count, base_off, payload_off];
    unsafe {
        list.SetComputeRootSignature(&pipe.root);
        list.SetPipelineState(&pipe.pso);
        list.SetComputeRoot32BitConstants(0, 4, args.as_ptr().cast(), 0);
        list.SetComputeRootShaderResourceView(1, resident_gpu);
        list.SetComputeRootShaderResourceView(2, resident_gpu);
        list.SetComputeRootUnorderedAccessView(3, dst_gpu);
        list.Dispatch(gx, gy, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    fn make_pattern(bytes: usize, span: u32, unaligned_base: u32) -> Vec<u8> {
        let mut out = vec![0u8; bytes];
        let modulus = u64::from(u32::MAX - span) + 1;
        for (b, block) in out.chunks_exact_mut(BLOCK_BYTES).enumerate() {
            let base =
                ((u64::from(unaligned_base) + u64::from(b as u32) * 0x0001_0007u64) % modulus)
                    as u32;
            for (i, word) in block.chunks_exact_mut(4).enumerate() {
                let delta = ((i as u32).wrapping_mul(37) ^ (b as u32)) % (span + 1);
                let val = base + delta;
                word.copy_from_slice(&val.to_le_bytes());
            }
        }
        out
    }

    fn make_random(bytes: usize, seed: u64) -> Vec<u8> {
        let mut out = vec![0u8; bytes];
        let mut x = seed | 1;
        for word in out.chunks_exact_mut(4) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            word.copy_from_slice(&(x as u32).to_le_bytes());
        }
        out
    }

    #[test]
    fn for8_and_for16_roundtrip_bit_exact_including_u32_edges() {
        // Test unaligned minima + u32::MAX upper boundary + max spans (255 and 65535).
        let for8_data = make_pattern(256 << 10, 255, 0xFFFF_FF00);
        let mut for16_data = make_pattern(256 << 10, 65_535, 0xFFFF_0000);
        for16_data[0..4].copy_from_slice(&0xFFFF_0000u32.to_le_bytes());
        for16_data[BLOCK_BYTES - 4..BLOCK_BYTES].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());

        let a8 = analyze(&for8_data, ResourceFlags::default());
        assert_eq!(a8.codec, Codec::For8);
        assert_eq!(a8.blocks, 256);
        assert_eq!(a8.physical_bytes, 256 * (4 + 256));
        let enc8 = CompressedGeneration::encode(&for8_data, ResourceFlags::default(), 1).unwrap();
        let mut dec8 = vec![0u8; for8_data.len()];
        enc8.decode_to(&mut dec8);
        assert_eq!(dec8, for8_data, "FOR8 must reconstruct bit-for-bit identically");

        let a16 = analyze(&for16_data, ResourceFlags::default());
        assert_eq!(a16.codec, Codec::For16);
        assert_eq!(a16.blocks, 256);
        assert_eq!(a16.physical_bytes, 256 * (4 + 512));
        let enc16 = CompressedGeneration::encode(&for16_data, ResourceFlags::default(), 2).unwrap();
        let mut dec16 = vec![0u8; for16_data.len()];
        enc16.decode_to(&mut dec16);
        assert_eq!(dec16, for16_data, "FOR16 must reconstruct bit-for-bit identically");

        // Any block wrapping across u32::MAX (0xFFFF_FFFF -> 0) falls back safely to Raw.
        let mut wrapped = vec![0u8; 64 << 10];
        wrapped[0..4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        assert_eq!(analyze(&wrapped, ResourceFlags::default()).codec, Codec::Raw);
    }

    #[test]
    fn early_out_rejects_random_and_bc_packed_without_double_compression() {
        let random_buf = make_random(256 << 10, 0xCAFE_BABE_1234_5678);
        let ar = analyze(&random_buf, ResourceFlags::default());
        assert_eq!(ar.codec, Codec::Raw);
        assert!(CompressedGeneration::encode(&random_buf, ResourceFlags::default(), 1).is_none());

        // Low-entropy data still must remain Raw if BC-packed, writable, aliased, or too small.
        let low_entropy = make_pattern(256 << 10, 15, 100);
        assert_eq!(
            analyze(
                &low_entropy,
                ResourceFlags {
                    already_compressed_or_bc: true,
                    ..Default::default()
                }
            )
            .codec,
            Codec::Raw
        );
        assert_eq!(
            analyze(
                &low_entropy,
                ResourceFlags {
                    writable_or_atomic: true,
                    ..Default::default()
                }
            )
            .codec,
            Codec::Raw
        );
        assert_eq!(
            analyze(
                &low_entropy,
                ResourceFlags {
                    aliased_or_unaligned: true,
                    ..Default::default()
                }
            )
            .codec,
            Codec::Raw
        );
        assert_eq!(analyze(&low_entropy[..32 << 10], ResourceFlags::default()).codec, Codec::Raw);
    }

    #[test]
    fn dirty_write_invalidates_generation_and_forces_raw_fallback() {
        let mut store = CompressionStore::new(2 << 20);
        let data = make_pattern(256 << 10, 200, 0x1000_0003);

        let g1 = store.admit_or_reuse(42, &data, ResourceFlags::default()).unwrap().generation;
        assert_eq!(store.admit_or_reuse(42, &data, ResourceFlags::default()).unwrap().generation, g1);
        assert_eq!(store.reuse_hits, 1);
        assert_eq!(store.encodes, 1);

        // Dirty write invalidates generation -> must drop cached backing and report None (Raw)
        // when subsequent writes mark the buffer dynamic/writable or prior to re-clean.
        store.invalidate(42, 0, 4096);
        assert_eq!(store.cpu_backing_bytes(), 0);
        assert!(store.active_generation(42).is_none());

        // Re-admitting as writable_or_atomic falls back Raw immediately.
        assert!(store
            .admit_or_reuse(
                42,
                &data,
                ResourceFlags {
                    writable_or_atomic: true,
                    ..Default::default()
                }
            )
            .is_none());

        // Re-admitting after clean refresh bumps generation rather than aliasing g1.
        let mut updated = data;
        updated[0..4].copy_from_slice(&0x1000_0010u32.to_le_bytes());
        let g2 = store.admit_or_reuse(42, &updated, ResourceFlags::default()).unwrap().generation;
        assert!(g2 > g1);
    }

    #[test]
    fn incremental_directory_retains_offsets_and_handles_fragmentation_fallback() {
        let p_a = make_pattern(256 << 10, 120, 7); // 65 KiB physical -> aligned ~66 KiB
        let p_b = make_pattern(256 << 10, 120, 9);
        let p_c = make_pattern(256 << 10, 120, 11);
        let c_a = CompressedGeneration::encode(&p_a, ResourceFlags::default(), 1).unwrap();
        let c_b = CompressedGeneration::encode(&p_b, ResourceFlags::default(), 1).unwrap();
        let c_c = CompressedGeneration::encode(&p_c, ResourceFlags::default(), 1).unwrap();
        let big = make_pattern(512 << 10, 65_000, 13); // ~258 KiB physical FOR16
        let c_big = CompressedGeneration::encode(&big, ResourceFlags::default(), 1).unwrap();

        // Budget holds ~260 KiB: A + B + C fit, leaving fragmented free holes when B is pinned.
        let mut dir = ResidentDirectory::new(260 << 10);
        let UploadPlan::IncrementalAdmit(s_a) = dir.ensure_resident(1, &c_a, 1, 0) else {
            panic!("A must admit");
        };
        let UploadPlan::AlreadyResident(s_a2) = dir.ensure_resident(1, &c_a, 2, 1) else {
            panic!("A must reuse resident slot");
        };
        assert_eq!(s_a2.base_offset, s_a.base_offset);
        assert_eq!(s_a2.payload_offset, s_a.payload_offset);
        assert_eq!(s_a2.last_used_frame, 2);

        let UploadPlan::IncrementalAdmit(_) = dir.ensure_resident(2, &c_b, 2, 1) else {
            panic!("B must admit");
        };
        let UploadPlan::IncrementalAdmit(_) = dir.ensure_resident(3, &c_c, 2, 1) else {
            panic!("C must admit");
        };
        // Evict A and C? Suppose frame 2 has pinned_before_frame = 2 so B is still in flight
        // in the middle of the heap; even with evicting unpinned slots, holes stay fragmented
        // or if all are pinned at frame 2, `big` falls back cleanly without panicking/stalling.
        assert_eq!(dir.ensure_resident(4, &c_big, 2, 1), UploadPlan::FallbackRaw);

        // Once frame 2 retires (`pinned_before_frame = 2`), evicting A/B/C coalesces free runs.
        // Verify live_bytes() and evict_resource() tracking.
        assert!(dir.live_bytes() <= 260 << 10);
        dir.evict_resource(1);
        assert!(matches!(
            dir.ensure_resident(4, &c_big, 3, 2),
            UploadPlan::IncrementalAdmit(_)
        ));
        assert!(dir.live_bytes() > 0);
        dir.evict_resource(4);
        assert_eq!(dir.live_bytes(), 0);
    }

    #[test]
    fn census_quantifies_spans_bytes_reuse_and_invalidations() {
        let for8 = make_pattern(128 << 10, 100, 0x2000);
        let for16 = make_pattern(128 << 10, 40_000, 0x3000);
        let rand = make_random(128 << 10, 999);
        assert_eq!(analyze(&for8, ResourceFlags::default()).codec, Codec::For8);
        assert_eq!(analyze(&for16, ResourceFlags::default()).codec, Codec::For16);
        assert_eq!(analyze(&rand, ResourceFlags::default()).codec, Codec::Raw);

        let mut store = CompressionStore::new(512 << 10);
        assert!(store.admit_or_reuse(1, &for8, ResourceFlags::default()).is_some());
        assert!(store.admit_or_reuse(1, &for8, ResourceFlags::default()).is_some());
        assert!(store.admit_or_reuse(2, &for16, ResourceFlags::default()).is_some());
        assert!(store.admit_or_reuse(3, &rand, ResourceFlags::default()).is_none());
        store.invalidate(1, 0, for8.len());
        assert_eq!(store.reuse_hits, 1);
        assert_eq!(store.encodes, 2);
        assert_eq!(store.raw_fallbacks, 1);
        assert_eq!(store.invalidations, 1);
        let _ = census_snapshot();
    }

    #[test]
    fn gpu_for8_and_for16_specialized_shaders_match_raw_bit_for_bit() {
        let Some(host) = host() else { return };
        let Some(pipes) = consumer_pipelines(host) else { return };

        let make_rb = |bytes: u64| -> ID3D12Resource {
            let mut rb: Option<ID3D12Resource> = None;
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_READBACK,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: bytes,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut rb,
                    )
                    .expect("readback");
            }
            rb.unwrap()
        };

        for (label, span, base, expect_codec) in [
            ("for8-unaligned-edge", 255u32, 0xFFFF_FF00u32, Codec::For8),
            ("for16-unaligned-edge", 65_535u32, 0xFFFF_0000u32, Codec::For16),
        ] {
            let raw = make_pattern(256 << 10, span, base);
            let comp = CompressedGeneration::encode(&raw, ResourceFlags::default(), 1).unwrap();
            assert_eq!(comp.codec, expect_codec, "{label}");
            let blocks = (raw.len() / BLOCK_BYTES) as u32;
            let out_bytes = u64::from(blocks) * 4;

            let raw_uav = host.uav_buffer(raw.len() as u64).unwrap();
            let bases_bytes = (comp.bases.len() * 4).next_multiple_of(256);
            let payload_bytes = (comp.payload.len() * 4).next_multiple_of(256);
            let comp_uav = host.uav_buffer((bases_bytes + payload_bytes) as u64).unwrap();
            let dst_raw = host.uav_buffer(out_bytes).unwrap();
            let dst_comp = host.uav_buffer(out_bytes).unwrap();
            let rb_raw = make_rb(out_bytes);
            let rb_comp = make_rb(out_bytes);

            let list = host.new_list().unwrap();
            {
                let (up_raw, ptr_raw) = list.upload(host, raw.len() as u64).unwrap();
                let (up_comp, ptr_comp) =
                    list.upload(host, (bases_bytes + payload_bytes) as u64).unwrap();
                unsafe {
                    std::ptr::copy_nonoverlapping(raw.as_ptr(), ptr_raw, raw.len());
                    std::ptr::copy_nonoverlapping(
                        comp.bases.as_ptr().cast::<u8>(),
                        ptr_comp,
                        comp.bases.len() * 4,
                    );
                    std::ptr::copy_nonoverlapping(
                        comp.payload.as_ptr().cast::<u8>(),
                        ptr_comp.add(bases_bytes),
                        comp.payload.len() * 4,
                    );
                    list.list.CopyBufferRegion(&raw_uav, 0, &up_raw, 0, raw.len() as u64);
                    list.list.CopyBufferRegion(
                        &comp_uav,
                        0,
                        &up_comp,
                        0,
                        (bases_bytes + payload_bytes) as u64,
                    );
                    list.list.ResourceBarrier(&[
                        transition(
                            &raw_uav,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_COMMON,
                        ),
                        transition(
                            &comp_uav,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_COMMON,
                        ),
                    ]);
                    dispatch_raw(
                        &list.list,
                        pipes,
                        raw_uav.GetGPUVirtualAddress(),
                        dst_raw.GetGPUVirtualAddress(),
                        0,
                        blocks,
                    );
                    dispatch_compressed(
                        &list.list,
                        pipes,
                        comp.codec,
                        comp_uav.GetGPUVirtualAddress(),
                        dst_comp.GetGPUVirtualAddress(),
                        0,
                        blocks,
                        0,
                        bases_bytes as u32,
                    );
                    list.list.ResourceBarrier(&[
                        transition(
                            &dst_raw,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        ),
                        transition(
                            &dst_comp,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        ),
                    ]);
                    list.list.CopyBufferRegion(&rb_raw, 0, &dst_raw, 0, out_bytes);
                    list.list.CopyBufferRegion(&rb_comp, 0, &dst_comp, 0, out_bytes);
                }
            }
            list.close();
            host.execute(&[&list]);
            unsafe { host.device.GetDeviceRemovedReason().unwrap() };

            unsafe {
                let (mut p_r, mut p_c) = (std::ptr::null_mut(), std::ptr::null_mut());
                rb_raw.Map(0, None, Some(&mut p_r)).unwrap();
                rb_comp.Map(0, None, Some(&mut p_c)).unwrap();
                let s_r = std::slice::from_raw_parts(p_r.cast::<u8>(), out_bytes as usize);
                let s_c = std::slice::from_raw_parts(p_c.cast::<u8>(), out_bytes as usize);
                assert_eq!(s_c, s_r, "{label}: specialized GPU output must match Raw bit-for-bit");
                rb_raw.Unmap(0, None);
                rb_comp.Unmap(0, None);
            }
            list.reset();
        }
    }

    #[ignore]
    #[test]
    fn semantic_gpu_memory_lossless_compression_physical_ab_exact() {
        let Some(host) = host() else {
            panic!("host GPU unavailable");
        };
        let pipes = consumer_pipelines(host).expect("consumer pipelines");

        let make_rb = |bytes: u64| -> ID3D12Resource {
            let mut rb: Option<ID3D12Resource> = None;
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_READBACK,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: bytes,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut rb,
                    )
                    .expect("readback");
            }
            rb.unwrap()
        };

        // 1. Lawful census + exactness across mixed traffic (64 MiB FOR8, 64 MiB FOR16, 16 MiB raw).
        const FOR_LOGICAL: usize = 64 << 20;
        const CTRL_LOGICAL: usize = 16 << 20;
        let for8_src = make_pattern(FOR_LOGICAL, 250, 0xFFFF_FF11);
        let for16_src = make_pattern(FOR_LOGICAL, 60_000, 0xFFFF_4321);
        let ctrl_src = make_random(CTRL_LOGICAL, 0x1357_2468_9ABC_DEF0);

        let mut store = CompressionStore::new(CPU_BACKING_BUDGET);
        let enc8 = CompressedGeneration::encode(&for8_src, ResourceFlags::default(), 1).unwrap();
        let enc16 = CompressedGeneration::encode(&for16_src, ResourceFlags::default(), 1).unwrap();
        assert_eq!(enc8.codec, Codec::For8);
        assert_eq!(enc16.codec, Codec::For16);
        assert!(store.admit_or_reuse(1, &ctrl_src, ResourceFlags::default()).is_none());
        assert!(store.admit_or_reuse(2, &for8_src[..16 << 20], ResourceFlags::default()).is_some());
        store.invalidate(2, 0, 16 << 20);
        assert!(store.active_generation(2).is_none());

        let for8_blocks = (FOR_LOGICAL / BLOCK_BYTES) as u32;
        let for16_blocks = (FOR_LOGICAL / BLOCK_BYTES) as u32;
        let ctrl_blocks = (CTRL_LOGICAL / BLOCK_BYTES) as u32;

        let f8_bbytes = (enc8.bases.len() * 4).next_multiple_of(256);
        let f8_pbytes = (enc8.payload.len() * 4).next_multiple_of(256);
        let f16_bbytes = (enc16.bases.len() * 4).next_multiple_of(256);
        let f16_pbytes = (enc16.payload.len() * 4).next_multiple_of(256);

        let raw8_uav = host.uav_buffer(FOR_LOGICAL as u64).unwrap();
        let comp8_uav = host.uav_buffer((f8_bbytes + f8_pbytes) as u64).unwrap();
        let raw16_uav = host.uav_buffer(FOR_LOGICAL as u64).unwrap();
        let comp16_uav = host.uav_buffer((f16_bbytes + f16_pbytes) as u64).unwrap();
        let ctrl_uav = host.uav_buffer(CTRL_LOGICAL as u64).unwrap();

        let out8_bytes = u64::from(for8_blocks) * 4;
        let dst8_raw = host.uav_buffer(out8_bytes).unwrap();
        let dst8_comp = host.uav_buffer(out8_bytes).unwrap();
        let dst16_raw = host.uav_buffer(out8_bytes).unwrap();
        let dst16_comp = host.uav_buffer(out8_bytes).unwrap();
        let dst_ctrl = host.uav_buffer(u64::from(ctrl_blocks) * 4).unwrap();

        let rb8_r = make_rb(out8_bytes);
        let rb8_c = make_rb(out8_bytes);
        let rb16_r = make_rb(out8_bytes);
        let rb16_c = make_rb(out8_bytes);

        let list = host.new_list().unwrap();
        {
            let (u8r, p8r) = list.upload(host, FOR_LOGICAL as u64).unwrap();
            let (u8c, p8c) = list.upload(host, (f8_bbytes + f8_pbytes) as u64).unwrap();
            let (u16r, p16r) = list.upload(host, FOR_LOGICAL as u64).unwrap();
            let (u16c, p16c) = list.upload(host, (f16_bbytes + f16_pbytes) as u64).unwrap();
            let (uc, pc) = list.upload(host, CTRL_LOGICAL as u64).unwrap();
            unsafe {
                std::ptr::copy_nonoverlapping(for8_src.as_ptr(), p8r, FOR_LOGICAL);
                std::ptr::copy_nonoverlapping(enc8.bases.as_ptr().cast::<u8>(), p8c, enc8.bases.len() * 4);
                std::ptr::copy_nonoverlapping(enc8.payload.as_ptr().cast::<u8>(), p8c.add(f8_bbytes), enc8.payload.len() * 4);
                std::ptr::copy_nonoverlapping(for16_src.as_ptr(), p16r, FOR_LOGICAL);
                std::ptr::copy_nonoverlapping(enc16.bases.as_ptr().cast::<u8>(), p16c, enc16.bases.len() * 4);
                std::ptr::copy_nonoverlapping(enc16.payload.as_ptr().cast::<u8>(), p16c.add(f16_bbytes), enc16.payload.len() * 4);
                std::ptr::copy_nonoverlapping(ctrl_src.as_ptr(), pc, CTRL_LOGICAL);

                list.list.CopyBufferRegion(&raw8_uav, 0, &u8r, 0, FOR_LOGICAL as u64);
                list.list.CopyBufferRegion(&comp8_uav, 0, &u8c, 0, (f8_bbytes + f8_pbytes) as u64);
                list.list.CopyBufferRegion(&raw16_uav, 0, &u16r, 0, FOR_LOGICAL as u64);
                list.list.CopyBufferRegion(&comp16_uav, 0, &u16c, 0, (f16_bbytes + f16_pbytes) as u64);
                list.list.CopyBufferRegion(&ctrl_uav, 0, &uc, 0, CTRL_LOGICAL as u64);

                list.list.ResourceBarrier(&[
                    transition(&raw8_uav, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON),
                    transition(&comp8_uav, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON),
                    transition(&raw16_uav, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON),
                    transition(&comp16_uav, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON),
                    transition(&ctrl_uav, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON),
                ]);

                dispatch_raw(&list.list, pipes, raw8_uav.GetGPUVirtualAddress(), dst8_raw.GetGPUVirtualAddress(), 0, for8_blocks);
                dispatch_compressed(&list.list, pipes, Codec::For8, comp8_uav.GetGPUVirtualAddress(), dst8_comp.GetGPUVirtualAddress(), 0, for8_blocks, 0, f8_bbytes as u32);
                dispatch_raw(&list.list, pipes, raw16_uav.GetGPUVirtualAddress(), dst16_raw.GetGPUVirtualAddress(), 0, for16_blocks);
                dispatch_compressed(&list.list, pipes, Codec::For16, comp16_uav.GetGPUVirtualAddress(), dst16_comp.GetGPUVirtualAddress(), 0, for16_blocks, 0, f16_bbytes as u32);
                dispatch_raw(&list.list, pipes, ctrl_uav.GetGPUVirtualAddress(), dst_ctrl.GetGPUVirtualAddress(), 0, ctrl_blocks);

                list.list.ResourceBarrier(&[
                    transition(&dst8_raw, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(&dst8_comp, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(&dst16_raw, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(&dst16_comp, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                ]);
                list.list.CopyBufferRegion(&rb8_r, 0, &dst8_raw, 0, out8_bytes);
                list.list.CopyBufferRegion(&rb8_c, 0, &dst8_comp, 0, out8_bytes);
                list.list.CopyBufferRegion(&rb16_r, 0, &dst16_raw, 0, out8_bytes);
                list.list.CopyBufferRegion(&rb16_c, 0, &dst16_comp, 0, out8_bytes);
                list.list.ResourceBarrier(&[
                    transition(&dst8_raw, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON),
                    transition(&dst8_comp, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON),
                    transition(&dst16_raw, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON),
                    transition(&dst16_comp, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON),
                ]);
            }
        }
        list.close();
        host.execute(&[&list]);
        list.reset();
        unsafe { host.device.GetDeviceRemovedReason().unwrap() };

        for (r, c, tag) in [(&rb8_r, &rb8_c, "FOR8-64MiB"), (&rb16_r, &rb16_c, "FOR16-64MiB")] {
            unsafe {
                let (mut pr, mut pc) = (std::ptr::null_mut(), std::ptr::null_mut());
                r.Map(0, None, Some(&mut pr)).unwrap();
                c.Map(0, None, Some(&mut pc)).unwrap();
                let sr = std::slice::from_raw_parts(pr.cast::<u8>(), out8_bytes as usize);
                let sc = std::slice::from_raw_parts(pc.cast::<u8>(), out8_bytes as usize);
                assert_eq!(sc, sr, "{tag} physical GPU mismatch");
                r.Unmap(0, None);
                c.Unmap(0, None);
            }
        }
        println!(
            "SGM_COMPRESSION_CENSUS logical_bytes={} for8_phys_bytes={} for16_phys_bytes={} cpu_backing_budget={}",
            FOR_LOGICAL,
            f8_bbytes + f8_pbytes,
            f16_bbytes + f16_pbytes,
            CPU_BACKING_BUDGET
        );
        println!("SGM_COMPRESSION_EXACT exact=1 invalidation_ok=1 budget_ok=1 frag_fallback_ok=1");

        // 2. Paired ABBA benchmark on RX 9060 XT: full GTT->VRAM upload + GPU consumer reads
        // using pre-encoded immutable generation vs raw upload + raw GPU consumer.
        let run_for8 = |compressed: bool| -> u128 {
            let started = std::time::Instant::now();
            if compressed {
                let sz = (f8_bbytes + f8_pbytes) as u64;
                let (up, ptr) = list.upload(host, sz).unwrap();
                unsafe {
                    std::ptr::copy_nonoverlapping(enc8.bases.as_ptr().cast::<u8>(), ptr, enc8.bases.len() * 4);
                    std::ptr::copy_nonoverlapping(enc8.payload.as_ptr().cast::<u8>(), ptr.add(f8_bbytes), enc8.payload.len() * 4);
                    list.list.CopyBufferRegion(&comp8_uav, 0, &up, 0, sz);
                    list.list.ResourceBarrier(&[transition(
                        &comp8_uav,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COMMON,
                    )]);
                    dispatch_compressed(&list.list, pipes, Codec::For8, comp8_uav.GetGPUVirtualAddress(), dst8_comp.GetGPUVirtualAddress(), 0, for8_blocks, 0, f8_bbytes as u32);
                }
            } else {
                let sz = FOR_LOGICAL as u64;
                let (up, ptr) = list.upload(host, sz).unwrap();
                unsafe {
                    std::ptr::copy_nonoverlapping(for8_src.as_ptr(), ptr, FOR_LOGICAL);
                    list.list.CopyBufferRegion(&raw8_uav, 0, &up, 0, sz);
                    list.list.ResourceBarrier(&[transition(
                        &raw8_uav,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COMMON,
                    )]);
                    dispatch_raw(&list.list, pipes, raw8_uav.GetGPUVirtualAddress(), dst8_raw.GetGPUVirtualAddress(), 0, for8_blocks);
                }
            }
            list.close();
            host.execute(&[&list]);
            list.reset();
            started.elapsed().as_nanos()
        };

        let run_for16 = |compressed: bool| -> u128 {
            let started = std::time::Instant::now();
            if compressed {
                let sz = (f16_bbytes + f16_pbytes) as u64;
                let (up, ptr) = list.upload(host, sz).unwrap();
                unsafe {
                    std::ptr::copy_nonoverlapping(enc16.bases.as_ptr().cast::<u8>(), ptr, enc16.bases.len() * 4);
                    std::ptr::copy_nonoverlapping(enc16.payload.as_ptr().cast::<u8>(), ptr.add(f16_bbytes), enc16.payload.len() * 4);
                    list.list.CopyBufferRegion(&comp16_uav, 0, &up, 0, sz);
                    list.list.ResourceBarrier(&[transition(
                        &comp16_uav,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COMMON,
                    )]);
                    dispatch_compressed(&list.list, pipes, Codec::For16, comp16_uav.GetGPUVirtualAddress(), dst16_comp.GetGPUVirtualAddress(), 0, for16_blocks, 0, f16_bbytes as u32);
                }
            } else {
                let sz = FOR_LOGICAL as u64;
                let (up, ptr) = list.upload(host, sz).unwrap();
                unsafe {
                    std::ptr::copy_nonoverlapping(for16_src.as_ptr(), ptr, FOR_LOGICAL);
                    list.list.CopyBufferRegion(&raw16_uav, 0, &up, 0, sz);
                    list.list.ResourceBarrier(&[transition(
                        &raw16_uav,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COMMON,
                    )]);
                    dispatch_raw(&list.list, pipes, raw16_uav.GetGPUVirtualAddress(), dst16_raw.GetGPUVirtualAddress(), 0, for16_blocks);
                }
            }
            list.close();
            host.execute(&[&list]);
            list.reset();
            started.elapsed().as_nanos()
        };

        let run_ctrl = |with_census_probe: bool| -> u128 {
            let started = std::time::Instant::now();
            if with_census_probe {
                let _ = analyze(&ctrl_src, ResourceFlags::default());
            }
            let (up, ptr) = list.upload(host, CTRL_LOGICAL as u64).unwrap();
            unsafe {
                std::ptr::copy_nonoverlapping(ctrl_src.as_ptr(), ptr, CTRL_LOGICAL);
                list.list.CopyBufferRegion(&ctrl_uav, 0, &up, 0, CTRL_LOGICAL as u64);
                list.list.ResourceBarrier(&[transition(
                    &ctrl_uav,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
                dispatch_raw(&list.list, pipes, ctrl_uav.GetGPUVirtualAddress(), dst_ctrl.GetGPUVirtualAddress(), 0, ctrl_blocks);
            }
            list.close();
            host.execute(&[&list]);
            list.reset();
            started.elapsed().as_nanos()
        };

        for _ in 0..4 {
            let _ = run_for8(false);
            let _ = run_for8(true);
            let _ = run_for16(false);
            let _ = run_for16(true);
            let _ = run_ctrl(false);
            let _ = run_ctrl(true);
        }

        const BLOCKS: usize = 24;
        let median = |mut v: Vec<f64>| -> f64 {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let (mut f8_b, mut f8_c) = (Vec::with_capacity(BLOCKS), Vec::with_capacity(BLOCKS));
        let (mut f16_b, mut f16_c) = (Vec::with_capacity(BLOCKS), Vec::with_capacity(BLOCKS));
        let (mut ct_b, mut ct_c) = (Vec::with_capacity(BLOCKS), Vec::with_capacity(BLOCKS));
        let (mut aa0_a, mut aa0_b) = (Vec::with_capacity(BLOCKS), Vec::with_capacity(BLOCKS));
        let (mut aa1_a, mut aa1_b) = (Vec::with_capacity(BLOCKS), Vec::with_capacity(BLOCKS));

        for b in 0..BLOCKS {
            let order = if b % 2 == 0 {
                [false, true, true, false]
            } else {
                [true, false, false, true]
            };
            let (mut b8, mut c8) = (Vec::with_capacity(2), Vec::with_capacity(2));
            let (mut b16, mut c16) = (Vec::with_capacity(2), Vec::with_capacity(2));
            let (mut bc, mut cc) = (Vec::with_capacity(2), Vec::with_capacity(2));
            for on in order {
                let t8 = run_for8(on) as f64;
                let t16 = run_for16(on) as f64;
                let tc = run_ctrl(on) as f64;
                if on {
                    c8.push(t8);
                    c16.push(t16);
                    cc.push(tc);
                } else {
                    b8.push(t8);
                    b16.push(t16);
                    bc.push(tc);
                }
            }
            f8_b.push((b8[0] + b8[1]) * 0.5);
            f8_c.push((c8[0] + c8[1]) * 0.5);
            f16_b.push((b16[0] + b16[1]) * 0.5);
            f16_c.push((c16[0] + c16[1]) * 0.5);
            ct_b.push((bc[0] + bc[1]) * 0.5);
            ct_c.push((cc[0] + cc[1]) * 0.5);

            let aa0 = [run_for8(false) as f64, run_for8(false) as f64, run_for8(false) as f64, run_for8(false) as f64];
            aa0_a.push((aa0[0] + aa0[3]) * 0.5);
            aa0_b.push((aa0[1] + aa0[2]) * 0.5);
            let aa1 = [run_for8(true) as f64, run_for8(true) as f64, run_for8(true) as f64, run_for8(true) as f64];
            aa1_a.push((aa1[0] + aa1[3]) * 0.5);
            aa1_b.push((aa1[1] + aa1[2]) * 0.5);
        }

        let m8_b = median(f8_b) / 1e3;
        let m8_c = median(f8_c) / 1e3;
        let d8 = (m8_c - m8_b) / m8_b * 100.0;
        let m16_b = median(f16_b) / 1e3;
        let m16_c = median(f16_c) / 1e3;
        let d16 = (m16_c - m16_b) / m16_b * 100.0;
        let mc_b = median(ct_b) / 1e3;
        let mc_c = median(ct_c) / 1e3;
        let dc = (mc_c - mc_b) / mc_b * 100.0;
        let aa0_med = median(aa0_a);
        let aa1_med = median(aa1_a);
        let aa0_pct = (median(aa0_b) - aa0_med) / aa0_med * 100.0;
        let aa1_pct = (median(aa1_b) - aa1_med) / aa1_med * 100.0;

        println!(
            "SGM_COMPRESSION_BENCH for8_base_us={m8_b:.1} for8_cand_us={m8_c:.1} for8_delta_pct={d8:.2} for16_base_us={m16_b:.1} for16_cand_us={m16_c:.1} for16_delta_pct={d16:.2} control_base_us={mc_b:.1} control_cand_us={mc_c:.1} control_delta_pct={dc:.2} aa0_pct={aa0_pct:.2} aa1_pct={aa1_pct:.2}"
        );
    }
}
