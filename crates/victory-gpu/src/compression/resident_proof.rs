//! Module 6 proof: a genuinely smaller device-local allocation, consumed by a
//! codec-specialized reader. No title address, descriptor or Shadow is replaced.
//! This is an isolated fixture until a production consumer proves access closure.

use super::*;
use std::sync::Arc;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

const MAX_LOGICAL: usize = 64 << 20;
const WINDOW_BYTES: usize = 1 << 20;

#[derive(Clone, Copy, Debug)]
struct Layout {
    codec: Codec,
    logical: u32,
    payload_off: u32,
    physical: u32,
}

impl Layout {
    fn new(logical: usize, prepared: Option<&PreparedUpload>) -> Option<Self> {
        if logical == 0 || logical > MAX_LOGICAL || !logical.is_multiple_of(4) {
            return None;
        }
        let (codec, payload_off, physical) = match prepared {
            Some(p) => {
                if p.codec == Codec::Raw || p.blocks.checked_mul(BLOCK_BYTES)? != logical
                    || p.bases.len() != p.blocks || p.bases_bytes != p.blocks.checked_mul(4)?
                {
                    return None;
                }
                let stride = if p.codec == Codec::For8 { 256 } else { 512 };
                if p.payload_bytes != p.blocks.checked_mul(stride)? {
                    return None;
                }
                let off = p.bases_bytes.next_multiple_of(16);
                let bytes = off.checked_add(p.payload_bytes.next_multiple_of(16))?;
                if bytes >= logical {
                    return None;
                }
                (p.codec, off, bytes)
            }
            None => (Codec::Raw, 0, logical),
        };
        Some(Self {
            codec,
            logical: u32::try_from(logical).ok()?,
            payload_off: u32::try_from(payload_off).ok()?,
            physical: u32::try_from(physical).ok()?,
        })
    }
}

/// A snapshot owns exactly one immutable device-local resource.
/// The proof keeps leases across synchronous submissions; production must use
/// existing recording/submission holds and fence completion, not this wait path.
struct Generation {
    id: u64,
    layout: Layout,
    buffer: ID3D12Resource,
    allocation: u64,
    // Drop the buffer before releasing its reservation.
    _reservation: crate::shadow::ResidentCardLease,
}

fn allocation_size(host: &Host, width: u64) -> Option<u64> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: width,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let info = unsafe { host.device.GetResourceAllocationInfo(0, &[desc]) };
    (info.SizeInBytes != u64::MAX && info.SizeInBytes >= width).then_some(info.SizeInBytes)
}

fn upload(host: &Host, id: u64, bytes: &[u8], compress: bool) -> Option<Arc<Generation>> {
    // Limit before scanning; never pack mutable title storage or retain its pointer.
    Layout::new(bytes.len(), None)?;
    let prepared = if compress { analyze_for_upload(bytes) } else { None };
    let mut layout = Layout::new(bytes.len(), prepared.as_ref())?;
    // A small logical reduction is not enough: compare the device's actual
    // allocation requirements before choosing the resident representation.
    let mut allocation = allocation_size(host, u64::from(layout.physical))?;
    if layout.codec != Codec::Raw {
        let raw_alloc = allocation_size(host, u64::from(layout.logical))?;
        if allocation >= raw_alloc {
            layout = Layout::new(bytes.len(), None)?;
            allocation = raw_alloc;
        }
    }
    // Reserve from the existing card-shadow limit before allocating.
    // Failed creation/upload automatically returns the reservation.
    let reservation = crate::shadow::ResidentCardLease::reserve(allocation)?;
    let buffer = host.uav_buffer(u64::from(layout.physical))?;
    assert_eq!(unsafe { buffer.GetDesc() }.Width, u64::from(layout.physical));
    let (staging, ptr) = host.upload_buffer(u64::from(layout.physical))?;
    unsafe {
        // Initialize padding as well; the encoded layout has one base table
        // followed by a 16-byte-aligned packed delta table.
        std::ptr::write_bytes(ptr, 0, layout.physical as usize);
        match (layout.codec, prepared.as_ref()) {
            (Codec::Raw, _) => std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()),
            (_, Some(p)) => pack_into_upload(bytes, p, ptr, ptr.add(layout.payload_off as usize)),
            _ => return None,
        }
        let list = host.new_list().ok()?;
        list.list.CopyBufferRegion(&buffer, 0, &staging, 0, u64::from(layout.physical));
        list.close();
        host.execute(&[&list]);
        list.reset();
        host.device.GetDeviceRemovedReason().ok()?;
    }
    Some(Arc::new(Generation { id, layout, buffer, allocation, _reservation: reservation }))
}

