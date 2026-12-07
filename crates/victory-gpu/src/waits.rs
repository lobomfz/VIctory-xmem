use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(windows)]
use windows::Win32::Graphics::Direct3D12::*;

pub(crate) const COMPUTE: u8 = 1;
pub(crate) const DRAWS: u8 = 2;
pub(crate) const SHADERS: u8 = COMPUTE | DRAWS;
const UNNAMED: u8 = 4;

const GLOBAL: u32 = 0;
const TEXTURE: u32 = 1;
const BUFFER: u32 = 2;
const MOST: u32 = 4096;

// D3D12_BARRIER_SYNC raw bit values (matches DirectX 12 Enhanced Barriers spec).
pub(crate) const SYNC_NONE: u32 = 0x0;
pub(crate) const SYNC_ALL: u32 = 0x1;
pub(crate) const SYNC_DRAW: u32 = 0x2;
pub(crate) const SYNC_INDEX_INPUT: u32 = 0x4;
pub(crate) const SYNC_VERTEX_SHADING: u32 = 0x8;
pub(crate) const SYNC_PIXEL_SHADING: u32 = 0x10;
pub(crate) const SYNC_DEPTH_STENCIL: u32 = 0x20;
pub(crate) const SYNC_RENDER_TARGET: u32 = 0x40;
pub(crate) const SYNC_COMPUTE_SHADING: u32 = 0x80;
pub(crate) const SYNC_COPY: u32 = 0x200;
pub(crate) const SYNC_EXECUTE_INDIRECT: u32 = 0x800;
pub(crate) const SYNC_ALL_SHADING: u32 = 0x1000;
pub(crate) const SYNC_NON_PIXEL_SHADING: u32 = 0x2000;
pub(crate) const SYNC_CLEAR_UAV: u32 = 0x8000;

// D3D12_BARRIER_ACCESS raw bit values.
pub(crate) const ACCESS_COMMON: u32 = 0x0;
pub(crate) const ACCESS_VERTEX_BUFFER: u32 = 0x1;
pub(crate) const ACCESS_CONSTANT_BUFFER: u32 = 0x2;
pub(crate) const ACCESS_INDEX_BUFFER: u32 = 0x4;
pub(crate) const ACCESS_RENDER_TARGET: u32 = 0x8;
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
pub(crate) const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
pub(crate) const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = 0x80;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const ACCESS_COPY_DEST: u32 = 0x400;
pub(crate) const ACCESS_COPY_SOURCE: u32 = 0x800;
pub(crate) const ACCESS_RESOLVE_SOURCE: u32 = 0x2000;
pub(crate) const ACCESS_RTAS_READ: u32 = 0x4000;
pub(crate) const ACCESS_SHADING_RATE_SOURCE: u32 = 0x1_0000;
pub(crate) const ACCESS_NO_ACCESS: u32 = 0x8000_0000;

const READS: u32 = ACCESS_VERTEX_BUFFER
    | ACCESS_CONSTANT_BUFFER
    | ACCESS_INDEX_BUFFER
    | ACCESS_DEPTH_STENCIL_READ
    | ACCESS_SHADER_RESOURCE
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_SOURCE
    | ACCESS_RESOLVE_SOURCE
    | ACCESS_RTAS_READ
    | ACCESS_SHADING_RATE_SOURCE;

// Rich stage bitmask (7 bits per field inside Asked(u64)).
const S_COMPUTE: u8 = 1 << 0;
const S_VERTEX: u8 = 1 << 1;
const S_PIXEL: u8 = 1 << 2;
const S_DRAW_FIXED: u8 = 1 << 3;
const S_INDIRECT: u8 = 1 << 4;
const S_COPY: u8 = 1 << 5;
const S_ALL: u8 = 1 << 6;
const S_MASK: u64 = 0x7f;

// Rich memory AccessBefore bitmask (4 bits).
const MB_UAV: u8 = 1 << 0;
const MB_COPY_DEST: u8 = 1 << 1;
const MB_RT_DS: u8 = 1 << 2;
const MB_COMMON: u8 = 1 << 3;
const MB_MASK: u64 = 0xf;

// Rich memory AccessAfter bitmask (9 bits).
const MA_SRV: u16 = 1 << 0;
const MA_CBV: u16 = 1 << 1;
const MA_VB: u16 = 1 << 2;
const MA_IB: u16 = 1 << 3;
const MA_INDIRECT: u16 = 1 << 4;
const MA_UAV: u16 = 1 << 5;
const MA_COPY_SRC: u16 = 1 << 6;
const MA_COPY_DST: u16 = 1 << 7;
const MA_COMMON: u16 = 1 << 8;
const MA_MASK: u64 = 0x1ff;

// Bit positions inside Asked(u64):
//   bits  0..3 : legacy (COMPUTE | DRAWS | UNNAMED)
//   bit   3    : had_unnamed (legacy would fall back to wildcard UAV(NULL))
//   bits  4..11: mem_before (7 bits)
//   bits 11..18: mem_after (7 bits)
//   bits 18..25: war_before (7 bits)
//   bits 25..32: war_after (7 bits)
//   bits 32..36: mem_access_before (4 bits)
//   bits 36..45: mem_access_after (9 bits)
//   bit  45    : mem_before_umbrella (title used ALL_SHADING / NON_PIXEL_SHADING)
//   bit  46    : war_before_umbrella (title used ALL_SHADING / NON_PIXEL_SHADING)
const BIT_HAD_UNNAMED: u64 = 1 << 3;
const SHIFT_MEM_BEFORE: u32 = 4;
const SHIFT_MEM_AFTER: u32 = 11;
const SHIFT_WAR_BEFORE: u32 = 18;
const SHIFT_WAR_AFTER: u32 = 25;
const SHIFT_MEM_ACC_BEFORE: u32 = 32;
const SHIFT_MEM_ACC_AFTER: u32 = 36;
const BIT_MEM_UMBRELLA: u64 = 1 << 45;
const BIT_WAR_UMBRELLA: u64 = 1 << 46;

// Per-list dirty producer stage bits (4 bits per consumer slot in DirtyTracker).
pub(crate) const DIRTY_COMPUTE: u8 = 1 << 0;
pub(crate) const DIRTY_DRAWS: u8 = 1 << 1;
pub(crate) const DIRTY_INDIRECT: u8 = 1 << 2;
pub(crate) const DIRTY_COPY: u8 = 1 << 3;
pub(crate) const DIRTY_WRITERS: u8 = DIRTY_COMPUTE | DIRTY_DRAWS | DIRTY_COPY;
pub(crate) const DIRTY_READERS: u8 = DIRTY_COMPUTE | DIRTY_DRAWS | DIRTY_INDIRECT | DIRTY_COPY;

/// Runtime sub-flags for C6a barrier optimization (`VICTORY_BARRIER_OPT=1` and
/// `VICTORY_BARRIER_OPT_MASK=war,narrow,dirty,join`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct OptFlags {
    pub(crate) war: bool,
    pub(crate) narrow: bool,
    pub(crate) dirty: bool,
    pub(crate) join: bool,
    /// Narrow/elide the full-GPU `place_copy`/`place_source` barriers (C6a.5).
    pub(crate) place: bool,
}

impl OptFlags {
    pub(crate) const NONE: Self = Self {
        war: false,
        narrow: false,
        dirty: false,
        join: false,
        place: false,
    };

    pub(crate) const ALL: Self = Self {
        war: true,
        narrow: true,
        dirty: true,
        join: true,
        place: true,
    };

    pub(crate) fn any(self) -> bool {
        self.war || self.narrow || self.dirty || self.join || self.place
    }

    pub(crate) fn parse_mask(raw: &str) -> Self {
        let mut flags = Self::NONE;
        for part in raw.split(',') {
            match part.trim().to_ascii_lowercase().as_str() {
                "war" => flags.war = true,
                "narrow" => flags.narrow = true,
                "dirty" => flags.dirty = true,
                "join" => flags.join = true,
                "place" => flags.place = true,
                "all" => return Self::ALL,
                "none" | "" => {}
                other => {
                    tracing::warn!(flag = other, "unknown VICTORY_BARRIER_OPT_MASK flag ignored");
                }
            }
        }
        flags
    }

    pub(crate) fn format(self) -> String {
        if !self.any() {
            return "off".into();
        }
        let mut parts = Vec::with_capacity(5);
        if self.war {
            parts.push("war");
        }
        if self.narrow {
            parts.push("narrow");
        }
        if self.dirty {
            parts.push("dirty");
        }
        if self.join {
            parts.push("join");
        }
        if self.place {
            parts.push("place");
        }
        parts.join(",")
    }
}

pub(crate) fn opt_flags() -> OptFlags {
    static FLAGS: OnceLock<OptFlags> = OnceLock::new();
    *FLAGS.get_or_init(|| {
        let enabled = std::env::var("VICTORY_BARRIER_OPT")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "on"));
        if !enabled {
            return OptFlags::NONE;
        }
        match std::env::var("VICTORY_BARRIER_OPT_MASK") {
            Ok(mask) if !mask.trim().is_empty() => OptFlags::parse_mask(&mask),
            _ => OptFlags::ALL,
        }
    })
}

pub(crate) fn dirty_enabled() -> bool {
    opt_flags().dirty
}

pub(crate) fn join_enabled() -> bool {
    opt_flags().join
}

pub(crate) fn stats_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_BARRIER_STATS")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "on"))
    })
}

