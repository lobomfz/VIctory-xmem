//! Semantic GPU Memory (SGM): lossless FOR8/FOR16 GPU upload compression.
//!
//! Compresses eligible contiguous dirty buffer ranges (>= 64 KiB) directly
//! into submission-owned upload memory (`host::send`) using Frame-of-Reference
//! 8-bit (`FOR8`) or 16-bit (`FOR16`) per-1 KiB-block encoding, and
//! reconstructs the exact uncompressed bytes into GPU VRAM via compute shader
//! (`DECOMPRESS_FOR8_CS` / `DECOMPRESS_FOR16_CS`) inside `Own::record`.
//!
//! Safety & fallback guarantees:
//! - Reads only the disjoint dirty `[from, to)` sub-ranges already owned by
//!   `send::take`; never scans non-dirty adjacent `Shadow` memory or retains
//!   stale references across submissions.
//! - Fast 8-block early-out falls back immediately to raw `CopyBufferRegion`
//!   whenever any 1 KiB block span exceeds `0xFFFF` (`< 2 us` on random/float
//!   data).
//! - Any sub-block prefix/tail, unaligned range, tiny range (< 64 KiB), or
//!   pipeline-unavailable case stays on the exact raw copy/scatter path.
//! - Enabled by default; disable at runtime via `VICTORY_SGM_COMPRESSION=0`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{Host, compile, name};

/// 32-bit words per compression block (1024 bytes).
pub(crate) const BLOCK_WORDS: usize = 256;
/// Bytes per compression block.
pub(crate) const BLOCK_BYTES: usize = BLOCK_WORDS * 4;
/// Minimum aligned range size considered for FOR8/FOR16 upload compression.
pub(crate) const MIN_COMPRESS_BYTES: usize = 64 << 10;
/// Number of blocks processed per parallel worker chunk (256 KiB logical).
const CHUNK_BLOCKS: usize = 256;

/// Runtime switch (`VICTORY_SGM_COMPRESSION=0|false|off` disables compression).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_SGM_COMPRESSION").ok().is_none_or(|v| {
            let v = v.trim();
            !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off"))
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
    Raw,
    For8,
    For16,
}

pub(crate) struct PreparedUpload {
    pub codec: Codec,
    pub bases: Vec<u32>,
    pub blocks: usize,
    pub bases_bytes: usize,
    pub payload_bytes: usize,
}

impl PreparedUpload {
    #[inline]
    pub(crate) fn total_aligned_bytes(&self) -> u64 {
        (self.bases_bytes as u64).next_multiple_of(16)
            + (self.payload_bytes as u64).next_multiple_of(16)
    }
}

/// Production telemetry:
/// `[0] compressed_runs`, `[1] for8_runs`, `[2] for16_runs`,
/// `[3] raw_fallbacks`, `[4] logical_bytes`, `[5] physical_bytes`.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(crate) fn record_stats(codec: Codec, logical_bytes: u64, physical_bytes: u64) {
    match codec {
        Codec::Raw => {
            STATS[3].fetch_add(1, Ordering::Relaxed);
        }
        Codec::For8 => {
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[1].fetch_add(1, Ordering::Relaxed);
            STATS[4].fetch_add(logical_bytes, Ordering::Relaxed);
            STATS[5].fetch_add(physical_bytes, Ordering::Relaxed);
        }
        Codec::For16 => {
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[2].fetch_add(1, Ordering::Relaxed);
            STATS[4].fetch_add(logical_bytes, Ordering::Relaxed);
            STATS[5].fetch_add(physical_bytes, Ordering::Relaxed);
        }
    }
}

#[allow(dead_code)]
pub(crate) fn stats_snapshot() -> [u64; 6] {
    STATS.each_ref().map(|a| a.load(Ordering::Relaxed))
}

#[inline]
fn block_minmax(block: &[u8]) -> (u32, u32) {
    debug_assert_eq!(block.len(), BLOCK_BYTES);
    let mut mins = [u32::MAX; 8];
    let mut maxs = [0u32; 8];
    for g in block.chunks_exact(32) {
        for lane in 0..8 {
            let w = u32::from_le_bytes([
                g[lane * 4],
                g[lane * 4 + 1],
                g[lane * 4 + 2],
                g[lane * 4 + 3],
            ]);
            mins[lane] = mins[lane].min(w);
            maxs[lane] = maxs[lane].max(w);
        }
    }
    let min_w = mins.into_iter().min().unwrap_or(0);
    let max_w = maxs.into_iter().max().unwrap_or(0);
    (min_w, max_w)
}

