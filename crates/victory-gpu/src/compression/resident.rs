//! Persistent SGM storage for closed-access, GPU-owned immutable snapshots.
//! An unsuccessful encode never changes the original representation. A packed
//! generation is published only after the submission's retirement callback.
//! Generic guest addresses and ordinary descriptors never name packed bytes.

use super::*;
use std::sync::Arc;
use crate::host::transition;

pub(crate) const MIN_BYTES: u64 = 256 << 10;
pub(crate) const MAX_BYTES: u64 = 16 << 20;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SGM_RESIDENT").is_some_and(|v| v == "1"))
}

// One workgroup owns a FOR16 block. Each lane loads its four words once;
// the reduction selects the exact base and rejects any overflowing block.
const ENCODE: &str = r#"
#define RS "RootConstants(num32BitConstants=3,b0), SRV(t0), UAV(u0), UAV(u1)"
cbuffer Args : register(b0) { uint blocks; uint payload_off; uint valid_words; };
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
RWByteAddressBuffer status : register(u1);
groupshared uint lows[64];
groupshared uint highs[64];
[RootSignature(RS)]
[numthreads(64,1,1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    if (group.x >= blocks) return;
    uint word = group.x * 256u + lane * 4u;
    uint4 v;
    if (word + 4u <= valid_words) {
        v = src.Load4(word * 4u);
    } else {
        // Pad the last block with its first real word, without reading
        // uninitialized bytes outside the supplied logical range.
        uint fill = src.Load(group.x * 1024u);
        v = uint4(fill,fill,fill,fill);
        if (word < valid_words) v.x = src.Load(word * 4u);
        if (word + 1u < valid_words) v.y = src.Load((word + 1u) * 4u);
        if (word + 2u < valid_words) v.z = src.Load((word + 2u) * 4u);
    }
    lows[lane] = min(min(v.x,v.y),min(v.z,v.w));
    highs[lane] = max(max(v.x,v.y),max(v.z,v.w));
    GroupMemoryBarrierWithGroupSync();
    [unroll] for (uint step = 32u; step != 0u; step >>= 1u) {
        if (lane < step) {
            lows[lane] = min(lows[lane], lows[lane + step]);
            highs[lane] = max(highs[lane], highs[lane + step]);
        }
        GroupMemoryBarrierWithGroupSync();
    }
    uint base = lows[0];
    if (highs[0] - base > 65535u) {
        if (lane == 0u) {
            uint ignored;
            status.InterlockedOr(0, 1u, ignored);
        }
        return;
    }
    if (lane == 0u) dst.Store(group.x * 4u, base);
    uint4 d = v - base;
    dst.Store2(payload_off + group.x * 512u + lane * 8u,
        uint2(d.x | (d.y << 16u), d.z | (d.w << 16u)));
}
"#;

fn encoder(host: &Host) -> Option<&'static Pipeline> {
    static PIPE: OnceLock<Option<Pipeline>> = OnceLock::new();
    PIPE.get_or_init(|| compile_pipe(host, ENCODE, "sgm: resident FOR16 encode")).as_ref()
}

static LIVE_PACKED: AtomicU64 = AtomicU64::new(0);
static LIVE_BYTES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn live() -> (u64, u64) {
    (LIVE_PACKED.load(Ordering::Relaxed), LIVE_BYTES.load(Ordering::Relaxed))
}

pub(crate) struct Packed {
    buffer: ID3D12Resource,
    logical: u64,
    payload_off: u32,
    allocation: u64,
    published: AtomicBool,
    // The resource is dropped before its card reservation.
    _reservation: crate::shadow::ResidentCardLease,
}

impl Packed {
    pub(crate) fn bytes(&self) -> u64 { self.allocation }

    pub(crate) fn publish(&self) {
        if !self.published.swap(true, Ordering::AcqRel) {
            LIVE_PACKED.fetch_add(1, Ordering::Relaxed);
            LIVE_BYTES.fetch_add(self.allocation, Ordering::Relaxed);
        }
    }

    pub(crate) fn prepare(self: &Arc<Self>, host: &Host) -> Option<Materialization> {
        let pipes = decompress_pipelines(host)?;
        let raw = host.uav_buffer(self.logical)?;
        Some(Materialization { packed: Arc::clone(self), raw, pipes })
    }
}

impl Drop for Packed {
    fn drop(&mut self) {
        if self.published.load(Ordering::Acquire) {
            LIVE_PACKED.fetch_sub(1, Ordering::Relaxed);
            LIVE_BYTES.fetch_sub(self.allocation, Ordering::Relaxed);
        }
    }
}