const READER: &str = r#"
#define RS "RootConstants(num32BitConstants=5, b0), SRV(t0), UAV(u0)"
cbuffer Args : register(b0) {
    uint first_word; uint count; uint stride; uint words; uint payload_off;
};
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
[RootSignature(RS)]
[numthreads(256, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint word = (first_word + id.x * stride) % words;
#if FOR_BITS == 8
    uint base = src.Load((word >> 8u) * 4u);
    uint packed = src.Load(payload_off + (word >> 2u) * 4u);
    uint value = base + ((packed >> ((word & 3u) * 8u)) & 255u);
#elif FOR_BITS == 16
    uint base = src.Load((word >> 8u) * 4u);
    uint packed = src.Load(payload_off + (word >> 1u) * 4u);
    uint value = base + ((packed >> ((word & 1u) * 16u)) & 65535u);
#else
    uint value = src.Load(word * 4u);
#endif
    dst.Store(id.x * 4u, value);
}
"#;

struct Reader {
    codec: Codec,
    pipe: Pipeline,
}

fn reader(host: &Host, codec: Codec) -> Option<Reader> {
    let bits = match codec { Codec::Raw => 0, Codec::For8 => 8, Codec::For16 => 16 };
    let pipe = compile_pipe(host, &format!("#define FOR_BITS {bits}\n{READER}"), "sgm6 resident reader proof")?;
    Some(Reader { codec, pipe })
}

fn readback(host: &Host) -> ID3D12Resource {
    let mut result = None;
    unsafe {
        host.device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: WINDOW_BYTES as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut result,
        ).unwrap();
    }
    result.unwrap()
}

fn record_window(
    list: &crate::host::HostList, source: &Arc<Generation>, reader: &Reader,
    scratch: &ID3D12Resource, first: u32, count: u32, stride: u32,
) -> Option<()> {
    if source.layout.codec != reader.codec || count == 0 || count as usize > WINDOW_BYTES / 4
        || u64::from(count) * 4 > unsafe { scratch.GetDesc() }.Width
    {
        return None;
    }
    let args = [first, count, stride, source.layout.logical / 4, source.layout.payload_off];
    // Retain the actual generation (including budget lease), not just its GPU VA.
    // The existing HostList reset path releases this after the last execution.
    list.hold(Box::new(Arc::clone(source)));
    list.keep(&reader.pipe.root);
    list.keep(&reader.pipe.pso);
    list.keep(scratch);
    unsafe {
        list.list.SetComputeRootSignature(&reader.pipe.root);
        list.list.SetPipelineState(&reader.pipe.pso);
        list.list.SetComputeRoot32BitConstants(0, 5, args.as_ptr().cast(), 0);
        list.list.SetComputeRootShaderResourceView(1, source.buffer.GetGPUVirtualAddress());
        list.list.SetComputeRootUnorderedAccessView(2, scratch.GetGPUVirtualAddress());
        list.list.Dispatch(count.div_ceil(256), 1, 1);
    }
    Some(())
}

fn check_window(
    host: &Host, source: &Arc<Generation>, reader: &Reader,
    scratch: &ID3D12Resource, rb: &ID3D12Resource,
    expected: &[u8], first: u32, count: u32, stride: u32,
) {
    assert_eq!(source.layout.logical as usize, expected.len());
    let list = host.new_list().unwrap();
    record_window(&list, source, reader, scratch, first, count, stride).unwrap();
    list.close();
    host.execute(&[&list]);
    list.reset();
    // Buffers decay to COMMON between executions. No simultaneous read/write.
    unsafe { list.list.CopyBufferRegion(rb, 0, scratch, 0, u64::from(count) * 4) };
    list.close();
    host.execute(&[&list]);
    list.reset();
    unsafe {
        host.device.GetDeviceRemovedReason().unwrap();
        let mut ptr = std::ptr::null_mut();
        rb.Map(0, None, Some(&mut ptr)).unwrap();
        assert!(!ptr.is_null());
        let actual = std::slice::from_raw_parts(ptr.cast::<u8>(), count as usize * 4);
        for (i, word) in actual.chunks_exact(4).enumerate() {
            let at = first.wrapping_add((i as u32).wrapping_mul(stride)) % (source.layout.logical / 4);
            let at = at as usize * 4;
            assert_eq!(word, &expected[at..at + 4], "generation {} word {}", source.id, at / 4);
        }
        rb.Unmap(0, None);
    }
}