/// Analyzes an exact 1 KiB-aligned dirty byte range (`>= MIN_COMPRESS_BYTES`)
/// and prepares block `bases` and codec selection (`For8` or `For16`), or
/// returns `None` to fall back to `Codec::Raw`.
pub(crate) fn analyze_for_upload(bytes: &[u8]) -> Option<PreparedUpload> {
    let logical_bytes = bytes.len();
    if logical_bytes < MIN_COMPRESS_BYTES || !logical_bytes.is_multiple_of(BLOCK_BYTES) {
        return None;
    }
    let blocks = logical_bytes / BLOCK_BYTES;

    // Fast 8-sample probe to reject high-entropy/float/random buffers before scanning.
    let stride = (blocks / 8).max(1);
    let mut probe_b = 0usize;
    while probe_b < blocks {
        let off = probe_b * BLOCK_BYTES;
        let block = &bytes[off..off + BLOCK_BYTES];
        // Any two words farther apart than the codec limit prove raw fallback.
        // Most random blocks can be rejected without a full min/max scan.
        let first = u32::from_le_bytes(block[..4].try_into().unwrap());
        for word in block[4..16].chunks_exact(4) {
            if first.abs_diff(u32::from_le_bytes(word.try_into().unwrap())) > 0xFFFF {
                return None;
            }
        }
        let (min_w, max_w) = block_minmax(block);
        if max_w - min_w > 0xFFFF {
            return None;
        }
        probe_b += stride;
    }

    let mut bases = vec![0u32; blocks];
    let abort = AtomicBool::new(false);
    let max_span = AtomicU32::new(0);

    if blocks < 512 {
        let mut local_max = 0u32;
        for (b, block) in bytes.chunks_exact(BLOCK_BYTES).enumerate() {
            let (min_w, max_w) = block_minmax(block);
            let span = max_w - min_w;
            if span > 0xFFFF {
                return None;
            }
            bases[b] = min_w;
            local_max = local_max.max(span);
        }
        max_span.store(local_max, Ordering::Relaxed);
    } else {
        let chunks = blocks.div_ceil(CHUNK_BLOCKS);
        let src_ptr = bytes.as_ptr() as usize;
        let bases_ptr = bases.as_mut_ptr() as usize;
        crate::jobs::each_under(chunks, &|chunk_idx| {
            if abort.load(Ordering::Relaxed) {
                return;
            }
            let b_start = chunk_idx * CHUNK_BLOCKS;
            let b_end = (b_start + CHUNK_BLOCKS).min(blocks);
            let mut local_max = 0u32;
            for b in b_start..b_end {
                // SAFETY: `b * BLOCK_BYTES .. (b + 1) * BLOCK_BYTES` lies inside `bytes`,
                // and `bases[b]` is exclusively assigned to `chunk_idx`.
                let block = unsafe {
                    std::slice::from_raw_parts(
                        (src_ptr as *const u8).add(b * BLOCK_BYTES),
                        BLOCK_BYTES,
                    )
                };
                let (min_w, max_w) = block_minmax(block);
                let span = max_w - min_w;
                if span > 0xFFFF {
                    abort.store(true, Ordering::Relaxed);
                    return;
                }
                unsafe { *(bases_ptr as *mut u32).add(b) = min_w };
                local_max = local_max.max(span);
            }
            max_span.fetch_max(local_max, Ordering::Relaxed);
        });
        if abort.load(Ordering::Relaxed) {
            return None;
        }
    }

    let codec = if max_span.load(Ordering::Relaxed) <= 0xFF {
        Codec::For8
    } else {
        Codec::For16
    };
    let bases_bytes = blocks * 4;
    let payload_bytes = match codec {
        Codec::For8 => blocks * (BLOCK_WORDS),      // 256 B / block
        Codec::For16 => blocks * (BLOCK_WORDS * 2), // 512 B / block
        Codec::Raw => unreachable!(),
    };
    Some(PreparedUpload {
        codec,
        bases,
        blocks,
        bases_bytes,
        payload_bytes,
    })
}

#[inline]
unsafe fn pack_block_for8(block: &[u8], base: u32, dst: *mut u8) {
    let mut buf = [0u32; BLOCK_WORDS / 4];
    for (out, pack4) in buf.iter_mut().zip(block.chunks_exact(16)) {
        let d0 = u32::from_le_bytes([pack4[0], pack4[1], pack4[2], pack4[3]]) - base;
        let d1 = u32::from_le_bytes([pack4[4], pack4[5], pack4[6], pack4[7]]) - base;
        let d2 = u32::from_le_bytes([pack4[8], pack4[9], pack4[10], pack4[11]]) - base;
        let d3 = u32::from_le_bytes([pack4[12], pack4[13], pack4[14], pack4[15]]) - base;
        debug_assert!(d0 <= 0xFF && d1 <= 0xFF && d2 <= 0xFF && d3 <= 0xFF);
        *out = d0 | (d1 << 8) | (d2 << 16) | (d3 << 24);
    }
    // Contiguous copy favors write-combining upload heaps.
    unsafe {
        std::ptr::copy_nonoverlapping(buf.as_ptr().cast::<u8>(), dst, BLOCK_WORDS);
    }
}

#[inline]
unsafe fn pack_block_for16(block: &[u8], base: u32, dst: *mut u8) {
    let mut buf = [0u32; BLOCK_WORDS / 2];
    for (out, pack2) in buf.iter_mut().zip(block.chunks_exact(8)) {
        let d0 = u32::from_le_bytes([pack2[0], pack2[1], pack2[2], pack2[3]]) - base;
        let d1 = u32::from_le_bytes([pack2[4], pack2[5], pack2[6], pack2[7]]) - base;
        debug_assert!(d0 <= 0xFFFF && d1 <= 0xFFFF);
        *out = d0 | (d1 << 16);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(buf.as_ptr().cast::<u8>(), dst, BLOCK_WORDS * 2);
    }
}

