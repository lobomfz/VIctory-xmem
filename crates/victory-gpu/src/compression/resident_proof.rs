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
