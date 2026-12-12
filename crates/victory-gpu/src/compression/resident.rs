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

// Cold-path encoder. One invocation owns one entire FOR16 block. No shared
// writes except the failure word; a failed block is never decoded/published.
const ENCODE: &str = r#"
#define RS "RootConstants(num32BitConstants=2,b0), SRV(t0), UAV(u0), UAV(u1)"
cbuffer Args : register(b0) { uint blocks; uint payload_off; };
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
RWByteAddressBuffer status : register(u1);
[RootSignature(RS)]
[numthreads(64,1,1)]
void main(uint id : SV_DispatchThreadID) {
    if (id >= blocks) return;
    uint at = id * 1024u;
    uint lo = 0xffffffffu;
    uint hi = 0u;
    [loop] for (uint i = 0; i < 256u; i += 4u) {
        uint4 v = src.Load4(at + i * 4u);
        lo = min(lo, min(min(v.x,v.y),min(v.z,v.w)));
        hi = max(hi, max(max(v.x,v.y),max(v.z,v.w)));
    }
    if (hi - lo > 65535u) {
        uint ignored;
        status.InterlockedOr(0, 1u, ignored);
        return;
    }
    dst.Store(id * 4u, lo);
    [loop] for (uint i = 0; i < 256u; i += 4u) {
        uint4 d = src.Load4(at + i * 4u) - lo;
        dst.Store2(payload_off + id * 512u + i * 2u,
            uint2(d.x | (d.y << 16u), d.z | (d.w << 16u)));
    }
}
"#;

fn encoder(host: &Host) -> Option<&'static Pipeline> {
    static PIPE: OnceLock<Option<Pipeline>> = OnceLock::new();
    PIPE.get_or_init(|| compile_pipe(host, ENCODE, "sgm: resident FOR16 encode")).as_ref()
}

pub(crate) struct Packed {
    buffer: ID3D12Resource,
    logical: u64,
    payload_off: u32,
    allocation: u64,
    // The resource is dropped before its card reservation.
    _reservation: crate::shadow::ResidentCardLease,
}

impl Packed {
    pub(crate) fn bytes(&self) -> u64 { self.allocation }

    pub(crate) fn prepare(self: &Arc<Self>, host: &Host) -> Option<Materialization> {
        let pipes = decompress_pipelines(host)?;
        let raw = host.uav_buffer(self.logical)?;
        Some(Materialization { packed: Arc::clone(self), raw, pipes })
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
        || !logical.is_multiple_of(BLOCK_BYTES as u64)
    {
        return None;
    }
    let raw_desc = unsafe { raw.GetDesc() };
    if raw_desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER || raw_desc.Width < logical
        || !raw_desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
    {
        return None;
    }
    let blocks = u32::try_from(logical / BLOCK_BYTES as u64).ok()?;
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
        let args = [blocks, payload_off];
        list.SetComputeRoot32BitConstants(0, 2, args.as_ptr().cast(), 0);
        list.SetComputeRootShaderResourceView(1, raw.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(2, buffer.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(3, status.GetGPUVirtualAddress());
        list.Dispatch(blocks.div_ceil(64), 1, 1);
        list.ResourceBarrier(&[
            transition(raw, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
            transition(&status, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
        ]);
        list.CopyBufferRegion(&readback, 0, &status, 0, 4);
    }
    Some(Arc::new(Pending {
        packed: Arc::new(Packed { buffer, logical, payload_off, allocation, _reservation: reservation }),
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