/// Packs `prepared.bases` into `dst_bases` and encodes delta `payload` directly
/// from `src` into `dst_payload`.
///
/// # Safety
/// - `src.len() == prepared.blocks * BLOCK_BYTES`.
/// - `dst_bases` must be valid for non-overlapping writes of `prepared.bases_bytes`.
/// - `dst_payload` must be valid for non-overlapping writes of `prepared.payload_bytes`.
pub(crate) unsafe fn pack_into_upload(
    src: &[u8],
    prepared: &PreparedUpload,
    dst_bases: *mut u8,
    dst_payload: *mut u8,
) {
    debug_assert_eq!(src.len(), prepared.blocks * BLOCK_BYTES);
    unsafe {
        std::ptr::copy_nonoverlapping(
            prepared.bases.as_ptr().cast::<u8>(),
            dst_bases,
            prepared.bases_bytes,
        );
    }
    let payload_stride = match prepared.codec {
        Codec::For8 => BLOCK_WORDS,
        Codec::For16 => BLOCK_WORDS * 2,
        Codec::Raw => unreachable!(),
    };

    if prepared.blocks < 512 {
        for b in 0..prepared.blocks {
            let block = &src[b * BLOCK_BYTES..(b + 1) * BLOCK_BYTES];
            let base = prepared.bases[b];
            unsafe {
                let dst = dst_payload.add(b * payload_stride);
                match prepared.codec {
                    Codec::For8 => pack_block_for8(block, base, dst),
                    Codec::For16 => pack_block_for16(block, base, dst),
                    Codec::Raw => unreachable!(),
                }
            }
        }
        return;
    }

    let chunks = prepared.blocks.div_ceil(CHUNK_BLOCKS);
    let src_ptr = src.as_ptr() as usize;
    let bases_ptr = prepared.bases.as_ptr() as usize;
    let dst_ptr = dst_payload as usize;
    let codec = prepared.codec;
    let blocks = prepared.blocks;
    crate::jobs::each_under(chunks, &|chunk_idx| {
        let b_start = chunk_idx * CHUNK_BLOCKS;
        let b_end = (b_start + CHUNK_BLOCKS).min(blocks);
        for b in b_start..b_end {
            // SAFETY: each worker handles a disjoint block range inside valid buffers.
            unsafe {
                let block = std::slice::from_raw_parts(
                    (src_ptr as *const u8).add(b * BLOCK_BYTES),
                    BLOCK_BYTES,
                );
                let base = *(bases_ptr as *const u32).add(b);
                let dst = (dst_ptr as *mut u8).add(b * payload_stride);
                match codec {
                    Codec::For8 => pack_block_for8(block, base, dst),
                    Codec::For16 => pack_block_for16(block, base, dst),
                    Codec::Raw => unreachable!(),
                }
            }
        }
    });
}

const DECOMPRESS_FOR8_CS: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), UAV(u0)"
cbuffer Args : register(b0) { uint dst_off; uint bases_off; uint payload_off; uint blocks; };
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint tid : SV_GroupIndex, uint3 gid : SV_GroupID) {
    uint block = gid.x;
    if (block >= blocks) return;
    uint base = src.Load(bases_off + block * 4u);
    uint p = src.Load(payload_off + block * 256u + tid * 4u);
    uint4 vals = uint4(
        base + (p & 0xFFu),
        base + ((p >> 8) & 0xFFu),
        base + ((p >> 16) & 0xFFu),
        base + ((p >> 24) & 0xFFu)
    );
    dst.Store4(dst_off + block * 1024u + tid * 16u, vals);
}
"#;

const DECOMPRESS_FOR16_CS: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), UAV(u0)"
cbuffer Args : register(b0) { uint dst_off; uint bases_off; uint payload_off; uint blocks; };
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint tid : SV_GroupIndex, uint3 gid : SV_GroupID) {
    uint block = gid.x;
    if (block >= blocks) return;
    uint base = src.Load(bases_off + block * 4u);
    uint2 p = src.Load2(payload_off + block * 512u + tid * 8u);
    uint4 vals = uint4(
        base + (p.x & 0xFFFFu),
        base + ((p.x >> 16) & 0xFFFFu),
        base + (p.y & 0xFFFFu),
        base + ((p.y >> 16) & 0xFFFFu)
    );
    dst.Store4(dst_off + block * 1024u + tid * 16u, vals);
}
"#;

pub(crate) struct Pipeline {
    pub root: ID3D12RootSignature,
    pub pso: ID3D12PipelineState,
}

pub(crate) struct DecompressPipelines {
    pub for8: Pipeline,
    pub for16: Pipeline,
}