#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    barriers: *const u8,
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Scope {
    pub(crate) sync_before: u32,
    pub(crate) sync_after: u32,
    pub(crate) access_before: u32,
    pub(crate) access_after: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Asked(u64);

impl Asked {
    pub(crate) const ALL: Asked = Asked(
        (SHADERS | UNNAMED) as u64
            | BIT_HAD_UNNAMED
            | ((S_ALL as u64) << SHIFT_MEM_BEFORE)
            | ((S_ALL as u64) << SHIFT_MEM_AFTER)
            | ((MB_COMMON as u64) << SHIFT_MEM_ACC_BEFORE)
            | ((MA_COMMON as u64) << SHIFT_MEM_ACC_AFTER),
    );

    pub(crate) unsafe fn of(count: u32, groups: *const u8) -> Asked {
        if groups.is_null() || count > MOST {
            return Asked::ALL;
        }
        let mut asked = 0u64;
        for g in 0..count as usize {
            let group = unsafe { groups.cast::<Group>().add(g).read_unaligned() };
            let stride = match group.kind {
                GLOBAL => 16,
                TEXTURE => 64,
                BUFFER => 40,
                _ => return Asked::ALL,
            };
            if group.count > MOST || (group.count > 0 && group.barriers.is_null()) {
                return Asked::ALL;
            }
            for b in 0..group.count as usize {
                let scope = unsafe {
                    group
                        .barriers
                        .add(b * stride)
                        .cast::<Scope>()
                        .read_unaligned()
                };
                #[cfg(all(windows, feature = "diagnostics"))]
                seen(group.kind, scope);
                asked |= encode_scope(group.kind, scope);
            }
        }
        Asked(asked)
    }

    #[cfg(test)]
    pub(crate) fn from_scopes(scopes: &[(u32, Scope)]) -> Asked {
        let mut word = 0u64;
        for &(kind, scope) in scopes {
            word |= encode_scope(kind, scope);
        }
        Asked(word)
    }

    pub(crate) fn word(self) -> u64 {
        self.0
    }

    pub(crate) fn from_word(word: u64) -> Asked {
        Asked(word)
    }

    pub(crate) fn stages(self) -> u8 {
        (self.0 as u8) & SHADERS
    }

    pub(crate) fn named(self) -> bool {
        (self.0 as u8) & UNNAMED == 0
    }

    pub(crate) fn had_unnamed(self) -> bool {
        self.0 & BIT_HAD_UNNAMED != 0
    }

    fn mem_before(self) -> u8 {
        ((self.0 >> SHIFT_MEM_BEFORE) & S_MASK) as u8
    }

    fn mem_after(self) -> u8 {
        ((self.0 >> SHIFT_MEM_AFTER) & S_MASK) as u8
    }

    fn war_before(self) -> u8 {
        ((self.0 >> SHIFT_WAR_BEFORE) & S_MASK) as u8
    }

    fn war_after(self) -> u8 {
        ((self.0 >> SHIFT_WAR_AFTER) & S_MASK) as u8
    }

    fn mem_access_before(self) -> u8 {
        ((self.0 >> SHIFT_MEM_ACC_BEFORE) & MB_MASK) as u8
    }

    fn mem_access_after(self) -> u16 {
        ((self.0 >> SHIFT_MEM_ACC_AFTER) & MA_MASK) as u16
    }

    pub(crate) fn is_noop(self) -> bool {
        self.mem_before() == 0 && self.war_before() == 0
    }

    /// Shader stages to pass to `draw::State::synced` so indirect-argument
    /// clamping batches stay conservatively invalidated.
    pub(crate) fn batch_sync_stages(self) -> u8 {
        if !self.named() {
            return SHADERS;
        }
        self.stages()
    }
}

fn is_pure_read(access: u32) -> bool {
    access != 0 && (access & !READS) == 0
}

fn decode_sync(sync: u32) -> (u8, bool) {
    if sync == SYNC_NONE {
        return (0, false);
    }
    const KNOWN: u32 = SYNC_DRAW
        | SYNC_INDEX_INPUT
        | SYNC_VERTEX_SHADING
        | SYNC_PIXEL_SHADING
        | SYNC_DEPTH_STENCIL
        | SYNC_RENDER_TARGET
        | SYNC_COMPUTE_SHADING
        | SYNC_COPY
        | SYNC_EXECUTE_INDIRECT
        | SYNC_ALL_SHADING
        | SYNC_NON_PIXEL_SHADING
        | SYNC_CLEAR_UAV;
    let mut stages = 0u8;
    let umbrella = sync & (SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING) != 0;
    if sync & !KNOWN != 0 {
        return (S_ALL, umbrella);
    }
    if sync & (SYNC_COMPUTE_SHADING | SYNC_CLEAR_UAV) != 0 {
        stages |= S_COMPUTE;
    }
    if sync & SYNC_VERTEX_SHADING != 0 {
        stages |= S_VERTEX;
    }
    if sync & SYNC_PIXEL_SHADING != 0 {
        stages |= S_PIXEL;
    }
    if sync & (SYNC_DRAW | SYNC_INDEX_INPUT | SYNC_DEPTH_STENCIL | SYNC_RENDER_TARGET) != 0 {
        stages |= S_DRAW_FIXED;
    }
    if sync & SYNC_EXECUTE_INDIRECT != 0 {
        stages |= S_INDIRECT;
    }
    if sync & SYNC_COPY != 0 {
        stages |= S_COPY;
    }
    if sync & SYNC_ALL_SHADING != 0 {
        stages |= S_COMPUTE | S_VERTEX | S_PIXEL;
    }
    if sync & SYNC_NON_PIXEL_SHADING != 0 {
        stages |= S_COMPUTE | S_VERTEX;
    }
    (stages, umbrella)
}

fn decode_access_before(access: u32) -> u8 {
    if access == ACCESS_COMMON {
        return MB_COMMON;
    }
    // Only write bits require writeback on AccessBefore.
    let writes = access & !READS;
    if writes == 0 {
        return MB_COMMON;
    }
    const KNOWN_WRITES: u32 = ACCESS_UNORDERED_ACCESS
        | ACCESS_COPY_DEST
        | ACCESS_RENDER_TARGET
        | ACCESS_DEPTH_STENCIL_WRITE;
    if writes & !KNOWN_WRITES != 0 {
        return MB_COMMON;
    }
    let mut bits = 0u8;
    if writes & ACCESS_UNORDERED_ACCESS != 0 {
        bits |= MB_UAV;
    }
    if writes & ACCESS_COPY_DEST != 0 {
        bits |= MB_COPY_DEST;
    }
    if writes & (ACCESS_RENDER_TARGET | ACCESS_DEPTH_STENCIL_WRITE) != 0 {
        bits |= MB_RT_DS;
    }
    bits
}

fn decode_access_after(access: u32) -> u16 {
    if access == ACCESS_NO_ACCESS {
        return 0;
    }
    if access == ACCESS_COMMON {
        return MA_COMMON;
    }
    const KNOWN_AFTER: u32 = ACCESS_SHADER_RESOURCE
        | ACCESS_CONSTANT_BUFFER
        | ACCESS_VERTEX_BUFFER
        | ACCESS_INDEX_BUFFER
        | ACCESS_INDIRECT_ARGUMENT
        | ACCESS_UNORDERED_ACCESS
        | ACCESS_COPY_SOURCE
        | ACCESS_COPY_DEST;
    if access & !KNOWN_AFTER != 0 {
        return MA_COMMON;
    }
    let mut bits = 0u16;
    if access & ACCESS_SHADER_RESOURCE != 0 {
        bits |= MA_SRV;
    }
    if access & ACCESS_CONSTANT_BUFFER != 0 {
        bits |= MA_CBV;
    }
    if access & ACCESS_VERTEX_BUFFER != 0 {
        bits |= MA_VB;
    }
    if access & ACCESS_INDEX_BUFFER != 0 {
        bits |= MA_IB;
    }
    if access & ACCESS_INDIRECT_ARGUMENT != 0 {
        bits |= MA_INDIRECT;
    }
    if access & ACCESS_UNORDERED_ACCESS != 0 {
        bits |= MA_UAV;
    }
    if access & ACCESS_COPY_SOURCE != 0 {
        bits |= MA_COPY_SRC;
    }
    if access & ACCESS_COPY_DEST != 0 {
        bits |= MA_COPY_DST;
    }
    bits
}

fn waited(kind: u32, scope: Scope) -> u8 {
    const DRAWING: u32 = SYNC_DRAW
        | SYNC_INDEX_INPUT
        | SYNC_VERTEX_SHADING
        | SYNC_PIXEL_SHADING
        | SYNC_DEPTH_STENCIL
        | SYNC_RENDER_TARGET;
    const COMPUTING: u32 = SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT;
    const SHADING: u32 = SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING;
    if scope.sync_before == SYNC_NONE || scope.access_before == ACCESS_NO_ACCESS {
        return 0;
    }
    if is_pure_read(scope.access_before)
        && (is_pure_read(scope.access_after) || scope.access_after == ACCESS_NO_ACCESS)
    {
        return 0;
    }
    if kind == TEXTURE {
        let unordered = |access: u32| {
            access == ACCESS_COMMON
                || (access != ACCESS_NO_ACCESS && access & ACCESS_UNORDERED_ACCESS != 0)
        };
        if !unordered(scope.access_before) && !unordered(scope.access_after) {
            return 0;
        }
    }
    if scope.sync_before & !(DRAWING | COMPUTING | SHADING) != 0 {
        return SHADERS | UNNAMED;
    }
    let mut stages = 0;
    if scope.sync_before & (COMPUTING | SHADING) != 0 {
        stages |= COMPUTE;
    }
    if scope.sync_before & (DRAWING | SHADING) != 0 {
        stages |= DRAWS;
    }
    stages
}

fn encode_scope(kind: u32, scope: Scope) -> u64 {
    let legacy = waited(kind, scope);
    if legacy == 0 {
        return 0;
    }
    let mut word = u64::from(legacy);
    if legacy & UNNAMED != 0 {
        word |= BIT_HAD_UNNAMED;
    }
    let (before_stages, before_umbrella) = decode_sync(scope.sync_before);
    let (after_stages, _) = decode_sync(scope.sync_after);

    if is_pure_read(scope.access_before) {
        // Pure WAR (READ -> WRITE / COMMON): only needs an execution barrier.
        // Note: RAR and READ -> NO_ACCESS were already filtered out by `waited`.
        if after_stages != 0 {
            word |= u64::from(before_stages) << SHIFT_WAR_BEFORE;
            word |= u64::from(after_stages) << SHIFT_WAR_AFTER;
            if before_umbrella {
                word |= BIT_WAR_UMBRELLA;
            }
        }
    } else {
        // RAW / WAW / COMMON: requires memory writeback + consumer invalidation.
        let mb = decode_access_before(scope.access_before);
        let ma = decode_access_after(scope.access_after);
        word |= u64::from(before_stages) << SHIFT_MEM_BEFORE;
        word |= u64::from(after_stages) << SHIFT_MEM_AFTER;
        word |= u64::from(mb) << SHIFT_MEM_ACC_BEFORE;
        word |= u64::from(ma) << SHIFT_MEM_ACC_AFTER;
        if before_umbrella {
            word |= BIT_MEM_UMBRELLA;
        }
    }
    word
}

/// Lock-free per-`HostList` dependency tracker.
///
/// Packs 10 4-bit producer masks (40 bits total) into one `AtomicU64`:
/// - Slots 0..6: unsynced producer WRITES for each consumer access class
///   (`COMPUTE_SRV`, `COMPUTE_UAV`, `DRAWS_SRV`, `DRAWS_UAV`, `INDIRECT`, `COPY`)
/// - Slots 6..10: unsynced producer READS for each consumer execution stage
///   (`COMPUTE`, `DRAWS`, `INDIRECT`, `COPY`)
///
/// Cross-list safety invariant: initialized to `INIT` (all writers and all
/// readers dirty) on every new or reset `HostList`, so the first barrier in a
/// list NEVER narrows away dependencies from earlier lists in the same
/// submission.
pub(crate) struct DirtyTracker(AtomicU64);

const SLOT_W_COMPUTE_SRV: u32 = 0;
const SLOT_W_COMPUTE_UAV: u32 = 4;
const SLOT_W_DRAWS_SRV: u32 = 8;
const SLOT_W_DRAWS_UAV: u32 = 12;
const SLOT_W_INDIRECT: u32 = 16;
const SLOT_W_COPY: u32 = 20;
const SLOT_R_COMPUTE: u32 = 24;

impl DirtyTracker {
    const INIT: u64 = (DIRTY_WRITERS as u64) * 0x0011_1111u64
        | (((DIRTY_READERS as u64) * 0x1111u64) << 24);

    pub(crate) fn new() -> Self {
        Self(AtomicU64::new(Self::INIT))
    }

    pub(crate) fn reset(&self) {
        self.0.store(Self::INIT, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn mark(&self, write_stages: u8, read_stages: u8) {
        let w = u64::from(write_stages & 0xf) * 0x0011_1111u64;
        let r = (u64::from(read_stages & 0xf) * 0x1111u64) << 24;
        if w | r != 0 {
            self.0.fetch_or(w | r, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub(crate) fn raw(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn slot(state: u64, shift: u32) -> u8 {
        ((state >> shift) & 0xf) as u8
    }

    fn write_consumer_slots(after_stages: u8, after_access: u16) -> u8 {
        // Bitmask of slots 0..6 covered by (after_stages, after_access).
        if after_stages == 0 || after_access == 0 {
            return 0;
        }
        if after_stages & S_ALL != 0 {
            return 0x3f;
        }
        let mut slots = 0u8;
        let full_uav = after_access & (MA_UAV | MA_COMMON) != 0;
        if after_stages & S_COMPUTE != 0 {
            if full_uav {
                slots |= (1 << 0) | (1 << 1);
            } else if after_access & (MA_SRV | MA_CBV) != 0 {
                slots |= 1 << 0;
            }
        }
        if after_stages & (S_VERTEX | S_PIXEL | S_DRAW_FIXED) != 0 {
            if full_uav {
                slots |= (1 << 2) | (1 << 3);
            } else if after_access & (MA_SRV | MA_CBV | MA_VB | MA_IB) != 0 {
                slots |= 1 << 2;
            }
        }
        if after_stages & S_INDIRECT != 0 && after_access & (MA_INDIRECT | MA_COMMON) != 0 {
            slots |= 1 << 4;
        }
        if after_stages & S_COPY != 0 && after_access & (MA_COPY_SRC | MA_COPY_DST | MA_COMMON) != 0
        {
            slots |= 1 << 5;
        }
        slots
    }

    fn read_consumer_slots(after_stages: u8) -> u8 {
        // Bitmask of slots 0..4 (for R_COMPUTE..R_COPY) covered by after_stages.
        if after_stages == 0 {
            return 0;
        }
        if after_stages & S_ALL != 0 {
            return 0x0f;
        }
        let mut slots = 0u8;
        if after_stages & S_COMPUTE != 0 {
            slots |= 1 << 0;
        }
        if after_stages & (S_VERTEX | S_PIXEL | S_DRAW_FIXED) != 0 {
            slots |= 1 << 1;
        }
        if after_stages & S_INDIRECT != 0 {
            slots |= 1 << 2;
        }
        if after_stages & S_COPY != 0 {
            slots |= 1 << 3;
        }
        slots
    }

    fn dirty_producers_for_writes(state: u64, after_stages: u8, after_access: u16) -> u8 {
        let slots = Self::write_consumer_slots(after_stages, after_access);
        if slots == 0 {
            // Release-only / unknown consumer: keep conservative union of all write slots.
            return Self::slot(state, SLOT_W_COMPUTE_SRV)
                | Self::slot(state, SLOT_W_COMPUTE_UAV)
                | Self::slot(state, SLOT_W_DRAWS_SRV)
                | Self::slot(state, SLOT_W_DRAWS_UAV)
                | Self::slot(state, SLOT_W_INDIRECT)
                | Self::slot(state, SLOT_W_COPY);
        }
        let mut dirty = 0u8;
        for i in 0..6u32 {
            if slots & (1 << i) != 0 {
                dirty |= Self::slot(state, i * 4);
            }
        }
        dirty
    }

    fn dirty_producers_for_reads(state: u64, after_stages: u8) -> u8 {
        let slots = Self::read_consumer_slots(after_stages);
        let mut dirty = 0u8;
        for i in 0..4u32 {
            if slots & (1 << i) != 0 {
                dirty |= Self::slot(state, SLOT_R_COMPUTE + i * 4);
            }
        }
        dirty
    }

    fn intersect_stages(requested: u8, dirty_producers: u8) -> u8 {
        if requested & S_ALL != 0 {
            // Never narrow explicit ALL / RTAS / SPLIT barriers.
            return requested;
        }
        let mut out = 0u8;
        if requested & S_COMPUTE != 0 && dirty_producers & DIRTY_COMPUTE != 0 {
            out |= S_COMPUTE;
        }
        if dirty_producers & DIRTY_DRAWS != 0 {
            out |= requested & (S_VERTEX | S_PIXEL | S_DRAW_FIXED);
        }
        if requested & S_INDIRECT != 0 && dirty_producers & DIRTY_INDIRECT != 0 {
            out |= S_INDIRECT;
        }
        if requested & S_COPY != 0 && dirty_producers & DIRTY_COPY != 0 {
            out |= S_COPY;
        }
        out
    }

    fn fully_synced_producers(emitted_before: u8) -> u8 {
        if emitted_before & S_ALL != 0 {
            return DIRTY_READERS;
        }
        let mut p = 0u8;
        if emitted_before & S_COMPUTE != 0 {
            p |= DIRTY_COMPUTE;
        }
        // Only clear DIRTY_DRAWS if all shader draw stages (both VERTEX and PIXEL)
        // or full DRAW_FIXED were synchronized.
        if (emitted_before & S_DRAW_FIXED != 0)
            || (emitted_before & (S_VERTEX | S_PIXEL) == (S_VERTEX | S_PIXEL))
        {
            p |= DIRTY_DRAWS;
        }
        if emitted_before & S_INDIRECT != 0 {
            p |= DIRTY_INDIRECT;
        }
        if emitted_before & S_COPY != 0 {
            p |= DIRTY_COPY;
        }
        p
    }

    fn clear_reads(&self, emitted_before: u8, emitted_after: u8) {
        let producers = Self::fully_synced_producers(emitted_before);
        let slots = Self::read_consumer_slots(emitted_after);
        if producers == 0 || slots == 0 {
            return;
        }
        let mut clear = 0u64;
        for i in 0..4u32 {
            if slots & (1 << i) != 0 {
                clear |= u64::from(producers) << (SLOT_R_COMPUTE + i * 4);
            }
        }
        self.0.fetch_and(!clear, Ordering::Relaxed);
    }

    fn clear_writes(
        &self,
        emitted_before: u8,
        emitted_after: u8,
        access_before: u8,
        access_after: u16,
    ) {
        let synced = Self::fully_synced_producers(emitted_before);
        if synced == 0 {
            return;
        }
        let flushed = if access_before & MB_COMMON != 0 {
            synced
        } else {
            let mut f = 0u8;
            if access_before & MB_UAV != 0 {
                f |= synced & (DIRTY_COMPUTE | DIRTY_DRAWS);
            }
            if access_before & MB_COPY_DEST != 0 {
                f |= synced & DIRTY_COPY;
            }
            f
        };
        let slots = Self::write_consumer_slots(emitted_after, access_after);
        if flushed == 0 || slots == 0 {
            return;
        }
        let mut clear = 0u64;
        for i in 0..6u32 {
            if slots & (1 << i) != 0 {
                clear |= u64::from(flushed) << (i * 4);
            }
        }
        self.0.fetch_and(!clear, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct GlobalSpec {
    pub(crate) sync_before: u32,
    pub(crate) sync_after: u32,
    pub(crate) access_before: u32,
    pub(crate) access_after: u32,
    pub(crate) war_exec: bool,
    pub(crate) narrowed_before: bool,
    pub(crate) narrowed_after: bool,
    pub(crate) uav_null_elim: bool,
}

#[cfg(windows)]
const _: () = {
    assert!(SYNC_NONE as i32 == D3D12_BARRIER_SYNC_NONE.0);
    assert!(SYNC_ALL as i32 == D3D12_BARRIER_SYNC_ALL.0);
    assert!(SYNC_DRAW as i32 == D3D12_BARRIER_SYNC_DRAW.0);
    assert!(SYNC_VERTEX_SHADING as i32 == D3D12_BARRIER_SYNC_VERTEX_SHADING.0);
    assert!(SYNC_PIXEL_SHADING as i32 == D3D12_BARRIER_SYNC_PIXEL_SHADING.0);
    assert!(SYNC_COMPUTE_SHADING as i32 == D3D12_BARRIER_SYNC_COMPUTE_SHADING.0);
    assert!(SYNC_COPY as i32 == D3D12_BARRIER_SYNC_COPY.0);
    assert!(SYNC_EXECUTE_INDIRECT as i32 == D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0);
    assert!(SYNC_ALL_SHADING as i32 == D3D12_BARRIER_SYNC_ALL_SHADING.0);
    assert!(ACCESS_COMMON as i32 == D3D12_BARRIER_ACCESS_COMMON.0);
    assert!(ACCESS_UNORDERED_ACCESS as i32 == D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0);
    assert!(ACCESS_SHADER_RESOURCE as i32 == D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0);
    assert!(ACCESS_INDIRECT_ARGUMENT as i32 == D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0);
    assert!(ACCESS_COPY_DEST as i32 == D3D12_BARRIER_ACCESS_COPY_DEST.0);
    assert!(ACCESS_COPY_SOURCE as i32 == D3D12_BARRIER_ACCESS_COPY_SOURCE.0);
    assert!(ACCESS_NO_ACCESS as i32 == D3D12_BARRIER_ACCESS_NO_ACCESS.0);
};

#[cfg(windows)]
impl GlobalSpec {
    pub(crate) fn to_d3d12(self) -> D3D12_GLOBAL_BARRIER {
        D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC(self.sync_before as i32),
            SyncAfter: D3D12_BARRIER_SYNC(self.sync_after as i32),
            AccessBefore: D3D12_BARRIER_ACCESS(self.access_before as i32),
            AccessAfter: D3D12_BARRIER_ACCESS(self.access_after as i32),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BarrierPlan {
    Skip { elided: bool },
    Global(GlobalSpec),
    LegacyUav,
}

fn stages_to_d3d12_sync(stages: u8) -> u32 {
    if stages == 0 {
        return SYNC_NONE;
    }
    if stages & S_ALL != 0 {
        return SYNC_ALL;
    }
    let mut sync = 0u32;
    if stages & S_COMPUTE != 0 {
        sync |= SYNC_COMPUTE_SHADING;
    }
    if stages & S_DRAW_FIXED != 0 {
        // SYNC_DRAW already includes INDEX_INPUT | VERTEX | PIXEL | DS | RT.
        sync |= SYNC_DRAW;
    } else {
        if stages & S_VERTEX != 0 {
            sync |= SYNC_VERTEX_SHADING;
        }
        if stages & S_PIXEL != 0 {
            sync |= SYNC_PIXEL_SHADING;
        }
    }
    if stages & S_INDIRECT != 0 {
        sync |= SYNC_EXECUTE_INDIRECT;
    }
    if stages & S_COPY != 0 {
        sync |= SYNC_COPY;
    }
    sync
}

fn encode_d3d12_access_before(mut mb: u8, stages: u8) -> (u32, u8) {
    if stages & S_ALL == 0 {
        // Drop access bits whose producer stage was narrowed away by `dirty`.
        if stages & S_COPY == 0 {
            mb &= !MB_COPY_DEST;
        }
        if stages & (S_VERTEX | S_PIXEL | S_DRAW_FIXED) == 0 {
            mb &= !MB_RT_DS;
        }
        if stages & (S_COMPUTE | S_VERTEX | S_PIXEL | S_DRAW_FIXED) == 0 {
            mb &= !MB_UAV;
        }
    }
    if mb & MB_COMMON != 0 {
        return (ACCESS_COMMON, stages);
    }
    let mut acc = 0u32;
    let mut adj_stages = stages;
    if mb & MB_UAV != 0 {
        acc |= ACCESS_UNORDERED_ACCESS;
    }
    if mb & MB_COPY_DEST != 0 {
        acc |= ACCESS_COPY_DEST;
    }
    if mb & MB_RT_DS != 0 {
        acc |= ACCESS_RENDER_TARGET | ACCESS_DEPTH_STENCIL_WRITE;
        if adj_stages & S_ALL == 0 {
            adj_stages |= S_DRAW_FIXED;
        }
    }
    if acc == 0 {
        if stages & (S_COMPUTE | S_VERTEX | S_PIXEL | S_DRAW_FIXED) != 0 {
            acc = ACCESS_UNORDERED_ACCESS;
        } else if stages & S_COPY != 0 {
            acc = ACCESS_COPY_DEST;
        } else {
            acc = ACCESS_COMMON;
        }
    }
    (acc, adj_stages)
}

fn encode_d3d12_access_after(ma: u16, stages: u8) -> u32 {
    if stages == 0 || ma == 0 {
        return ACCESS_NO_ACCESS;
    }
    if ma & MA_COMMON != 0 {
        return ACCESS_COMMON;
    }
    let mut acc = 0u32;
    if ma & MA_SRV != 0 {
        acc |= ACCESS_SHADER_RESOURCE;
    }
    if ma & MA_CBV != 0 {
        acc |= ACCESS_CONSTANT_BUFFER;
    }
    if ma & MA_VB != 0 {
        acc |= ACCESS_VERTEX_BUFFER;
    }
    if ma & MA_IB != 0 {
        acc |= ACCESS_INDEX_BUFFER;
    }
    if ma & MA_INDIRECT != 0 {
        acc |= ACCESS_INDIRECT_ARGUMENT;
    }
    if ma & MA_UAV != 0 {
        acc |= ACCESS_UNORDERED_ACCESS;
    }
    if ma & MA_COPY_SRC != 0 {
        acc |= ACCESS_COPY_SOURCE;
    }
    if ma & MA_COPY_DST != 0 {
        acc |= ACCESS_COPY_DEST;
    }
    if acc == 0 { ACCESS_NO_ACCESS } else { acc }
}

/// Plans the optimized Enhanced Barrier for a title `Barrier()` call.
///
/// Called only when `VICTORY_BARRIER_OPT=1` (i.e. `opts.any()` is true) and
/// the host device supports Enhanced Barriers (`precise()` is true).
pub(crate) fn plan_barrier(asked: Asked, opts: OptFlags, dirty: &DirtyTracker) -> BarrierPlan {
    if asked.is_noop() {
        return BarrierPlan::Skip { elided: false };
    }
    if !opts.narrow && !asked.named() {
        return BarrierPlan::LegacyUav;
    }

    let mut mem_before = asked.mem_before();
    let mut mem_after = asked.mem_after();
    let mut mem_acc_before = asked.mem_access_before();
    let mut mem_acc_after = asked.mem_access_after();
    let mut war_before = asked.war_before();
    let mut war_after = asked.war_after();

    // If WAR optimization is disabled, fold WAR into a full UAV memory barrier.
    if !opts.war && war_before != 0 {
        mem_before |= war_before;
        mem_after |= war_after;
        mem_acc_before |= MB_UAV;
        mem_acc_after |= MA_UAV;
        war_before = 0;
        war_after = 0;
    }

    // If narrowing is disabled, use legacy coarse shader stages and UAV accesses.
    if !opts.narrow {
        let widen_stage = |s: u8| {
            let mut out = 0u8;
            if s & (S_COMPUTE | S_INDIRECT) != 0 {
                out |= S_COMPUTE;
            }
            if s & (S_VERTEX | S_PIXEL | S_DRAW_FIXED) != 0 {
                out |= S_VERTEX | S_PIXEL;
            }
            if s & (S_COPY | S_ALL) != 0 {
                out |= S_ALL;
            }
            out
        };
        if mem_before != 0 {
            mem_before = widen_stage(mem_before);
            mem_after = S_COMPUTE | S_VERTEX | S_PIXEL;
            mem_acc_before = MB_UAV;
            mem_acc_after = MA_UAV;
        }
        if war_before != 0 {
            war_before = widen_stage(war_before);
            war_after = S_COMPUTE | S_VERTEX | S_PIXEL;
        }
    }

    let orig_mem_before = mem_before;
    let orig_war_before = war_before;
    let mut dirty_narrowed = false;

    if opts.dirty {
        let state = dirty.0.load(Ordering::Relaxed);
        if mem_before != 0 {
            let dirty_w = DirtyTracker::dirty_producers_for_writes(state, mem_after, mem_acc_after);
            mem_before = DirtyTracker::intersect_stages(mem_before, dirty_w);
            if mem_before != orig_mem_before {
                dirty_narrowed = true;
            }
        }
        if war_before != 0 {
            let dirty_r = DirtyTracker::dirty_producers_for_reads(state, war_after);
            war_before = DirtyTracker::intersect_stages(war_before, dirty_r);
            if war_before != orig_war_before {
                dirty_narrowed = true;
            }
        }
        if mem_before == 0 && war_before == 0 {
            return BarrierPlan::Skip { elided: true };
        }
    }

    let legacy_before_sync = {
        let mut s = 0u32;
        let st = asked.stages();
        if st & COMPUTE != 0 {
            s |= SYNC_COMPUTE_SHADING;
        }
        if st & DRAWS != 0 {
            s |= SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING;
        }
        s
    };

    // Case 1: Pure WAR execution-only barrier.
    if mem_before == 0 && war_before != 0 {
        let emit_before = war_before;
        let emit_after = if opts.narrow {
            war_after
        } else {
            S_COMPUTE | S_VERTEX | S_PIXEL
        };
        if emit_after == 0 {
            return BarrierPlan::Skip { elided: false };
        }
        let sync_before = stages_to_d3d12_sync(emit_before);
        let sync_after = if opts.narrow {
            stages_to_d3d12_sync(emit_after)
        } else {
            SYNC_ALL_SHADING
        };
        if opts.dirty {
            dirty.clear_reads(emit_before, emit_after);
        }
        return BarrierPlan::Global(GlobalSpec {
            sync_before,
            sync_after,
            access_before: ACCESS_NO_ACCESS,
            access_after: ACCESS_NO_ACCESS,
            war_exec: true,
            narrowed_before: dirty_narrowed
                || (opts.narrow && sync_before != legacy_before_sync && asked.named()),
            narrowed_after: opts.narrow && sync_after != SYNC_ALL_SHADING,
            uav_null_elim: opts.narrow && asked.had_unnamed(),
        });
    }

    // Case 2: Memory barrier (RAW / WAW / COMMON), optionally merged with WAR.
    let emit_before_raw = mem_before | war_before;
    let emit_after = if opts.narrow {
        mem_after | war_after
    } else {
        S_COMPUTE | S_VERTEX | S_PIXEL
    };
    let (access_before, emit_before) = if opts.narrow {
        encode_d3d12_access_before(mem_acc_before, emit_before_raw)
    } else {
        (ACCESS_UNORDERED_ACCESS, emit_before_raw)
    };
    let access_after = if opts.narrow {
        encode_d3d12_access_after(mem_acc_after, emit_after)
    } else {
        ACCESS_UNORDERED_ACCESS
    };
    let sync_before = stages_to_d3d12_sync(emit_before);
    let sync_after = if opts.narrow {
        stages_to_d3d12_sync(emit_after)
    } else {
        SYNC_ALL_SHADING
    };
    if sync_before == SYNC_NONE {
        return BarrierPlan::Skip { elided: false };
    }
    if opts.dirty {
        dirty.clear_reads(emit_before, emit_after);
        dirty.clear_writes(mem_before, mem_after, mem_acc_before, mem_acc_after);
    }
    BarrierPlan::Global(GlobalSpec {
        sync_before,
        sync_after,
        access_before,
        access_after,
        war_exec: false,
        narrowed_before: dirty_narrowed
            || (opts.narrow && sync_before != legacy_before_sync && asked.named()),
        narrowed_after: opts.narrow
            && (sync_after != SYNC_ALL_SHADING || access_after != ACCESS_UNORDERED_ACCESS),
        uav_null_elim: opts.narrow && asked.had_unnamed(),
    })
}

/// All stage bits in `S_*` encoding, used to widen a `DIRTY_*` producer mask
/// back to an `S_*` sync mask via [`DirtyTracker::intersect_stages`].
const S_ALL_STAGES: u8 = S_COMPUTE | S_VERTEX | S_PIXEL | S_DRAW_FIXED | S_INDIRECT | S_COPY;

/// Plan the (narrowed / elided) barrier that must precede a placed buffer copy
/// (`place_copy` / `place_source`), or `None` to elide it entirely (C6a.5).
///
/// `need_war` is true for `place_copy` (the destination is a guest buffer that
/// prior stages may have read) and false for `place_source` (the `between`
/// scratch buffer is freshly allocated and the source is only read — RAR is not
/// a hazard).
///
/// Only the `DIRTY_COPY` consumer slots are ever cleared; every non-`COPY`
/// consumer slot (compute, draws, indirect, RT/DS) is left untouched.
#[cfg(windows)]
pub(crate) fn plan_place_pre_copy(
    dirty: &DirtyTracker,
    need_war: bool,
    opts: OptFlags,
) -> Option<D3D12_GLOBAL_BARRIER> {
    let state = dirty.0.load(Ordering::Relaxed);
    let (dirty_w, dirty_r) = if opts.dirty {
        (
            DirtyTracker::dirty_producers_for_writes(state, S_COPY, MA_COPY_SRC | MA_COPY_DST),
            if need_war {
                DirtyTracker::dirty_producers_for_reads(state, S_COPY)
            } else {
                0
            },
        )
    } else {
        (DIRTY_WRITERS, if need_war { DIRTY_READERS } else { 0 })
    };
    // Case 0: nothing dirty for the copy consumer -> elide.
    if dirty_w == 0 && dirty_r == 0 {
        return None;
    }
    let copy_after_stages: u8 = S_COPY;
    let copy_after_acc: u16 = MA_COPY_SRC | MA_COPY_DST;
    let barrier = if dirty_w == 0 {
        // Case 1: pure WAR (execution-only; the copy overwrites what readers read).
        let war_stages = DirtyTracker::intersect_stages(S_ALL_STAGES, dirty_r);
        let sync_before = stages_to_d3d12_sync(war_stages);
        let (access_before, access_after) = if opts.war {
            (ACCESS_NO_ACCESS, ACCESS_NO_ACCESS)
        } else {
            let ab = if sync_before == SYNC_ALL {
                ACCESS_COMMON
            } else {
                ACCESS_NO_ACCESS
            };
            (ab, ACCESS_COPY_SOURCE | ACCESS_COPY_DEST)
        };
        dirty.clear_reads(war_stages, copy_after_stages);
        D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC(sync_before as i32),
            SyncAfter: D3D12_BARRIER_SYNC_COPY,
            AccessBefore: D3D12_BARRIER_ACCESS(access_before as i32),
            AccessAfter: D3D12_BARRIER_ACCESS(access_after as i32),
        }
    } else {
        // Case 2: RAW / WAW (+ optional WAR) — flush the dirty writers first.
        let emit_before = DirtyTracker::intersect_stages(S_ALL_STAGES, dirty_w)
            | DirtyTracker::intersect_stages(S_ALL_STAGES, dirty_r);
        let sync_before = stages_to_d3d12_sync(emit_before);
        // Full write-access request; `encode_d3d12_access_before` drops bits whose
        // producer stage is absent from `emit_before`, keeping per-stage
        // compatibility (UAV for compute/draw, COPY_DEST for copy, RT/DS for draw).
        let all_write_acc: u8 = MB_UAV | MB_COPY_DEST | MB_RT_DS;
        let (access_before, _adj) = encode_d3d12_access_before(all_write_acc, emit_before);
        dirty.clear_reads(emit_before, copy_after_stages);
        dirty.clear_writes(emit_before, copy_after_stages, all_write_acc, copy_after_acc);
        D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC(sync_before as i32),
            SyncAfter: D3D12_BARRIER_SYNC_COPY,
            AccessBefore: D3D12_BARRIER_ACCESS(access_before as i32),
            AccessAfter: D3D12_BARRIER_ACCESS((ACCESS_COPY_SOURCE | ACCESS_COPY_DEST) as i32),
        }
    };
    Some(barrier)
}

/// Constant barrier for the `place_copy` alias split (`src -> between`, then
/// `between -> dst`): the second copy must wait for the first's write.
#[cfg(windows)]
pub(crate) fn place_mid_copy_barrier() -> D3D12_GLOBAL_BARRIER {
    D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE | D3D12_BARRIER_ACCESS_COPY_DEST,
    }
}

/// Constant barrier for `place_source`: the only consumer of the freshly
/// allocated `between` buffer is the immediately following `CopyTextureRegion`.
#[cfg(windows)]
pub(crate) fn place_post_source_barrier() -> D3D12_GLOBAL_BARRIER {
    D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
    }
}

/// Narrowed post-copy barrier for `place_copy`: strictly buffer-only. It never
/// flushes PS/CS/VS/RT/DS and never invalidates RT/DS caches.
///
/// Clears `DIRTY_COPY` from every buffer-capable consumer slot while preserving
/// any pre-existing `DIRTY_COPY` on the draw-UAV (RT/DS) consumer slot.
#[cfg(windows)]
pub(crate) fn plan_place_post_copy(dirty: &DirtyTracker) -> D3D12_GLOBAL_BARRIER {
    // Write consumer slots to clear: COMPUTE_SRV(0), COMPUTE_UAV(4), DRAWS_SRV(8),
    // INDIRECT(16), COPY(20) — preserving DRAWS_UAV(12) (the RT/DS draw slot).
    // Read consumer slots to clear: COMPUTE(24), INDIRECT(32), COPY(36) —
    // preserving DRAWS(28).
    const COPY_BIT: u64 = 0x8; // DIRTY_COPY is the high bit of each nibble.
    let mut clear = 0u64;
    for shift in [0u32, 4, 8, 16, 20] {
        clear |= COPY_BIT << shift;
    }
    for shift in [24u32, 32, 36] {
        clear |= COPY_BIT << shift;
    }
    dirty.0.fetch_and(!clear, Ordering::Relaxed);

    let sync_after = D3D12_BARRIER_SYNC_ALL_SHADING
        | D3D12_BARRIER_SYNC_INDEX_INPUT
        | D3D12_BARRIER_SYNC_EXECUTE_INDIRECT
        | D3D12_BARRIER_SYNC_COPY
        | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW;
    let access_after = D3D12_BARRIER_ACCESS_VERTEX_BUFFER
        | D3D12_BARRIER_ACCESS_CONSTANT_BUFFER
        | D3D12_BARRIER_ACCESS_INDEX_BUFFER
        | D3D12_BARRIER_ACCESS_SHADER_RESOURCE
        | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
        | D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT
        | D3D12_BARRIER_ACCESS_COPY_SOURCE
        | D3D12_BARRIER_ACCESS_COPY_DEST;
    D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: sync_after,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: access_after,
    }
}

#[cfg(windows)]
pub(crate) fn precise() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let Some(host) = crate::host::host() else {
            return false;
        };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        let known = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut options).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            )
        };
        known.is_ok() && options.EnhancedBarriersSupported.as_bool()
    })
}

#[cfg(windows)]
pub(crate) fn after(stages: u8) -> D3D12_GLOBAL_BARRIER {
    let mut before = 0;
    if stages & COMPUTE != 0 {
        before |= D3D12_BARRIER_SYNC_COMPUTE_SHADING.0;
    }
    if stages & DRAWS != 0 {
        before |= D3D12_BARRIER_SYNC_VERTEX_SHADING.0 | D3D12_BARRIER_SYNC_PIXEL_SHADING.0;
    }
    D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC(before),
        SyncAfter: D3D12_BARRIER_SYNC_ALL_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
    }
}