fn pattern(bytes: usize, span: u32, seed: u32) -> Vec<u8> {
    let mut out = vec![0; bytes];
    for (b, block) in out.chunks_exact_mut(BLOCK_BYTES).enumerate() {
        let base = ((u64::from(seed) + b as u64 * 65543) % (u64::from(u32::MAX - span) + 1)) as u32;
        for (i, word) in block.chunks_exact_mut(4).enumerate() {
            let v = base + ((i as u32 * 37) ^ b as u32) % (span + 1);
            word.copy_from_slice(&v.to_le_bytes());
        }
    }
    out
}

#[test]
fn resident_layout_rejects_bad_sizes_and_counts_metadata() {
    assert!(Layout::new(0, None).is_none());
    assert!(Layout::new(3, None).is_none());
    assert!(Layout::new(MAX_LOGICAL + 4, None).is_none());
    for (span, codec, width) in [(255, Codec::For8, 17039360), (65535, Codec::For16, 33816576)] {
        let bytes = pattern(MAX_LOGICAL, span, 0xFFFF0000);
        let p = analyze_for_upload(&bytes).unwrap();
        let l = Layout::new(bytes.len(), Some(&p)).unwrap();
        assert_eq!(l.codec, codec);
        assert_eq!(l.physical, width);
        assert_eq!(l.payload_off, 262144);
        assert!(Layout::new(bytes.len() - 4, Some(&p)).is_none());
    }
}