fn compile_pipe(host: &Host, src: &str, label: &str) -> Option<Pipeline> {
    let code = compile(src, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
    // SAFETY: valid bytecode and root signature embedded inside it.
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

/// Returns cached compute pipelines used by `host::send` to decompress
/// FOR8/FOR16 runs into card VRAM.
pub(crate) fn decompress_pipelines(host: &Host) -> Option<&'static DecompressPipelines> {
    static PIPES: OnceLock<Option<DecompressPipelines>> = OnceLock::new();
    PIPES
        .get_or_init(|| {
            Some(DecompressPipelines {
                for8: compile_pipe(host, DECOMPRESS_FOR8_CS, "sgm: decompress for8")?,
                for16: compile_pipe(host, DECOMPRESS_FOR16_CS, "sgm: decompress for16")?,
            })
        })
        .as_ref()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DispatchChunk {
    dst_off: u32,
    bases_off: u32,
    payload_off: u32,
    blocks: u32,
}

fn plan_dispatch_chunks(
    codec: Codec,
    mut dst_off: u32,
    mut bases_off: u32,
    mut payload_off: u32,
    blocks: u32,
) -> Vec<DispatchChunk> {
    let payload_stride = match codec {
        Codec::For8 => BLOCK_WORDS as u32,
        Codec::For16 => (BLOCK_WORDS * 2) as u32,
        Codec::Raw => unreachable!(),
    };
    const MAX_GROUPS: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
    let mut out = Vec::with_capacity((blocks as usize).div_ceil(MAX_GROUPS as usize).max(1));
    let mut left = blocks;
    while left > 0 {
        let n = left.min(MAX_GROUPS);
        out.push(DispatchChunk {
            dst_off,
            bases_off,
            payload_off,
            blocks: n,
        });
        left -= n;
        if left > 0 {
            dst_off += n * BLOCK_BYTES as u32;
            bases_off += n * 4;
            payload_off += n * payload_stride;
        }
    }
    out
}

/// Dispatches GPU decompression for one compressed upload run into `dst_gpu`.
///
/// # Safety
/// - `list` must be open.
/// - `src_gpu` (`SRV`) and `dst_gpu` (`UAV`, already in `UNORDERED_ACCESS` / `COMMON`)
///   must reference live GPU buffers covering `[bases_off, ...]`, `[payload_off, ...]`,
///   and `[dst_off, dst_off + blocks * BLOCK_BYTES)`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn dispatch_decompress(
    list: &ID3D12GraphicsCommandList,
    pipes: &DecompressPipelines,
    codec: Codec,
    src_gpu: u64,
    dst_gpu: u64,
    dst_off: u32,
    bases_off: u32,
    payload_off: u32,
    blocks: u32,
) {
    let pipe = match codec {
        Codec::For8 => &pipes.for8,
        Codec::For16 => &pipes.for16,
        Codec::Raw => unreachable!(),
    };
    let chunks = plan_dispatch_chunks(codec, dst_off, bases_off, payload_off, blocks);
    unsafe {
        list.SetComputeRootSignature(&pipe.root);
        list.SetPipelineState(&pipe.pso);
        list.SetComputeRootShaderResourceView(1, src_gpu);
        list.SetComputeRootUnorderedAccessView(2, dst_gpu);
        for c in chunks {
            let args = [c.dst_off, c.bases_off, c.payload_off, c.blocks];
            list.SetComputeRoot32BitConstants(0, 4, args.as_ptr().cast(), 0);
            list.Dispatch(c.blocks, 1, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    use crate::host::{host, transition};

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

    fn decode_prepared(prepared: &PreparedUpload, bases: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; prepared.blocks * BLOCK_BYTES];
        match prepared.codec {
            Codec::For8 => {
                for b in 0..prepared.blocks {
                    let base = u32::from_le_bytes(bases[b * 4..b * 4 + 4].try_into().unwrap());
                    let packs = &payload[b * BLOCK_WORDS..(b + 1) * BLOCK_WORDS];
                    let dst_block = &mut out[b * BLOCK_BYTES..(b + 1) * BLOCK_BYTES];
                    for (pack_idx, p_bytes) in packs.chunks_exact(4).enumerate() {
                        let p = u32::from_le_bytes(p_bytes.try_into().unwrap());
                        for lane in 0..4 {
                            let val = base.wrapping_add((p >> (lane * 8)) & 0xFF);
                            let w_off = (pack_idx * 4 + lane) * 4;
                            dst_block[w_off..w_off + 4].copy_from_slice(&val.to_le_bytes());
                        }
                    }
                }
            }
            Codec::For16 => {
                for b in 0..prepared.blocks {
                    let base = u32::from_le_bytes(bases[b * 4..b * 4 + 4].try_into().unwrap());
                    let packs = &payload[b * (BLOCK_WORDS * 2)..(b + 1) * (BLOCK_WORDS * 2)];
                    let dst_block = &mut out[b * BLOCK_BYTES..(b + 1) * BLOCK_BYTES];
                    for (pack_idx, p_bytes) in packs.chunks_exact(4).enumerate() {
                        let p = u32::from_le_bytes(p_bytes.try_into().unwrap());
                        for lane in 0..2 {
                            let val = base.wrapping_add((p >> (lane * 16)) & 0xFFFF);
                            let w_off = (pack_idx * 2 + lane) * 4;
                            dst_block[w_off..w_off + 4].copy_from_slice(&val.to_le_bytes());
                        }
                    }
                }
            }
            Codec::Raw => unreachable!(),
        }
        out
    }

    fn make_readback(host: &Host, bytes: u64) -> ID3D12Resource {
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
    }

    #[test]
    fn analyze_and_pack_for8_for16_roundtrip_including_u32_edges() {
        for blocks in [256usize, 600usize] {
            let for8_data = make_pattern(blocks * BLOCK_BYTES, 255, 0xFFFF_FF00);
            let p8 = analyze_for_upload(&for8_data).expect("FOR8 eligible");
            assert_eq!(p8.codec, Codec::For8);
            assert_eq!(p8.blocks, blocks);
            let mut b8 = vec![0u8; p8.bases_bytes];
            let mut y8 = vec![0u8; p8.payload_bytes];
            unsafe { pack_into_upload(&for8_data, &p8, b8.as_mut_ptr(), y8.as_mut_ptr()) };
            assert_eq!(decode_prepared(&p8, &b8, &y8), for8_data);

            let mut for16_data = make_pattern(blocks * BLOCK_BYTES, 65_535, 0xFFFF_0000);
            for16_data[0..4].copy_from_slice(&0xFFFF_0000u32.to_le_bytes());
            for16_data[BLOCK_BYTES - 4..BLOCK_BYTES]
                .copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            let p16 = analyze_for_upload(&for16_data).expect("FOR16 eligible");
            assert_eq!(p16.codec, Codec::For16);
            assert_eq!(p16.blocks, blocks);
            let mut b16 = vec![0u8; p16.bases_bytes];
            let mut y16 = vec![0u8; p16.payload_bytes];
            unsafe { pack_into_upload(&for16_data, &p16, b16.as_mut_ptr(), y16.as_mut_ptr()) };
            assert_eq!(decode_prepared(&p16, &b16, &y16), for16_data);
        }

        // Wrapping across u32::MAX (0xFFFF_FFFF -> 0) safely falls back to Raw.
        let mut wrapped = vec![0u8; 64 << 10];
        wrapped[0..4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        assert!(analyze_for_upload(&wrapped).is_none());
    }

    #[test]
    fn early_out_rejects_random_small_and_unaligned_lengths() {
        let random_buf = make_random(600 * BLOCK_BYTES, 0xCAFE_BABE_1234_5678);
        assert!(analyze_for_upload(&random_buf).is_none());

        // Eligible blocks early, single incompressible block past probe still aborts to Raw.
        let mut late_bad = make_pattern(600 * BLOCK_BYTES, 15, 100);
        let bad_off = 550 * BLOCK_BYTES;
        late_bad[bad_off..bad_off + 4].copy_from_slice(&0u32.to_le_bytes());
        late_bad[bad_off + 4..bad_off + 8].copy_from_slice(&0x0010_0000u32.to_le_bytes());
        assert!(analyze_for_upload(&late_bad).is_none());

        let too_small = make_pattern(32 << 10, 15, 100);
        assert!(analyze_for_upload(&too_small).is_none());
        let unaligned = vec![0u8; (64 << 10) + 4];
        assert!(analyze_for_upload(&unaligned).is_none());
    }

    #[test]
    fn dispatch_chunking_handles_more_than_65535_blocks() {
        let chunks = plan_dispatch_chunks(Codec::For8, 4096, 16, 1024, 65_536);
        assert_eq!(chunks.len(), 2);
        assert_eq!(
            chunks[0],
            DispatchChunk {
                dst_off: 4096,
                bases_off: 16,
                payload_off: 1024,
                blocks: 65_535,
            }
        );
        assert_eq!(
            chunks[1],
            DispatchChunk {
                dst_off: 4096 + 65_535 * 1024,
                bases_off: 16 + 65_535 * 4,
                payload_off: 1024 + 65_535 * 256,
                blocks: 1,
            }
        );
    }

    #[test]
    fn production_send_path_for8_for16_mixed_tail_and_pairs_bit_exact() {
        let Some(host) = host() else { return };
        if decompress_pipelines(host).is_none() {
            return;
        }

        const TOTAL_BYTES: usize = 2 << 20;
        let shadow = crate::shadow::test_two_sided(TOTAL_BYTES as u64).unwrap();
        let rb = make_readback(host, TOTAL_BYTES as u64);

        let mut expected = vec![0x5Au8; TOTAL_BYTES];
        // Pre-seed card VRAM and staging identically with sentinel 0x5A so
        // untouched gaps prove compressed writes never clobber neighbors.
        let (seed_up, seed_ptr) = host.upload_buffer(TOTAL_BYTES as u64).unwrap();
        unsafe {
            std::ptr::copy_nonoverlapping(expected.as_ptr(), seed_ptr, TOTAL_BYTES);
            let list = host.new_list().unwrap();
            list.list
                .CopyBufferRegion(&shadow.buffer, 0, &seed_up, 0, TOTAL_BYTES as u64);
            list.list.ResourceBarrier(&[transition(
                &shadow.buffer,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
            list.close();
            host.execute(&[&list]);
        }

        // Layout inside `shadow`:
        // 1) [4 .. 4 + 256 KiB + 37): unaligned start (4), FOR8 u32 edge, + 37B tail
        // 2) [512 KiB + 16 .. 512 KiB + 16 + 512 KiB): 16B-aligned FOR16 u32 edge (512 blocks)
        // 3) [1152 KiB .. 1280 KiB): 128 KiB random incompressible fallback to Raw
        // 4) [1400 KiB .. 1400 KiB + 64): short SCATTER pairs range
        let for8_start = 4usize;
        let prefix_bytes: [u8; 12] = core::array::from_fn(|i| 0xC0u8.wrapping_add(i as u8));
        let for8_body = make_pattern(256 << 10, 255, 0xFFFF_FF00);
        let tail_bytes: [u8; 37] =
            core::array::from_fn(|i| (i as u8).wrapping_mul(13).wrapping_add(7));
        expected[for8_start..for8_start + 12].copy_from_slice(&prefix_bytes);
        expected[16..16 + for8_body.len()].copy_from_slice(&for8_body);
        let tail_start = 16 + for8_body.len();
        expected[tail_start..tail_start + tail_bytes.len()].copy_from_slice(&tail_bytes);
        let range1 = (for8_start, tail_start + tail_bytes.len());

        let for16_start = (512 << 10) + 16;
        let mut for16_body = make_pattern(512 << 10, 65_535, 0xFFFF_0000);
        for16_body[0..4].copy_from_slice(&0xFFFF_0000u32.to_le_bytes());
        for16_body[BLOCK_BYTES - 4..BLOCK_BYTES].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let range2 = (for16_start, for16_start + for16_body.len());
        expected[range2.0..range2.1].copy_from_slice(&for16_body);

        let rand_start = 1152 << 10;
        let rand_body = make_random(128 << 10, 0x9988_7766_5544_3322);
        let range3 = (rand_start, rand_start + rand_body.len());
        expected[range3.0..range3.1].copy_from_slice(&rand_body);

        let pair_start = 1400 << 10;
        let pair_body: [u8; 64] = core::array::from_fn(|i| 0xA0u8 ^ (i as u8));
        let range4 = (pair_start, pair_start + pair_body.len());
        expected[range4.0..range4.1].copy_from_slice(&pair_body);

        unsafe {
            std::ptr::copy_nonoverlapping(
                expected.as_ptr(),
                shadow.card_data().cast_mut(),
                TOTAL_BYTES,
            );
        }

        let dirty = vec![(Arc::clone(&shadow), vec![range1, range2, range3, range4])];
        let raw_bytes: usize = dirty[0].1.iter().map(|&(a, b)| b - a).sum();
        let own = crate::host::send::take_with_compression(host, &dirty, true)
            .expect("compressed send take");
        assert_eq!(own.compressed_runs(), 2, "FOR8 + FOR16 must both compress");
        assert!(
            own.upload_bytes() < (raw_bytes as u64 * 55) / 100,
            "upload bytes {} must shrink substantially below raw {}",
            own.upload_bytes(),
            raw_bytes
        );

        eprintln!("[sgm-test] step own.record");
        let list = host.new_list().unwrap();
        unsafe { own.record(host, &list.list, &dirty) };
        eprintln!("[sgm-test] step list.close");
        list.close();
        eprintln!("[sgm-test] step host.execute");
        host.execute(&[&list]);
        list.reset();
        eprintln!("[sgm-test] step give_back");
        crate::host::send::give_back(own.memory());

        eprintln!("[sgm-test] step rb_list.execute");
        let rb_list = host.new_list().unwrap();
        unsafe {
            rb_list
                .list
                .CopyBufferRegion(&rb, 0, &shadow.buffer, 0, TOTAL_BYTES as u64);
        }
        rb_list.close();
        host.execute(&[&rb_list]);
        rb_list.reset();
        unsafe { host.device.GetDeviceRemovedReason().unwrap() };

        eprintln!("[sgm-test] step rb.Map");
        unsafe {
            let mut ptr = std::ptr::null_mut();
            rb.Map(0, None, Some(&mut ptr)).unwrap();
            assert!(!ptr.is_null());
            let actual = std::slice::from_raw_parts(ptr.cast::<u8>(), TOTAL_BYTES);
            assert_eq!(
                actual,
                expected.as_slice(),
                "production send::take + Own::record GPU output must match staging bit-for-bit"
            );
            rb.Unmap(0, None);
        }
        // Reuse the same destination with new bytes, then force raw fallback.
        // Full readback proves old generations and adjacent ranges are not reused.
        for (next, expected_runs) in [
            (make_pattern(for8_body.len(), 251, 0x1234_5678), 1),
            (make_random(for8_body.len(), 0x7654_3210_ABCDEF01), 0),
        ] {
            expected[16..tail_start].copy_from_slice(&next);
            unsafe {
                std::ptr::copy_nonoverlapping(
                    next.as_ptr(), shadow.card_data().cast_mut().add(16), next.len(),
                );
            }
            let changed = vec![(Arc::clone(&shadow), vec![(16, tail_start)])];
            let own = crate::host::send::take_with_compression(host, &changed, true)
                .expect("changed generation send");
            assert_eq!(own.compressed_runs(), expected_runs);
            unsafe { own.record(host, &list.list, &changed) };
            list.close();
            host.execute(&[&list]);
            list.reset();
            crate::host::send::give_back(own.memory());
            unsafe {
                rb_list.list.CopyBufferRegion(&rb, 0, &shadow.buffer, 0, TOTAL_BYTES as u64);
            }
            rb_list.close();
            host.execute(&[&rb_list]);
            rb_list.reset();
            unsafe {
                host.device.GetDeviceRemovedReason().unwrap();
                let mut ptr = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).unwrap();
                assert!(!ptr.is_null());
                let actual = std::slice::from_raw_parts(ptr.cast::<u8>(), TOTAL_BYTES);
                assert_eq!(actual, expected.as_slice(), "changed generation mismatch");
                rb.Unmap(0, None);
            }
        }
        eprintln!("[sgm-test] step done");
    }

    #[ignore]
    #[test]
    fn semantic_gpu_memory_lossless_compression_physical_ab_exact() {
        let Some(host) = host() else {
            panic!("host GPU unavailable");
        };
        assert!(
            decompress_pipelines(host).is_some(),
            "production decompress pipelines must compile on physical GPU"
        );

        const FOR_LOGICAL: usize = 64 << 20; // 65,536 blocks (>65,535 Dispatch chunk test)
        const CTRL_LOGICAL: usize = 16 << 20;

        let for8_src = make_pattern(FOR_LOGICAL, 250, 0xFFFF_FF11);
        let for16_src = make_pattern(FOR_LOGICAL, 60_000, 0xFFFF_4321);
        let ctrl_src = make_random(CTRL_LOGICAL, 0x1357_2468_9ABC_DEF0);

        let sh8 = crate::shadow::test_two_sided(FOR_LOGICAL as u64).unwrap();
        let sh16 = crate::shadow::test_two_sided(FOR_LOGICAL as u64).unwrap();
        let sh_ctrl = crate::shadow::test_two_sided(CTRL_LOGICAL as u64).unwrap();
        unsafe {
            std::ptr::copy_nonoverlapping(for8_src.as_ptr(), sh8.card_data().cast_mut(), FOR_LOGICAL);
            std::ptr::copy_nonoverlapping(
                for16_src.as_ptr(),
                sh16.card_data().cast_mut(),
                FOR_LOGICAL,
            );
            std::ptr::copy_nonoverlapping(
                ctrl_src.as_ptr(),
                sh_ctrl.card_data().cast_mut(),
                CTRL_LOGICAL,
            );
        }

        let d8 = vec![(Arc::clone(&sh8), vec![(0usize, FOR_LOGICAL)])];
        let d16 = vec![(Arc::clone(&sh16), vec![(0usize, FOR_LOGICAL)])];
        let d_ctrl = vec![(Arc::clone(&sh_ctrl), vec![(0usize, CTRL_LOGICAL)])];

        let rb8 = make_readback(host, FOR_LOGICAL as u64);
        let rb16 = make_readback(host, FOR_LOGICAL as u64);
        let rb_ctrl = make_readback(host, CTRL_LOGICAL as u64);
        let list = host.new_list().unwrap();

        let run_one = |dirty: &[(Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)], compress: bool| -> (u128, u64, usize) {
            let started = std::time::Instant::now();
            let own = crate::host::send::take_with_compression(host, dirty, compress)
                .expect("send::take");
            let up_bytes = own.upload_bytes();
            let comp_runs = own.compressed_runs();
            unsafe { own.record(host, &list.list, dirty) };
            list.close();
            host.execute(&[&list]);
            list.reset();
            crate::host::send::give_back(own.memory());
            (started.elapsed().as_nanos(), up_bytes, comp_runs)
        };

        // 1. Exact bit-for-bit verification of production compressed uploads on physical GPU.
        let (_, f8_up, f8_runs) = run_one(&d8, true);
        let (_, f16_up, f16_runs) = run_one(&d16, true);
        let (_, ctrl_up, ctrl_runs) = run_one(&d_ctrl, true);
        assert_eq!(f8_runs, 1);
        assert_eq!(f16_runs, 1);
        assert_eq!(ctrl_runs, 0);
        assert!(f8_up < (20 << 20), "FOR8 upload bytes too large: {f8_up}");
        assert!(f16_up < (36 << 20), "FOR16 upload bytes too large: {f16_up}");
        assert_eq!(ctrl_up, CTRL_LOGICAL as u64);

        let check_outputs = || {
            unsafe {
                list.list.CopyBufferRegion(&rb8, 0, &sh8.buffer, 0, FOR_LOGICAL as u64);
                list.list.CopyBufferRegion(&rb16, 0, &sh16.buffer, 0, FOR_LOGICAL as u64);
                list.list.CopyBufferRegion(&rb_ctrl, 0, &sh_ctrl.buffer, 0, CTRL_LOGICAL as u64);
            }
            list.close();
            host.execute(&[&list]);
            list.reset();
            unsafe { host.device.GetDeviceRemovedReason().unwrap() };
            for (rb, expected, tag) in [
                (&rb8, &for8_src, "FOR8-64MiB"),
                (&rb16, &for16_src, "FOR16-64MiB"),
                (&rb_ctrl, &ctrl_src, "RAW-16MiB"),
            ] {
                unsafe {
                    let mut ptr = std::ptr::null_mut();
                    rb.Map(0, None, Some(&mut ptr)).unwrap();
                    assert!(!ptr.is_null());
                    let actual = std::slice::from_raw_parts(ptr.cast::<u8>(), expected.len());
                    assert_eq!(actual, expected.as_slice(), "{tag} physical GPU mismatch");
                    rb.Unmap(0, None);
                }
            }
        };
        check_outputs();
        for (dirty, bytes) in [(&d8, FOR_LOGICAL), (&d16, FOR_LOGICAL), (&d_ctrl, CTRL_LOGICAL)] {
            let (_, upload, runs) = run_one(dirty, false);
            assert_eq!(runs, 0);
            assert_eq!(upload, bytes as u64);
        }
        check_outputs();

        // Also run mixed unaligned prefix + tail + random + SCATTER pairs on physical GPU.
        production_send_path_for8_for16_mixed_tail_and_pairs_bit_exact();

        println!(
            "SGM_COMPRESSION_UPLOAD logical_bytes={} for8_upload_bytes={} for16_upload_bytes={} raw_control_bytes={}",
            FOR_LOGICAL, f8_up, f16_up, ctrl_up
        );
        println!("SGM_COMPRESSION_EXACT exact=1 mixed_ok=1 raw_ok=1 repeat_ok=1");

        // 2. Paired 24-block ABBA production benchmark:
        // end-to-end live `send::take_with_compression` + `Own::record` + `host.execute`
        // + `send::give_back` comparing active compression vs raw CopyBufferRegion.
        for _ in 0..4 {
            let _ = run_one(&d8, false);
            let _ = run_one(&d8, true);
            let _ = run_one(&d16, false);
            let _ = run_one(&d16, true);
            let _ = run_one(&d_ctrl, false);
            let _ = run_one(&d_ctrl, true);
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
        let (mut ctrl_aa0_a, mut ctrl_aa0_b) = (Vec::with_capacity(BLOCKS), Vec::with_capacity(BLOCKS));
        let (mut ctrl_aa1_a, mut ctrl_aa1_b) = (Vec::with_capacity(BLOCKS), Vec::with_capacity(BLOCKS));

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
                let t8 = run_one(&d8, on).0 as f64;
                let t16 = run_one(&d16, on).0 as f64;
                let tc = run_one(&d_ctrl, on).0 as f64;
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

            let aa0 = [
                run_one(&d8, false).0 as f64,
                run_one(&d8, false).0 as f64,
                run_one(&d8, false).0 as f64,
                run_one(&d8, false).0 as f64,
            ];
            aa0_a.push((aa0[0] + aa0[3]) * 0.5);
            aa0_b.push((aa0[1] + aa0[2]) * 0.5);
            let aa1 = [
                run_one(&d8, true).0 as f64,
                run_one(&d8, true).0 as f64,
                run_one(&d8, true).0 as f64,
                run_one(&d8, true).0 as f64,
            ];
            aa1_a.push((aa1[0] + aa1[3]) * 0.5);
            aa1_b.push((aa1[1] + aa1[2]) * 0.5);
            // Independent A/A controls for the previously marginal raw workload.
            for (enabled, a, b) in [
                (false, &mut ctrl_aa0_a, &mut ctrl_aa0_b),
                (true, &mut ctrl_aa1_a, &mut ctrl_aa1_b),
            ] {
                let t = [
                    run_one(&d_ctrl, enabled).0 as f64,
                    run_one(&d_ctrl, enabled).0 as f64,
                    run_one(&d_ctrl, enabled).0 as f64,
                    run_one(&d_ctrl, enabled).0 as f64,
                ];
                a.push((t[0] + t[3]) * 0.5);
                b.push((t[1] + t[2]) * 0.5);
            }
        }

        let m8_b = median(f8_b) / 1e3;
        let m8_c = median(f8_c) / 1e3;
        let d8_pct = (m8_c - m8_b) / m8_b * 100.0;
        let m16_b = median(f16_b) / 1e3;
        let m16_c = median(f16_c) / 1e3;
        let d16_pct = (m16_c - m16_b) / m16_b * 100.0;
        let mc_b = median(ct_b) / 1e3;
        let mc_c = median(ct_c) / 1e3;
        let dc_pct = (mc_c - mc_b) / mc_b * 100.0;
        let aa0_med = median(aa0_a);
        let aa1_med = median(aa1_a);
        let aa0_pct = (median(aa0_b) - aa0_med) / aa0_med * 100.0;
        let aa1_pct = (median(aa1_b) - aa1_med) / aa1_med * 100.0;
        let ctrl_aa0_med = median(ctrl_aa0_a);
        let ctrl_aa1_med = median(ctrl_aa1_a);
        let ctrl_aa0_pct = (median(ctrl_aa0_b) - ctrl_aa0_med) / ctrl_aa0_med * 100.0;
        let ctrl_aa1_pct = (median(ctrl_aa1_b) - ctrl_aa1_med) / ctrl_aa1_med * 100.0;
        println!("SGM_COMPRESSION_CONTROL_AA aa0_pct={ctrl_aa0_pct:.2} aa1_pct={ctrl_aa1_pct:.2}");

        println!(
            "SGM_COMPRESSION_BENCH for8_base_us={m8_b:.1} for8_cand_us={m8_c:.1} for8_delta_pct={d8_pct:.2} for16_base_us={m16_b:.1} for16_cand_us={m16_c:.1} for16_delta_pct={d16_pct:.2} control_base_us={mc_b:.1} control_cand_us={mc_c:.1} control_delta_pct={dc_pct:.2} aa0_pct={aa0_pct:.2} aa1_pct={aa1_pct:.2}"
        );
    }
}

#[cfg(test)]
mod resident_proof;

#[cfg(test)]
mod resident_policy;

pub(crate) mod resident;