#[cfg(windows)]
pub(crate) const CLAMPED: D3D12_GLOBAL_BARRIER = D3D12_GLOBAL_BARRIER {
    SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
    SyncAfter: D3D12_BARRIER_SYNC_EXECUTE_INDIRECT,
    AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
    AccessAfter: D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT,
};

#[cfg(windows)]
pub(crate) unsafe fn record(list: &ID3D12GraphicsCommandList7, barrier: &D3D12_GLOBAL_BARRIER) {
    #[cfg(feature = "diagnostics")]
    let _sample = crate::host::rtstamps::sample(|| list, "port: named barrier");
    unsafe {
        list.Barrier(&[D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 {
                pGlobalBarriers: barrier,
            },
        }]);
    }
}

// Always-available telemetry for VICTORY_BARRIER_STATS=1 (works in release builds
// and even when VICTORY_LOG=off).
// Indices:
//   0: total title enhanced barrier calls
//   1: emitted enhanced barriers
//   2: noop enhanced barriers (already skipped in baseline)
//   3: WAR execution-only barriers emitted
//   4: narrowed SyncBefore count
//   5: narrowed SyncAfter/AccessAfter count
//   6: elided redundant barriers (by dirty)
//   7: wildcard UAV(NULL) eliminated
//   8: rec.rs ResourceBarrier calls asked
//   9: rec.rs ResourceBarrier calls emitted
//  10: rec.rs adjacent duplicate UAV/global barriers deduplicated
//  11: place.rs joined-part wait_for_all barriers
//  12: place.rs C6a.5 pre-copy barriers emitted
//  13: place.rs C6a.5 pre-copy barriers elided
//  14: place.rs C6a.5 mid-copy (alias split) barriers emitted
//  15: place.rs C6a.5 post-copy barriers emitted
//  16: place.rs C6a.5 post-source barriers emitted
static OPT_STATS: [AtomicU64; 17] = [const { AtomicU64::new(0) }; 17];
static STATS_FRAMES: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn record_baseline_group(skipped: bool) {
    if !stats_enabled() {
        return;
    }
    OPT_STATS[0].fetch_add(1, Ordering::Relaxed);
    if skipped {
        OPT_STATS[2].fetch_add(1, Ordering::Relaxed);
    } else {
        OPT_STATS[1].fetch_add(1, Ordering::Relaxed);
    }
}