#[ignore]
#[test]
fn resident_local_allocation_and_generation_reads_exact() {
    let host = crate::host::host().expect("host GPU required");
    let scratch = host.uav_buffer(WINDOW_BYTES as u64).unwrap();
    let rb = readback(host);
    let raw_reader = reader(host, Codec::Raw).expect("raw PSO");
    let reader8 = reader(host, Codec::For8).expect("FOR8 PSO");
    let reader16 = reader(host, Codec::For16).expect("FOR16 PSO");

    let bytes = pattern(MAX_LOGICAL, 255, 0xFFFFFF00);
    let before = host.video_memory_groups();
    let raw = upload(host, 1, &bytes, false).unwrap();
    let raw_usage = host.video_memory_groups();
    let raw_allocation = raw.allocation;
    check_window(host, &raw, &raw_reader, &scratch, &rb, &bytes, 255, 8193, 257);
    drop(raw);

    let after_raw = host.video_memory_groups();
    // This isolated consumer owns all possible accesses to its source.
    let mut owner = super::resident_policy::Owner::new(super::resident_policy::AccessContract {
        specialized_only: true,
        ..Default::default()
    });
    let old_ticket = owner.begin().unwrap();
    let old = upload(host, 1, &bytes, true).unwrap();
    assert!(owner.publish(&old_ticket, Arc::clone(&old)).is_ok());
    let compressed_usage = host.video_memory_groups();
    // Driver-reported usage is diagnostic: query timing and allocator caches
    // may obscure deltas, so do not equate these with allocation requirements.
    println!("SGM6_LOCAL_USAGE before={before:?} raw={raw_usage:?} after_raw={after_raw:?} compressed={compressed_usage:?}");
    assert_eq!(old.layout.codec, Codec::For8);
    assert!(old.allocation * 2 < raw_allocation);
    for first in (0..old.layout.logical / 4).step_by(WINDOW_BYTES / 4) {
        check_window(host, &old, &reader8, &scratch, &rb, &bytes, first, (WINDOW_BYTES / 4) as u32, 1);
    }
    let old_lease = owner.lease(&old_ticket).unwrap();
    owner.invalidate();
    assert!(owner.lease(&old_ticket).is_none());
    let next_ticket = owner.begin().unwrap();
    let next_bytes = pattern(MAX_LOGICAL, 65535, 0xFFFF0000);
    let next = upload(host, 2, &next_bytes, true).unwrap();
    assert!(owner.publish(&old_ticket, Arc::clone(&old)).is_err());
    assert!(owner.publish(&next_ticket, Arc::clone(&next)).is_ok());
    assert_eq!(next.layout.codec, Codec::For16);
    assert!(next.allocation * 100 < raw_allocation * 60);
    for first in (0..next.layout.logical / 4).step_by(WINDOW_BYTES / 4) {
        check_window(host, &next, &reader16, &scratch, &rb, &next_bytes, first, (WINDOW_BYTES / 4) as u32, 1);
    }
    drop(old);
    // Old immutable generation remains readable until its last lease retires.
    check_window(host, &old_lease, &reader8, &scratch, &rb, &bytes, u32::MAX - 127, 8193, 257);
    check_window(host, &next, &reader16, &scratch, &rb, &next_bytes, u32::MAX - 127, 8193, 257);
    let old_allocation = old_lease.allocation;

    // Drop the last external owner before the recorded list is submitted.
    // The old allocation and its budget lease must survive until list reset.
    let weak = Arc::downgrade(&old_lease);
    let list = host.new_list().unwrap();
    assert!(record_window(&list, &old_lease, &reader16, &scratch, 0, 8193, 1).is_none());
    record_window(&list, &old_lease, &reader8, &scratch, 0, 8193, 1).unwrap();
    list.close();
    drop(old_lease);
    assert!(weak.upgrade().is_some(), "recorded list lost generation");
    host.execute(&[&list]);
    assert!(weak.upgrade().is_some(), "executed list lost generation before reset");
    list.reset();
    assert!(weak.upgrade().is_none(), "retired generation still retained");
    unsafe { list.list.CopyBufferRegion(&rb, 0, &scratch, 0, 8193 * 4) };
    list.close();
    host.execute(&[&list]);
    list.reset();
    unsafe {
        let mut ptr = std::ptr::null_mut();
        rb.Map(0, None, Some(&mut ptr)).unwrap();
        assert!(!ptr.is_null());
        assert_eq!(std::slice::from_raw_parts(ptr.cast::<u8>(), 8193 * 4), &bytes[..8193 * 4]);
        rb.Unmap(0, None);
    }
    println!("SGM6_RECORDING_LEASE exact=1 owner_dropped=1 reset_released=1 wrong_codec_rejected=1");

    let mut random = vec![0u8; WINDOW_BYTES];
    let mut x = 0x12345678u32;
    for w in random.chunks_exact_mut(4) {
        x ^= x << 13; x ^= x >> 17; x ^= x << 5;
        w.copy_from_slice(&x.to_le_bytes());
    }
    owner.require_raw();
    assert!(owner.lease(&next_ticket).is_none());
    assert!(owner.begin().is_none());
    let fallback = upload(host, 3, &random, true).unwrap();
    assert_eq!(fallback.layout.codec, Codec::Raw);
    check_window(host, &fallback, &raw_reader, &scratch, &rb, &random, 0, (WINDOW_BYTES / 4) as u32, 1);
    println!("SGM6_RESIDENT_PROOF exact=1 generation_lease=1 raw_fallback=1 raw_allocation={raw_allocation} for8_allocation={old_allocation} for16_allocation={}", next.allocation);
}

const REDUCE_READER: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), UAV(u0)"
cbuffer Args : register(b0) {
    uint blocks_x; uint blocks; uint payload_off; uint pass_salt;
};
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
groupshared uint acc[64];
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    uint block = group.x + group.y * blocks_x;
    if (block >= blocks) return;
    uint base_word = block * 256u + lane * 4u;
#if FOR_BITS == 8
    uint b = src.Load(block * 4u);
    uint p = src.Load(payload_off + (base_word >> 2u) * 4u);
    uint4 v = uint4(
        b + (p & 255u),
        b + ((p >> 8u) & 255u),
        b + ((p >> 16u) & 255u),
        b + ((p >> 24u) & 255u));
#elif FOR_BITS == 16
    uint b = src.Load(block * 4u);
    uint2 p = src.Load2(payload_off + (base_word >> 1u) * 4u);
    uint4 v = uint4(
        b + (p.x & 65535u),
        b + ((p.x >> 16u) & 65535u),
        b + (p.y & 65535u),
        b + ((p.y >> 16u) & 65535u));