/// A not-yet-published encode. The owner and retirement record hold this
/// together; the latter marks completion after the GPU submission retires.
pub(crate) struct Pending {
    packed: Arc<Packed>,
    readback: ID3D12Resource,
    _status: ID3D12Resource,
    _zero: ID3D12Resource,
    complete: AtomicBool,
}

impl Pending {
    pub(crate) fn mark_complete(&self) {
        self.complete.store(true, Ordering::Release);
    }

    pub(crate) fn complete(&self) -> bool {
        self.complete.load(Ordering::Acquire)
    }

    pub(crate) fn finish(&self, host: &Host) -> Option<Arc<Packed>> {
        if !self.complete() {
            return None;
        }
        unsafe {
            host.device.GetDeviceRemovedReason().ok()?;
            let mut data = std::ptr::null_mut();
            self.readback.Map(0, None, Some(&mut data)).ok()?;
            let ok = !data.is_null() && std::ptr::read_unaligned(data.cast::<u32>()) == 0;
            self.readback.Unmap(0, None);
            ok.then(|| Arc::clone(&self.packed))
        }
    }
}

/// Records an encode of a privately owned raw UAV buffer. All fallible
/// allocations and PSO acquisition happen before any commands are recorded.
/// The caller keeps the original buffer until publication or rejection and
/// keeps Pending alive through the submission. Source state is restored.
pub(crate) fn encode(
    host: &Host, list: &ID3D12GraphicsCommandList,
    raw: &ID3D12Resource, logical: u64,
) -> Option<Arc<Pending>> {
    if !(MIN_BYTES..=MAX_BYTES).contains(&logical)
        || !logical.is_multiple_of(4)
    {
        return None;
    }
    let raw_desc = unsafe { raw.GetDesc() };
    if raw_desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER || raw_desc.Width < logical
        || (raw_desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0) == 0
    {
        return None;
    }
    let blocks = u32::try_from(logical.div_ceil(BLOCK_BYTES as u64)).ok()?;
    let padded = u64::from(blocks) * BLOCK_BYTES as u64;
    let valid_words = u32::try_from(logical / 4).ok()?;
    let payload_off = (blocks * 4).next_multiple_of(16);
    let physical = u64::from(payload_off) + u64::from(blocks) * 512;
    let packed_desc = D3D12_RESOURCE_DESC { Width: physical, ..raw_desc };
    let raw_allocation = unsafe { host.device.GetResourceAllocationInfo(0, &[raw_desc]) }.SizeInBytes;
    let allocation = unsafe { host.device.GetResourceAllocationInfo(0, &[packed_desc]) }.SizeInBytes;
    if allocation == u64::MAX || raw_allocation == u64::MAX
        || allocation < physical || raw_allocation.saturating_sub(allocation) < MIN_BYTES
    {
        return None;
    }
    if host.video_memory().is_some_and(|[budget, used, ..]|
        used.saturating_add(allocation).saturating_add(128 << 10) > budget / 100 * 97)
    {
        return None;
    }
    let pipe = encoder(host)?;
    decompress_pipelines(host)?;
    let reservation = crate::shadow::ResidentCardLease::reserve(allocation)?;
    let buffer = host.uav_buffer(physical)?;
    let status = host.uav_buffer(4)?;
    let readback = host.read_back_buffer(4)?;
    let (zero, data) = host.upload_buffer(4)?;
    if data.is_null() { return None; }
    unsafe {
        std::ptr::write_unaligned(data.cast::<u32>(), 0);
        list.ResourceBarrier(&[
            transition(raw, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&status, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ]);
        list.CopyBufferRegion(&status, 0, &zero, 0, 4);
        list.ResourceBarrier(&[transition(&status, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.SetComputeRootSignature(&pipe.root);
        list.SetPipelineState(&pipe.pso);
        let args = [blocks, payload_off, valid_words];
        list.SetComputeRoot32BitConstants(0, 3, args.as_ptr().cast(), 0);
        list.SetComputeRootShaderResourceView(1, raw.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(2, buffer.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(3, status.GetGPUVirtualAddress());
        list.Dispatch(blocks, 1, 1);
        list.ResourceBarrier(&[
            transition(raw, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
            transition(&status, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
        ]);
        list.CopyBufferRegion(&readback, 0, &status, 0, 4);
    }
    Some(Arc::new(Pending {
        packed: Arc::new(Packed { buffer, logical: padded, payload_off, allocation, published: AtomicBool::new(false), _reservation: reservation }),
        readback, _status: status, _zero: zero, complete: AtomicBool::new(false),
    }))
}

/// A raw temporary for a fixed-function consumer. No full-size allocation
/// is kept in the resident entry. Prepare before recording a dependent
/// operation, record only once all other allocations have succeeded.
pub(crate) struct Materialization {
    packed: Arc<Packed>,
    raw: ID3D12Resource,
    pipes: &'static DecompressPipelines,
}

impl Materialization {
    pub(crate) fn gpu_va(&self) -> u64 {
        unsafe { self.raw.GetGPUVirtualAddress() }
    }

    /// The caller retires this object after the consuming submission.
    /// Leaves the reconstructed buffer readable by the BLAS builder.
    pub(crate) fn record(&self, list: &ID3D12GraphicsCommandList) {
        let src = &self.packed.buffer;
        unsafe {
            list.ResourceBarrier(&[
                transition(src, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&self.raw, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
            dispatch_decompress(
                list, self.pipes, Codec::For16, src.GetGPUVirtualAddress(),
                self.raw.GetGPUVirtualAddress(), 0, 0, self.packed.payload_off,
                (self.packed.logical / BLOCK_BYTES as u64) as u32,
            );
            list.ResourceBarrier(&[
                transition(src, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
                transition(&self.raw, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Exercises the production GPU encoder, publication decision and
    /// materialization, not the earlier CPU-packed synthetic reader.
    #[test]
    #[ignore = "requires a D3D12 device"]
    fn production_resident_encode_materialize_exact_and_reject() {
        let host = crate::host::host().expect("host GPU");
        // Non-block-aligned data verifies the guarded last-block path.
        const N: usize = (2 << 20) - 12;
        for reject in [false, true] {
            let mut expected = vec![0u8; N];
            for (b, block) in expected.chunks_mut(BLOCK_BYTES).enumerate() {
                let base = ((b as u32).wrapping_mul(65537)) & 0x7fff_0000;
                for (i, word) in block.chunks_exact_mut(4).enumerate() {
                    let v = base + (((i as u32 * 313) ^ b as u32) & 65535);
                    word.copy_from_slice(&v.to_le_bytes());
                }
            }
            if reject { expected[..4].copy_from_slice(&u32::MAX.to_le_bytes()); }
            let raw = host.uav_buffer(N as u64).unwrap();
            let (upload, ptr) = host.upload_buffer(N as u64).unwrap();
            assert!(!ptr.is_null());
            let list = host.new_list().unwrap();
            unsafe {
                std::ptr::copy_nonoverlapping(expected.as_ptr(), ptr, N);
                list.list.ResourceBarrier(&[transition(&raw, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.list.CopyBufferRegion(&raw, 0, &upload, 0, N as u64);
                list.list.ResourceBarrier(&[transition(&raw, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            }
            let pending = encode(host, &list.list, &raw, N as u64).expect("production encode");
            assert!(pending.finish(host).is_none());
            list.close();
            host.execute(&[&list]);
            list.reset();
            pending.mark_complete();
            let decoded = pending.finish(host);
            assert_eq!(decoded.is_none(), reject);
            drop(upload);
            let back = host.read_back_buffer(N as u64).unwrap();
            let materialized = if let Some(packed) = decoded {
                assert!(packed.bytes() < N as u64);
                drop(raw);
                let temp = packed.prepare(host).unwrap();
                temp.record(&list.list);
                unsafe {
                    list.list.ResourceBarrier(&[transition(&temp.raw, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.list.CopyBufferRegion(&back, 0, &temp.raw, 0, N as u64);
                }
                Some(temp)
            } else {
                // Incompressible data was rejected; the original is intact.
                unsafe {
                    list.list.ResourceBarrier(&[transition(&raw, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.list.CopyBufferRegion(&back, 0, &raw, 0, N as u64);
                }
                list.keep(&raw);
                None
            };
            list.close();
            host.execute(&[&list]);
            list.reset();
            unsafe {
                host.device.GetDeviceRemovedReason().unwrap();
                let mut ptr = std::ptr::null_mut();
                back.Map(0, None, Some(&mut ptr)).unwrap();
                assert!(!ptr.is_null());
                assert_eq!(std::slice::from_raw_parts(ptr.cast::<u8>(), N), expected.as_slice());
                back.Unmap(0, None);
            }
            drop(materialized);
        }
        println!("SGM6_PRODUCTION_ENCODE exact=1 rejected_raw_exact=1 materialized=1");
    }
}