#[inline]
pub(crate) fn record_plan(plan: &BarrierPlan) {
    if !stats_enabled() {
        return;
    }
    OPT_STATS[0].fetch_add(1, Ordering::Relaxed);
    match plan {
        BarrierPlan::Skip { elided: true } => {
            OPT_STATS[6].fetch_add(1, Ordering::Relaxed);
        }
        BarrierPlan::Skip { elided: false } => {
            OPT_STATS[2].fetch_add(1, Ordering::Relaxed);
        }
        BarrierPlan::LegacyUav => {
            OPT_STATS[1].fetch_add(1, Ordering::Relaxed);
        }
        BarrierPlan::Global(spec) => {
            OPT_STATS[1].fetch_add(1, Ordering::Relaxed);
            if spec.war_exec {
                OPT_STATS[3].fetch_add(1, Ordering::Relaxed);
            }
            if spec.narrowed_before {
                OPT_STATS[4].fetch_add(1, Ordering::Relaxed);
            }
            if spec.narrowed_after {
                OPT_STATS[5].fetch_add(1, Ordering::Relaxed);
            }
            if spec.uav_null_elim {
                OPT_STATS[7].fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(windows)]
#[inline]
pub(crate) fn record_rec_asked() {
    if stats_enabled() {
        OPT_STATS[8].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(windows)]
#[inline]
pub(crate) fn record_rec_emitted() {
    if stats_enabled() {
        OPT_STATS[9].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(windows)]
#[inline]
pub(crate) fn record_rec_dedup(count: u64) {
    if count > 0 && stats_enabled() {
        OPT_STATS[10].fetch_add(count, Ordering::Relaxed);
    }
}

#[cfg(windows)]
#[inline]
pub(crate) fn record_place_joined() {
    if stats_enabled() {
        OPT_STATS[11].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(windows)]
#[inline]
pub(crate) fn record_place_pre_emit() {
    if stats_enabled() {
        OPT_STATS[12].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(windows)]
#[inline]
pub(crate) fn record_place_pre_elide() {
    if stats_enabled() {
        OPT_STATS[13].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(windows)]
#[inline]
pub(crate) fn record_place_mid() {
    if stats_enabled() {
        OPT_STATS[14].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(windows)]
#[inline]
pub(crate) fn record_place_post_copy() {
    if stats_enabled() {
        OPT_STATS[15].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(windows)]
#[inline]
pub(crate) fn record_place_post_src() {
    if stats_enabled() {
        OPT_STATS[16].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(windows)]
pub(crate) fn barrier_opt_line(frames: f64, emit: bool) {
    if !stats_enabled() {
        return;
    }
    let acc = STATS_FRAMES.fetch_add(frames.round() as u64, Ordering::Relaxed)
        + frames.round() as u64;
    if !emit || acc == 0 {
        return;
    }
    let f = STATS_FRAMES.swap(0, Ordering::Relaxed) as f64;
    if f <= 0.0 {
        return;
    }
    let c = OPT_STATS.each_ref().map(|a| a.swap(0, Ordering::Relaxed) as f64 / f);
    let line = format!(
        "mode={} total={:.1} emitted={:.1} noop={:.1} war_exec={:.1} narrow_before={:.1} narrow_after={:.1} elided={:.1} uav_null_elim={:.1} rec={:.1}->{:.1}(dedup={:.1}) place_joined={:.1} place_opt=pre:{:.1}(elide={:.1}) mid:{:.1} post_copy:{:.1} post_src:{:.1}",
        opt_flags().format(),
        c[0],
        c[1],
        c[2],
        c[3],
        c[4],
        c[5],
        c[6],
        c[7],
        c[8],
        c[9],
        c[10],
        c[11],
        c[12],
        c[13],
        c[14],
        c[15],
        c[16],
    );
    if tracing::enabled!(tracing::Level::INFO) {
        tracing::info!("[barrier-opt] {line}");
    } else {
        eprintln!("[barrier-opt] {line}");
    }
}

#[cfg(all(windows, feature = "diagnostics"))]
#[derive(Clone, Copy)]
pub(crate) enum Count {
    Groups,
    GroupsNothing,
    GroupsCompute,
    GroupsDraws,
    GroupsUnnamed,
    Syncs,
    ClampsAfterWait,
    ClampsAsRecorded,
}

#[cfg(all(windows, feature = "diagnostics"))]
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn count(what: Count) {
    COUNTS[what as usize].fetch_add(1, Ordering::Relaxed);
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn count_groups(asked: Asked, precise: bool) {
    count(Count::Groups);
    count(match (precise && asked.named(), asked.stages()) {
        (false, _) => Count::GroupsUnnamed,
        (true, 0) => Count::GroupsNothing,
        (true, COMPUTE) => Count::GroupsCompute,
        (true, _) => Count::GroupsDraws,
    });
}

#[cfg(all(windows, feature = "diagnostics"))]
static SEEN: std::sync::Mutex<Option<std::collections::HashMap<(u32, Scope), u64>>> =
    std::sync::Mutex::new(None);

#[cfg(all(windows, feature = "diagnostics"))]
fn seen(kind: u32, scope: Scope) {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_default();
    if seen.len() < 256 || seen.contains_key(&(kind, scope)) {
        *seen.entry((kind, scope)).or_default() += 1;
    }
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn line(frames: f64) {
    let c = COUNTS
        .each_ref()
        .map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if c.iter().all(|&v| v == 0.0) {
        return;
    }
    tracing::info!(
        "waits per frame (precise {}): {:.0} barrier group calls of the title ({:.0} wait for nothing, {:.0} for compute, {:.0} for draws too, {:.0} for every shader), {:.0} pipeline syncs; clamp passes: {:.0} after a wait of their own, {:.0} as recorded",
        precise(),
        c[0],
        c[1],
        c[2],
        c[3],
        c[4],
        c[5],
        c[6],
        c[7]
    );
    let mut seen: Vec<_> = SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default()
        .into_iter()
        .collect();
    seen.sort_by_key(|&(shape, count)| {
        (
            std::cmp::Reverse(count),
            shape.0,
            shape.1.sync_before,
            shape.1.access_before,
        )
    });
    let top: Vec<String> = seen
        .iter()
        .take(24)
        .map(|((kind, s), count)| {
            format!(
                "{:.1}x {}{:#x}/{:#x}>{:#x}/{:#x}={}",
                *count as f64 / frames,
                ["global ", "texture ", "buffer "]
                    .get(*kind as usize)
                    .copied()
                    .unwrap_or("? "),
                s.sync_before,
                s.access_before,
                s.sync_after,
                s.access_after,
                waited(*kind, *s)
            )
        })
        .collect();
    tracing::info!(
        "the title's barriers per frame, sync/access before>after=stages waited for: {}",
        top.join("; ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(sync_before: u32, access_before: u32, sync_after: u32, access_after: u32) -> (u32, Scope) {
        (
            BUFFER,
            Scope {
                sync_before,
                sync_after,
                access_before,
                access_after,
            },
        )
    }

    fn tex(sync_before: u32, access_before: u32, sync_after: u32, access_after: u32) -> (u32, Scope) {
        (
            TEXTURE,
            Scope {
                sync_before,
                sync_after,
                access_before,
                access_after,
            },
        )
    }

    #[test]
    fn default_opt_off_and_mask_parsing() {
        assert_eq!(OptFlags::NONE.any(), false);
        assert_eq!(OptFlags::NONE.format(), "off");
        assert_eq!(
            OptFlags::parse_mask("war,narrow"),
            OptFlags {
                war: true,
                narrow: true,
                dirty: false,
                join: false,
                place: false
            }
        );
        assert_eq!(
            OptFlags::parse_mask("war,narrow,dirty"),
            OptFlags {
                war: true,
                narrow: true,
                dirty: true,
                join: false,
                place: false
            }
        );
        assert_eq!(OptFlags::parse_mask("all"), OptFlags::ALL);
        // C6a parity: the explicit 4-flag mask leaves `place` off.
        let c6a = OptFlags::parse_mask("war,narrow,dirty,join");
        assert_eq!(c6a.place, false);
        assert_ne!(c6a, OptFlags::ALL);
        assert_eq!(OptFlags::ALL.place, true);
    }

    #[test]
    fn legacy_parity_bits_and_word_roundtrip() {
        let cs_uav_srv = Asked::from_scopes(&[buf(
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
            SYNC_COMPUTE_SHADING,
            ACCESS_SHADER_RESOURCE,
        )]);
        assert_eq!(cs_uav_srv.stages(), COMPUTE);
        assert!(cs_uav_srv.named());
        assert_eq!(Asked::from_word(cs_uav_srv.word()), cs_uav_srv);

        let all_shading = Asked::from_scopes(&[buf(
            SYNC_ALL_SHADING,
            ACCESS_SHADER_RESOURCE,
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
        )]);
        assert_eq!(all_shading.stages(), SHADERS);
        assert!(all_shading.named());
        assert_eq!(Asked::from_word(all_shading.word()), all_shading);

        let copy_unnamed = Asked::from_scopes(&[buf(
            SYNC_COPY,
            ACCESS_COPY_DEST,
            SYNC_ALL_SHADING,
            ACCESS_SHADER_RESOURCE,
        )]);
        assert_eq!(copy_unnamed.stages(), SHADERS);
        assert!(!copy_unnamed.named());
        assert!(copy_unnamed.had_unnamed());
        assert_eq!(Asked::from_word(copy_unnamed.word()), copy_unnamed);

        // Non-UAV texture barrier remains a no-op as in a15_all.
        let rt_to_srv = Asked::from_scopes(&[tex(
            SYNC_RENDER_TARGET,
            ACCESS_RENDER_TARGET,
            SYNC_PIXEL_SHADING,
            ACCESS_SHADER_RESOURCE,
        )]);
        assert_eq!(rt_to_srv.stages(), 0);
        assert!(rt_to_srv.is_noop());
    }

    #[test]
    fn war_exec_only_and_rejects_common_or_write_bits() {
        let dirty = DirtyTracker::new();
        let war_narrow = OptFlags {
            war: true,
            narrow: true,
            dirty: false,
            join: false,
            place: false,
        };

        // Pure WAR: buf SRV -> UAV
        let srv_to_uav = Asked::from_scopes(&[buf(
            SYNC_ALL_SHADING,
            ACCESS_SHADER_RESOURCE,
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
        )]);
        let plan = plan_barrier(srv_to_uav, war_narrow, &dirty);
        assert_eq!(
            plan,
            BarrierPlan::Global(GlobalSpec {
                sync_before: SYNC_COMPUTE_SHADING | SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING,
                sync_after: SYNC_COMPUTE_SHADING,
                access_before: ACCESS_NO_ACCESS,
                access_after: ACCESS_NO_ACCESS,
                war_exec: true,
                narrowed_before: false,
                narrowed_after: true,
                uav_null_elim: false,
            })
        );

        // Pure WAR: tex SRV -> UAV
        let tex_srv_uav = Asked::from_scopes(&[tex(
            SYNC_ALL_SHADING,
            ACCESS_SHADER_RESOURCE,
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
        )]);
        match plan_barrier(tex_srv_uav, war_narrow, &dirty) {
            BarrierPlan::Global(spec) => {
                assert!(spec.war_exec);
                assert_eq!(spec.access_before, ACCESS_NO_ACCESS);
                assert_eq!(spec.access_after, ACCESS_NO_ACCESS);
            }
            other => panic!("expected WAR Global, got {other:?}"),
        }

        // Pure WAR: buf INDIRECT -> UAV
        let ind_to_uav = Asked::from_scopes(&[buf(
            SYNC_EXECUTE_INDIRECT,
            ACCESS_INDIRECT_ARGUMENT,
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
        )]);
        assert_eq!(
            plan_barrier(ind_to_uav, war_narrow, &dirty),
            BarrierPlan::Global(GlobalSpec {
                sync_before: SYNC_EXECUTE_INDIRECT,
                sync_after: SYNC_COMPUTE_SHADING,
                access_before: ACCESS_NO_ACCESS,
                access_after: ACCESS_NO_ACCESS,
                war_exec: true,
                narrowed_before: true,
                narrowed_after: true,
                uav_null_elim: false,
            })
        );

        // STRICT REJECTION: AccessBefore == COMMON (0) must NOT be WAR!
        let common_to_uav = Asked::from_scopes(&[buf(
            SYNC_COMPUTE_SHADING,
            ACCESS_COMMON,
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
        )]);
        match plan_barrier(common_to_uav, war_narrow, &dirty) {
            BarrierPlan::Global(spec) => {
                assert!(!spec.war_exec);
                assert_eq!(spec.access_before, ACCESS_COMMON);
                assert_eq!(spec.access_after, ACCESS_UNORDERED_ACCESS);
            }
            other => panic!("expected memory Global for COMMON, got {other:?}"),
        }

        // STRICT REJECTION: write bit mixed with read bit (SRV | UAV -> UAV) must NOT be WAR!
        let mixed_write = Asked::from_scopes(&[buf(
            SYNC_COMPUTE_SHADING,
            ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS,
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
        )]);
        match plan_barrier(mixed_write, war_narrow, &dirty) {
            BarrierPlan::Global(spec) => {
                assert!(!spec.war_exec);
                assert_eq!(spec.access_before, ACCESS_UNORDERED_ACCESS);
                assert_eq!(spec.access_after, ACCESS_UNORDERED_ACCESS);
            }
            other => panic!("expected memory Global for write bit, got {other:?}"),
        }

        // STRICT REJECTION: COPY_DEST -> UAV must NOT be WAR!
        let copy_dst_uav = Asked::from_scopes(&[buf(
            SYNC_COPY,
            ACCESS_COPY_DEST,
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
        )]);
        match plan_barrier(copy_dst_uav, war_narrow, &dirty) {
            BarrierPlan::Global(spec) => {
                assert!(!spec.war_exec);
                assert_eq!(spec.sync_before, SYNC_COPY);
                assert_eq!(spec.sync_after, SYNC_COMPUTE_SHADING);
                assert_eq!(spec.access_before, ACCESS_COPY_DEST);
                assert_eq!(spec.access_after, ACCESS_UNORDERED_ACCESS);
                assert!(spec.uav_null_elim);
            }
            other => panic!("expected memory Global for COPY_DEST, got {other:?}"),
        }
    }

    #[test]
    fn narrow_sync_after_access_after_and_eliminate_uav_null() {
        let dirty = DirtyTracker::new();
        let war_narrow = OptFlags {
            war: true,
            narrow: true,
            dirty: false,
            join: false,
            place: false,
        };

        // RAW: UAV -> SRV (COMPUTE -> COMPUTE)
        let raw_cs = Asked::from_scopes(&[buf(
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
            SYNC_COMPUTE_SHADING,
            ACCESS_SHADER_RESOURCE,
        )]);
        assert_eq!(
            plan_barrier(raw_cs, war_narrow, &dirty),
            BarrierPlan::Global(GlobalSpec {
                sync_before: SYNC_COMPUTE_SHADING,
                sync_after: SYNC_COMPUTE_SHADING,
                access_before: ACCESS_UNORDERED_ACCESS,
                access_after: ACCESS_SHADER_RESOURCE,
                war_exec: false,
                narrowed_before: false,
                narrowed_after: true,
                uav_null_elim: false,
            })
        );

        // RAW: UAV -> INDIRECT
        let raw_ind = Asked::from_scopes(&[buf(
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
            SYNC_EXECUTE_INDIRECT,
            ACCESS_INDIRECT_ARGUMENT,
        )]);
        assert_eq!(
            plan_barrier(raw_ind, war_narrow, &dirty),
            BarrierPlan::Global(GlobalSpec {
                sync_before: SYNC_COMPUTE_SHADING,
                sync_after: SYNC_EXECUTE_INDIRECT,
                access_before: ACCESS_UNORDERED_ACCESS,
                access_after: ACCESS_INDIRECT_ARGUMENT,
                war_exec: false,
                narrowed_before: false,
                narrowed_after: true,
                uav_null_elim: false,
            })
        );

        // Unnamed COPY -> SRV eliminates wildcard UAV(NULL)
        let copy_srv = Asked::from_scopes(&[buf(
            SYNC_COPY,
            ACCESS_COPY_DEST,
            SYNC_ALL_SHADING,
            ACCESS_SHADER_RESOURCE,
        )]);
        assert_eq!(
            plan_barrier(copy_srv, war_narrow, &dirty),
            BarrierPlan::Global(GlobalSpec {
                sync_before: SYNC_COPY,
                sync_after: SYNC_COMPUTE_SHADING | SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING,
                access_before: ACCESS_COPY_DEST,
                access_after: ACCESS_SHADER_RESOURCE,
                war_exec: false,
                narrowed_before: false,
                narrowed_after: true,
                uav_null_elim: true,
            })
        );

        // Unnamed ALL -> ALL eliminates wildcard UAV(NULL)
        let all_all = Asked::from_scopes(&[buf(
            SYNC_ALL,
            ACCESS_COMMON,
            SYNC_ALL,
            ACCESS_COMMON,
        )]);
        assert_eq!(
            plan_barrier(all_all, war_narrow, &dirty),
            BarrierPlan::Global(GlobalSpec {
                sync_before: SYNC_ALL,
                sync_after: SYNC_ALL,
                access_before: ACCESS_COMMON,
                access_after: ACCESS_COMMON,
                war_exec: false,
                narrowed_before: false,
                narrowed_after: true,
                uav_null_elim: true,
            })
        );

        // When `narrow` is OFF, unnamed barriers keep legacy UAV(NULL) fallback
        let war_only = OptFlags {
            war: true,
            narrow: false,
            dirty: false,
            join: false,
            place: false,
        };
        assert_eq!(plan_barrier(copy_srv, war_only, &dirty), BarrierPlan::LegacyUav);
    }

    #[test]
    fn dirty_tracker_conservative_init_and_midlist_narrowing() {
        let dirty = DirtyTracker::new();
        let opts = OptFlags {
            war: true,
            narrow: true,
            dirty: true,
            join: false,
            place: false,
        };

        let all_shading_uav_to_cs_srv = Asked::from_scopes(&[buf(
            SYNC_ALL_SHADING,
            ACCESS_UNORDERED_ACCESS,
            SYNC_COMPUTE_SHADING,
            ACCESS_SHADER_RESOURCE,
        )]);

        // 1. First barrier in fresh list MUST NOT narrow (cross-list safety invariant).
        match plan_barrier(all_shading_uav_to_cs_srv, opts, &dirty) {
            BarrierPlan::Global(spec) => {
                assert_eq!(
                    spec.sync_before,
                    SYNC_COMPUTE_SHADING | SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING
                );
                assert!(!spec.narrowed_before);
            }
            other => panic!("expected un-narrowed first barrier, got {other:?}"),
        }

        // 2. Identical back-to-back barrier with no work in between is elided.
        assert_eq!(
            plan_barrier(all_shading_uav_to_cs_srv, opts, &dirty),
            BarrierPlan::Skip { elided: true }
        );

        // 3. Back-to-back UAV->UAV (WAW) for COMPUTE is NOT elided after UAV->SRV (strict!).
        let all_shading_uav_to_cs_uav = Asked::from_scopes(&[buf(
            SYNC_ALL_SHADING,
            ACCESS_UNORDERED_ACCESS,
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
        )]);
        match plan_barrier(all_shading_uav_to_cs_uav, opts, &dirty) {
            BarrierPlan::Global(spec) => {
                assert_eq!(
                    spec.sync_before,
                    SYNC_COMPUTE_SHADING | SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING
                );
                assert_eq!(spec.access_after, ACCESS_UNORDERED_ACCESS);
            }
            other => panic!("expected WAW barrier not elided after RAW, got {other:?}"),
        }

        // 4. Mid-list compute dispatch dirties ONLY COMPUTE; ALL_SHADING narrows to COMPUTE!
        dirty.mark(DIRTY_COMPUTE, DIRTY_COMPUTE);
        match plan_barrier(all_shading_uav_to_cs_srv, opts, &dirty) {
            BarrierPlan::Global(spec) => {
                assert_eq!(spec.sync_before, SYNC_COMPUTE_SHADING);
                assert_eq!(spec.sync_after, SYNC_COMPUTE_SHADING);
                assert!(spec.narrowed_before);
            }
            other => panic!("expected narrowed COMPUTE-only barrier, got {other:?}"),
        }

        // 5. WAR after compute dispatch does NOT clear dirty writes for RAW!
        dirty.mark(DIRTY_COMPUTE, DIRTY_COMPUTE);
        let war_all_to_cs = Asked::from_scopes(&[buf(
            SYNC_ALL_SHADING,
            ACCESS_SHADER_RESOURCE,
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
        )]);
        match plan_barrier(war_all_to_cs, opts, &dirty) {
            BarrierPlan::Global(spec) => {
                assert!(spec.war_exec);
                assert_eq!(spec.sync_before, SYNC_COMPUTE_SHADING);
                assert_eq!(spec.access_before, ACCESS_NO_ACCESS);
                assert_eq!(spec.access_after, ACCESS_NO_ACCESS);
            }
            other => panic!("expected narrowed WAR, got {other:?}"),
        }
        // Subsequent RAW still sees DIRTY_COMPUTE!
        match plan_barrier(all_shading_uav_to_cs_srv, opts, &dirty) {
            BarrierPlan::Global(spec) => {
                assert!(!spec.war_exec);
                assert_eq!(spec.sync_before, SYNC_COMPUTE_SHADING);
            }
            other => panic!("RAW after WAR must not be elided, got {other:?}"),
        }

        // 6. Consumer isolation: COMPUTE->COMPUTE sync did NOT clear DRAWS consumer!
        let all_shading_to_draws = Asked::from_scopes(&[buf(
            SYNC_ALL_SHADING,
            ACCESS_UNORDERED_ACCESS,
            SYNC_PIXEL_SHADING,
            ACCESS_SHADER_RESOURCE,
        )]);
        match plan_barrier(all_shading_to_draws, opts, &dirty) {
            BarrierPlan::Global(spec) => {
                assert_eq!(
                    spec.sync_before,
                    SYNC_COMPUTE_SHADING | SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING
                );
                assert_eq!(spec.sync_after, SYNC_PIXEL_SHADING);
            }
            other => panic!("DRAWS consumer must still see dirty writers, got {other:?}"),
        }

        // 7. Reset restores conservative INIT (cross-list safety invariant after reset).
        dirty.reset();
        assert_eq!(dirty.raw(), DirtyTracker::INIT);
        match plan_barrier(all_shading_uav_to_cs_srv, opts, &dirty) {
            BarrierPlan::Global(spec) => {
                assert_eq!(
                    spec.sync_before,
                    SYNC_COMPUTE_SHADING | SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING
                );
                assert!(!spec.narrowed_before);
            }
            other => panic!("expected un-narrowed barrier after reset, got {other:?}"),
        }
    }

    #[test]
    fn dirty_tracker_covers_all_command_types() {
        let dirty = DirtyTracker::new();
        let opts = OptFlags::ALL;

        // Drain initial ALL state with an ALL -> ALL barrier.
        let all_all = Asked::from_scopes(&[buf(
            SYNC_ALL,
            ACCESS_COMMON,
            SYNC_ALL,
            ACCESS_COMMON,
        )]);
        assert!(matches!(plan_barrier(all_all, opts, &dirty), BarrierPlan::Global(_)));

        // After draining everything, an ALL_SHADING barrier is elided.
        let all_uav_srv = Asked::from_scopes(&[buf(
            SYNC_ALL_SHADING,
            ACCESS_UNORDERED_ACCESS,
            SYNC_ALL_SHADING,
            ACCESS_SHADER_RESOURCE,
        )]);
        assert_eq!(
            plan_barrier(all_uav_srv, opts, &dirty),
            BarrierPlan::Skip { elided: true }
        );

        // Draw / ClearRTV / ClearDSV dirties DRAWS only -> ALL_SHADING narrows to VERTEX|PIXEL!
        dirty.mark(DIRTY_DRAWS, 0);
        match plan_barrier(all_uav_srv, opts, &dirty) {
            BarrierPlan::Global(spec) => {
                assert_eq!(spec.sync_before, SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING);
                assert!(spec.narrowed_before);
            }
            other => panic!("expected DRAWS-only narrowed barrier, got {other:?}"),
        }

        // ExecuteIndirect dirties INDIRECT read -> INDIRECT>UAV WAR is NOT elided!
        dirty.mark(DIRTY_DRAWS, DIRTY_DRAWS | DIRTY_INDIRECT);
        let ind_war = Asked::from_scopes(&[buf(
            SYNC_EXECUTE_INDIRECT,
            ACCESS_INDIRECT_ARGUMENT,
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
        )]);
        match plan_barrier(ind_war, opts, &dirty) {
            BarrierPlan::Global(spec) => {
                assert!(spec.war_exec);
                assert_eq!(spec.sync_before, SYNC_EXECUTE_INDIRECT);
                assert_eq!(spec.sync_after, SYNC_COMPUTE_SHADING);
                assert_eq!(spec.access_before, ACCESS_NO_ACCESS);
                assert_eq!(spec.access_after, ACCESS_NO_ACCESS);
            }
            other => panic!("expected INDIRECT WAR barrier, got {other:?}"),
        }
        // Back-to-back INDIRECT>UAV WAR with no ExecuteIndirect in between IS elided!
        assert_eq!(
            plan_barrier(ind_war, opts, &dirty),
            BarrierPlan::Skip { elided: true }
        );

        // CopyResource / CopyTextureRegion / Resolve dirties COPY -> COPY>SRV is NOT elided!
        let copy_raw = Asked::from_scopes(&[buf(
            SYNC_COPY,
            ACCESS_COPY_DEST,
            SYNC_COMPUTE_SHADING,
            ACCESS_SHADER_RESOURCE,
        )]);
        assert_eq!(
            plan_barrier(copy_raw, opts, &dirty),
            BarrierPlan::Skip { elided: true }
        );
        dirty.mark(DIRTY_COPY, DIRTY_COPY);
        match plan_barrier(copy_raw, opts, &dirty) {
            BarrierPlan::Global(spec) => {
                assert_eq!(spec.sync_before, SYNC_COPY);
                assert_eq!(spec.sync_after, SYNC_COMPUTE_SHADING);
                assert_eq!(spec.access_before, ACCESS_COPY_DEST);
                assert_eq!(spec.access_after, ACCESS_SHADER_RESOURCE);
            }
            other => panic!("expected COPY->COMPUTE barrier after copy, got {other:?}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn place_pre_copy_fresh_list_narrows_after_and_keeps_other_consumers_dirty() {
        let dirty = DirtyTracker::new();
        let opts = OptFlags::ALL;
        let b = plan_place_pre_copy(&dirty, true, opts)
            .expect("a fresh list must emit a pre-copy barrier");
        assert_eq!(b.SyncAfter, D3D12_BARRIER_SYNC_COPY);
        assert_eq!(
            b.AccessAfter,
            D3D12_BARRIER_ACCESS_COPY_SOURCE | D3D12_BARRIER_ACCESS_COPY_DEST
        );
        // The COPY pre-barrier must NOT have cleared the COMPUTE->PIXEL RAW dependency.
        let compute_to_pixel = Asked::from_scopes(&[buf(
            SYNC_COMPUTE_SHADING,
            ACCESS_UNORDERED_ACCESS,
            SYNC_PIXEL_SHADING,
            ACCESS_SHADER_RESOURCE,
        )]);
        assert_ne!(
            plan_barrier(compute_to_pixel, opts, &dirty),
            BarrierPlan::Skip { elided: true }
        );
    }

    #[cfg(windows)]
    #[test]
    fn place_pre_copy_elides_when_copy_clean() {
        let dirty = DirtyTracker::new();
        let opts = OptFlags::ALL;
        assert!(plan_place_pre_copy(&dirty, true, opts).is_some());
        // No intervening mark: the COPY consumer slots are now clean.
        assert!(plan_place_pre_copy(&dirty, true, opts).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn place_pre_copy_pure_war_vs_source_rar() {
        let dirty = DirtyTracker::new();
        let opts = OptFlags::ALL;
        // Clean the fresh tracker first.
        let _ = plan_place_pre_copy(&dirty, true, opts);
        assert!(plan_place_pre_copy(&dirty, true, opts).is_none());
        // Compute read only (WAR producer), no write.
        dirty.mark(0, DIRTY_COMPUTE);
        let b = plan_place_pre_copy(&dirty, true, opts).expect("WAR pre-copy barrier");
        assert_eq!(b.SyncBefore, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        assert_eq!(b.SyncAfter, D3D12_BARRIER_SYNC_COPY);
        assert_eq!(b.AccessBefore, D3D12_BARRIER_ACCESS_NO_ACCESS);
        assert_eq!(b.AccessAfter, D3D12_BARRIER_ACCESS_NO_ACCESS);
        // place_source (need_war = false): RAR is not a hazard -> elided.
        dirty.mark(0, DIRTY_COMPUTE);
        assert!(plan_place_pre_copy(&dirty, false, opts).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn place_post_copy_clears_buffer_consumers_preserves_rt_ds() {
        let dirty = DirtyTracker::new();
        let opts = OptFlags::ALL;
        // Simulate an earlier CopyTextureRegion.
        dirty.mark(DIRTY_COPY, DIRTY_COPY);
        let b = plan_place_post_copy(&dirty);
        assert_eq!(b.SyncBefore, D3D12_BARRIER_SYNC_COPY);
        assert_eq!(b.AccessBefore, D3D12_BARRIER_ACCESS_COPY_DEST);
        assert_eq!(
            b.SyncAfter.0
                & (D3D12_BARRIER_SYNC_RENDER_TARGET.0 | D3D12_BARRIER_SYNC_DEPTH_STENCIL.0),
            0
        );
        assert_eq!(
            b.AccessAfter.0
                & (D3D12_BARRIER_ACCESS_RENDER_TARGET.0
                    | D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ.0
                    | D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE.0),
            0
        );
        // COPY -> SHADER_RESOURCE (compute) is now elided.
        let copy_srv = Asked::from_scopes(&[buf(
            SYNC_COPY,
            ACCESS_COPY_DEST,
            SYNC_COMPUTE_SHADING,
            ACCESS_SHADER_RESOURCE,
        )]);
        assert_eq!(
            plan_barrier(copy_srv, opts, &dirty),
            BarrierPlan::Skip { elided: true }
        );
        // COPY -> RENDER_TARGET is NOT elided (the draw-UAV / RT consumer slot is preserved).
        let copy_rt = Asked::from_scopes(&[buf(
            SYNC_COPY,
            ACCESS_COPY_DEST,
            SYNC_RENDER_TARGET,
            ACCESS_RENDER_TARGET,
        )]);
        assert_ne!(
            plan_barrier(copy_rt, opts, &dirty),
            BarrierPlan::Skip { elided: true }
        );
    }

    #[test]
    fn place_opt_flag_mask_parsing() {
        assert_eq!(OptFlags::parse_mask("war,narrow,dirty,join").place, false);
        assert_eq!(
            OptFlags::parse_mask("war,narrow,dirty,join,place").place,
            true
        );
        assert_eq!(OptFlags::parse_mask("place").place, true);
        assert_eq!(OptFlags::parse_mask("all").place, true);
        assert_eq!(OptFlags::ALL.place, true);
        assert_eq!(OptFlags::NONE.place, false);
    }
}