#else
    uint4 v = src.Load4(base_word * 4u);
#endif
    uint h = (v.x ^ (v.y * 16777619u)) + ((v.z ^ pass_salt) * 2654435761u) + (v.w ^ lane);
    acc[lane] = h;
    GroupMemoryBarrierWithGroupSync();
    [unroll] for (uint step = 32u; step != 0u; step >>= 1u) {
        if (lane < step) acc[lane] ^= acc[lane + step] * 16777619u + step;
        GroupMemoryBarrierWithGroupSync();
    }
    if (lane == 0u) dst.Store(block * 4u, acc[0]);
}
"#;

fn reduce_reader(host: &Host, codec: Codec) -> Option<Reader> {
    let bits = match codec { Codec::Raw => 0, Codec::For8 => 8, Codec::For16 => 16 };
    let pipe = compile_pipe(host, &format!("#define FOR_BITS {bits}\n{REDUCE_READER}"), "sgm6 resident reduce reader")?;
    Some(Reader { codec, pipe })
}

fn uav_barrier(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(resource) },
            }),
        },
    }
}

fn record_reduce(
    list: &crate::host::HostList, source: &Arc<Generation>, reader: &Reader,
    reduce_out: &ID3D12Resource, repeats: u32,
) {
    assert_eq!(source.layout.codec, reader.codec);
    let blocks = source.layout.logical / BLOCK_BYTES as u32;
    let blocks_x = 32768u32.min(blocks);
    let blocks_y = blocks.div_ceil(blocks_x);
    list.hold(Box::new(Arc::clone(source)));
    list.keep(&reader.pipe.root);
    list.keep(&reader.pipe.pso);
    list.keep(reduce_out);
    unsafe {
        list.list.ResourceBarrier(&[
            crate::host::transition(&source.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            crate::host::transition(reduce_out, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ]);
        list.list.SetComputeRootSignature(&reader.pipe.root);
        list.list.SetPipelineState(&reader.pipe.pso);
        list.list.SetComputeRootShaderResourceView(1, source.buffer.GetGPUVirtualAddress());
        list.list.SetComputeRootUnorderedAccessView(2, reduce_out.GetGPUVirtualAddress());
        for pass in 0..repeats {
            let args = [blocks_x, blocks, source.layout.payload_off, 0x9e37_79b9u32.wrapping_add(pass)];
            list.list.SetComputeRoot32BitConstants(0, 4, args.as_ptr().cast(), 0);
            list.list.Dispatch(blocks_x, blocks_y, 1);
            if pass + 1 < repeats {
                list.list.ResourceBarrier(&[uav_barrier(reduce_out)]);
            }
        }
        list.list.ResourceBarrier(&[
            crate::host::transition(&source.buffer, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
            crate::host::transition(reduce_out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
        ]);
    }
}

fn eval_reduce_hash(
    host: &Host, source: &Arc<Generation>, reader: &Reader,
    reduce_out: &ID3D12Resource, reduce_rb: &ID3D12Resource,
) -> Vec<u8> {
    let bytes = ((source.layout.logical / BLOCK_BYTES as u32) * 4) as usize;
    let list = host.new_list().unwrap();
    record_reduce(&list, source, reader, reduce_out, 1);
    list.close();
    host.execute(&[&list]);
    list.reset();
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(reduce_out, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.list.CopyBufferRegion(reduce_rb, 0, reduce_out, 0, bytes as u64);
        list.list.ResourceBarrier(&[crate::host::transition(reduce_out, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
    }
    list.close();
    host.execute(&[&list]);
    list.reset();
    unsafe {
        host.device.GetDeviceRemovedReason().unwrap();
        let mut ptr = std::ptr::null_mut();
        reduce_rb.Map(0, None, Some(&mut ptr)).unwrap();
        assert!(!ptr.is_null());
        let out = std::slice::from_raw_parts(ptr.cast::<u8>(), bytes).to_vec();
        reduce_rb.Unmap(0, None);
        out
    }
}

fn time_reduce_sample(
    host: &Host, source: &Arc<Generation>, reader: &Reader,
    reduce_out: &ID3D12Resource, repeats: u32,
) -> f64 {
    let list = host.new_list().unwrap();
    record_reduce(&list, source, reader, reduce_out, repeats);
    list.close();
    let start = std::time::Instant::now();
    host.execute(&[&list]);
    let us = start.elapsed().as_secs_f64() * 1e6;
    list.reset();
    us
}

fn median_f64(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if !values.len().is_multiple_of(2) { values[mid] } else { 0.5 * (values[mid - 1] + values[mid]) }
}

fn measure_reduce_abba(
    host: &Host,
    a: (&Arc<Generation>, &Reader),
    b: (&Arc<Generation>, &Reader),
    reduce_out: &ID3D12Resource,
    blocks: usize, repeats: u32,
) -> (f64, f64, f64) {
    for _ in 0..2 {
        let _ = time_reduce_sample(host, a.0, a.1, reduce_out, repeats);
        let _ = time_reduce_sample(host, b.0, b.1, reduce_out, repeats);
    }
    let mut a_means = Vec::with_capacity(blocks);
    let mut b_means = Vec::with_capacity(blocks);
    let mut deltas = Vec::with_capacity(blocks);
    for _ in 0..blocks {
        let a0 = time_reduce_sample(host, a.0, a.1, reduce_out, repeats);
        let b0 = time_reduce_sample(host, b.0, b.1, reduce_out, repeats);
        let b1 = time_reduce_sample(host, b.0, b.1, reduce_out, repeats);
        let a1 = time_reduce_sample(host, a.0, a.1, reduce_out, repeats);
        let am = 0.5 * (a0 + a1);
        let bm = 0.5 * (b0 + b1);
        a_means.push(am);
        b_means.push(bm);
        deltas.push((bm - am) * 100.0 / am);
    }
    (median_f64(&mut a_means), median_f64(&mut b_means), median_f64(&mut deltas))
}

#[ignore = "requires a physical D3D12 GPU"]
#[test]
fn sgm6_physical_production_and_resident_ab_exact() {
    super::resident::run_production_encode_materialize_exact_and_reject();

    let host = crate::host::host().expect("host GPU required");
    // 1) Measure production resident::encode + Materialization::record on 16 MiB + 8x16 MiB budget churn.
    const PROD_BYTES: usize = super::resident::MAX_BYTES as usize;
    let mut expected16 = vec![0u8; PROD_BYTES];
    for (b, block) in expected16.chunks_exact_mut(BLOCK_BYTES).enumerate() {
        let base = ((b as u32).wrapping_mul(65537)) & 0x7fff_0000;
        for (i, word) in block.chunks_exact_mut(4).enumerate() {
            let v = base + (((i as u32 * 313) ^ b as u32) & 65535);
            word.copy_from_slice(&v.to_le_bytes());
        }
    }
    let raw_alloc16 = allocation_size(host, PROD_BYTES as u64).expect("raw alloc 16 MiB");
    let raw16 = host.uav_buffer(PROD_BYTES as u64).unwrap();
    let (upload16, ptr16) = host.upload_buffer(PROD_BYTES as u64).unwrap();
    assert!(!ptr16.is_null());
    let rb16 = host.read_back_buffer(PROD_BYTES as u64).unwrap();
    let list = host.new_list().unwrap();
    unsafe {
        std::ptr::copy_nonoverlapping(expected16.as_ptr(), ptr16, PROD_BYTES);
        list.list.ResourceBarrier(&[crate::host::transition(&raw16, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
        list.list.CopyBufferRegion(&raw16, 0, &upload16, 0, PROD_BYTES as u64);
        list.list.ResourceBarrier(&[crate::host::transition(&raw16, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
    }
    let pending = super::resident::encode(host, &list.list, &raw16, PROD_BYTES as u64).expect("16 MiB encode");
    list.close();
    let t_enc = std::time::Instant::now();
    host.execute(&[&list]);
    let encode_us = t_enc.elapsed().as_secs_f64() * 1e6;
    list.reset();
    pending.mark_complete();
    let packed = pending.finish(host).expect("packed 16 MiB");
    let packed_alloc16 = packed.bytes();
    assert!(packed_alloc16 * 100 < raw_alloc16 * 60);
    drop(upload16);
    drop(raw16);

    let temp = packed.prepare(host).expect("prepare materialization");
    temp.record(&list.list);
    list.close();
    let t_mat = std::time::Instant::now();
    host.execute(&[&list]);
    let materialize_us = t_mat.elapsed().as_secs_f64() * 1e6;
    list.reset();
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(temp.raw_resource(), D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.list.CopyBufferRegion(&rb16, 0, temp.raw_resource(), 0, PROD_BYTES as u64);
    }
    list.close();
    host.execute(&[&list]);
    list.reset();
    unsafe {
        host.device.GetDeviceRemovedReason().unwrap();
        let mut ptr = std::ptr::null_mut();
        rb16.Map(0, None, Some(&mut ptr)).unwrap();
        assert!(!ptr.is_null());
        assert_eq!(std::slice::from_raw_parts(ptr.cast::<u8>(), PROD_BYTES), expected16.as_slice());
        rb16.Unmap(0, None);
    }
    drop(temp);
    drop(packed);
    let saving_pct = (raw_alloc16 - packed_alloc16) as f64 * 100.0 / raw_alloc16 as f64;
    println!("SGM6_PROD_ENCODE_MAT raw_bytes={raw_alloc16} packed_bytes={packed_alloc16} saving_pct={saving_pct:.2} encode_us={encode_us:.2} materialize_us={materialize_us:.2}");

    // 2) Cold multi-allocation churn + ResidentCardLease exact accounting across 8 x 16 MiB inputs.
    let base_reserved = crate::shadow::card_reserved_bytes();
    let live_before = super::resident::live();
    let (up8, up8_ptr) = host.upload_buffer(PROD_BYTES as u64).unwrap();
    assert!(!up8_ptr.is_null());
    unsafe { std::ptr::copy_nonoverlapping(expected16.as_ptr(), up8_ptr, PROD_BYTES); }
    let mut packs = Vec::with_capacity(8);
    let mut packed_total = 0u64;
    for _ in 0..8 {
        let raw = host.uav_buffer(PROD_BYTES as u64).unwrap();
        let cl = host.new_list().unwrap();
        unsafe {
            cl.list.ResourceBarrier(&[crate::host::transition(&raw, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
            cl.list.CopyBufferRegion(&raw, 0, &up8, 0, PROD_BYTES as u64);
            cl.list.ResourceBarrier(&[crate::host::transition(&raw, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        }
        let job = super::resident::encode(host, &cl.list, &raw, PROD_BYTES as u64).expect("churn encode");
        cl.close();
        host.execute(&[&cl]);
        cl.reset();
        job.mark_complete();
        let p = job.finish(host).expect("churn packed");
        p.publish();
        packed_total += p.bytes();
        packs.push(p);
    }
    drop(up8);
    let raw_total = raw_alloc16 * 8;
    assert!(packed_total * 100 < raw_total * 60);
    assert_eq!(crate::shadow::card_reserved_bytes() - base_reserved, packed_total);
    assert_eq!(super::resident::live().0, live_before.0 + 8);
    for idx in [0usize, 7] {
        let t = packs[idx].prepare(host).unwrap();
        let cl = host.new_list().unwrap();
        t.record(&cl.list);
        unsafe {
            cl.list.ResourceBarrier(&[crate::host::transition(t.raw_resource(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            cl.list.CopyBufferRegion(&rb16, 0, t.raw_resource(), 0, PROD_BYTES as u64);
        }
        cl.close();
        host.execute(&[&cl]);
        cl.reset();
        unsafe {
            host.device.GetDeviceRemovedReason().unwrap();
            let mut ptr = std::ptr::null_mut();
            rb16.Map(0, None, Some(&mut ptr)).unwrap();
            assert!(!ptr.is_null());
            assert_eq!(std::slice::from_raw_parts(ptr.cast::<u8>(), PROD_BYTES), expected16.as_slice());
            rb16.Unmap(0, None);
        }
    }
    drop(packs);
    assert_eq!(crate::shadow::card_reserved_bytes(), base_reserved);
    assert_eq!(super::resident::live(), live_before);
    println!("SGM6_BUDGET_CHURN count=8 raw_total={raw_total} packed_total={packed_total} saved_bytes={} returned_exact=1", raw_total - packed_total);
    drop(rb16);

    // 3) Paired 24-block ABBA resident compressed-read timing benchmark vs Raw on 64 MiB buffers.
    let r_raw = reduce_reader(host, Codec::Raw).expect("reduce raw PSO");
    let r_for8 = reduce_reader(host, Codec::For8).expect("reduce FOR8 PSO");
    let r_for16 = reduce_reader(host, Codec::For16).expect("reduce FOR16 PSO");
    let reduce_bytes = ((MAX_LOGICAL / BLOCK_BYTES) * 4) as u64;
    let reduce_out = host.uav_buffer(reduce_bytes).unwrap();
    let reduce_rb = host.read_back_buffer(reduce_bytes).unwrap();
    const BLOCKS: usize = 24;
    const REPEATS: u32 = 16;

    let bytes8 = pattern(MAX_LOGICAL, 255, 0xFFFFFF00);
    let raw8 = upload(host, 10, &bytes8, false).unwrap();
    let gen8 = upload(host, 11, &bytes8, true).unwrap();
    assert_eq!(gen8.layout.codec, Codec::For8);
    assert_eq!(eval_reduce_hash(host, &raw8, &r_raw, &reduce_out, &reduce_rb), eval_reduce_hash(host, &gen8, &r_for8, &reduce_out, &reduce_rb));
    let for8_bytes = gen8.allocation;
    let raw_bytes = raw8.allocation;
    let (for8_base_us, for8_cand_us, for8_delta_pct) = measure_reduce_abba(host, (&raw8, &r_raw), (&gen8, &r_for8), &reduce_out, BLOCKS, REPEATS);
    let (_, _, aa0_pct) = measure_reduce_abba(host, (&raw8, &r_raw), (&raw8, &r_raw), &reduce_out, BLOCKS, REPEATS);
    let (_, _, aa1_pct) = measure_reduce_abba(host, (&gen8, &r_for8), (&gen8, &r_for8), &reduce_out, BLOCKS, REPEATS);
    drop(raw8);
    drop(gen8);

    let bytes16 = pattern(MAX_LOGICAL, 65535, 0xFFFF0000);
    let raw16_gen = upload(host, 12, &bytes16, false).unwrap();
    let gen16 = upload(host, 13, &bytes16, true).unwrap();
    assert_eq!(gen16.layout.codec, Codec::For16);
    assert_eq!(eval_reduce_hash(host, &raw16_gen, &r_raw, &reduce_out, &reduce_rb), eval_reduce_hash(host, &gen16, &r_for16, &reduce_out, &reduce_rb));
    let for16_bytes = gen16.allocation;
    let (for16_base_us, for16_cand_us, for16_delta_pct) = measure_reduce_abba(host, (&raw16_gen, &r_raw), (&gen16, &r_for16), &reduce_out, BLOCKS, REPEATS);
    drop(raw16_gen);
    drop(gen16);

    let mut random = vec![0u8; MAX_LOGICAL];
    let mut x = 0x12345678u32;
    for w in random.chunks_exact_mut(4) {
        x ^= x << 13; x ^= x >> 17; x ^= x << 5;
        w.copy_from_slice(&x.to_le_bytes());
    }
    let ctrl_raw = upload(host, 14, &random, false).unwrap();
    let ctrl_cand = upload(host, 15, &random, true).unwrap();
    assert_eq!(ctrl_cand.layout.codec, Codec::Raw);
    assert_eq!(eval_reduce_hash(host, &ctrl_raw, &r_raw, &reduce_out, &reduce_rb), eval_reduce_hash(host, &ctrl_cand, &r_raw, &reduce_out, &reduce_rb));
    let control_bytes = ctrl_cand.allocation;
    let (control_base_us, control_cand_us, control_delta_pct) = measure_reduce_abba(host, (&ctrl_raw, &r_raw), (&ctrl_cand, &r_raw), &reduce_out, BLOCKS, REPEATS);

    println!("SGM6_RESIDENT_ALLOC raw_bytes={raw_bytes} for8_bytes={for8_bytes} for16_bytes={for16_bytes} control_bytes={control_bytes}");
    println!("SGM6_RESIDENT_BENCH for8_base_us={for8_base_us:.2} for8_cand_us={for8_cand_us:.2} for8_delta_pct={for8_delta_pct:.2} for16_base_us={for16_base_us:.2} for16_cand_us={for16_cand_us:.2} for16_delta_pct={for16_delta_pct:.2} control_base_us={control_base_us:.2} control_cand_us={control_cand_us:.2} control_delta_pct={control_delta_pct:.2} aa0_pct={aa0_pct:.2} aa1_pct={aa1_pct:.2} exact=1");
}
