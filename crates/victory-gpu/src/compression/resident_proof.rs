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
}

fn allocation_size(host: &Host, buffer: &ID3D12Resource) -> u64 {
    let desc = unsafe { buffer.GetDesc() };
    let info = unsafe { host.device.GetResourceAllocationInfo(0, &[desc]) };
    assert!(info.SizeInBytes != u64::MAX && info.SizeInBytes >= desc.Width);
    info.SizeInBytes
}

fn upload(host: &Host, id: u64, bytes: &[u8], compress: bool) -> Option<Arc<Generation>> {
    // Limit before scanning; never pack mutable title storage or retain its pointer.
    Layout::new(bytes.len(), None)?;
    let prepared = if compress { analyze_for_upload(bytes) } else { None };
    let mut layout = Layout::new(bytes.len(), prepared.as_ref())?;
    // A small logical reduction is not enough: compare the device's actual
    // allocation requirements before choosing the resident representation.
    let mut buffer = host.uav_buffer(u64::from(layout.physical))?;
    let mut allocation = allocation_size(host, &buffer);
    if layout.codec != Codec::Raw {
        let mut raw_desc = unsafe { buffer.GetDesc() };
        raw_desc.Width = u64::from(layout.logical);
        let raw_alloc = unsafe { host.device.GetResourceAllocationInfo(0, &[raw_desc]) }.SizeInBytes;
        if raw_alloc == u64::MAX || allocation >= raw_alloc {
            drop(buffer);
            layout = Layout::new(bytes.len(), None)?;
            buffer = host.uav_buffer(u64::from(layout.physical))?;
            allocation = allocation_size(host, &buffer);
        }
    }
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
    Some(Arc::new(Generation { id, layout, buffer, allocation }))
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

fn reader(host: &Host, codec: Codec) -> Option<Pipeline> {
    let bits = match codec { Codec::Raw => 0, Codec::For8 => 8, Codec::For16 => 16 };
    compile_pipe(host, &format!("#define FOR_BITS {bits}\n{READER}"), "sgm6 resident reader proof")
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

fn check_window(
    host: &Host, source: &Arc<Generation>, pipe: &Pipeline,
    scratch: &ID3D12Resource, rb: &ID3D12Resource,
    expected: &[u8], first: u32, count: u32, stride: u32,
) {
    assert_eq!(source.layout.logical as usize, expected.len());
    assert!(count > 0 && count as usize <= WINDOW_BYTES / 4);
    let args = [first, count, stride, source.layout.logical / 4, source.layout.payload_off];
    // No original uncompressed resident buffer is required by this reader.
    // The small common output window is identical for all codec arms.
    let list = host.new_list().unwrap();
    unsafe {
        list.list.SetComputeRootSignature(&pipe.root);
        list.list.SetPipelineState(&pipe.pso);
        list.list.SetComputeRoot32BitConstants(0, 5, args.as_ptr().cast(), 0);
        list.list.SetComputeRootShaderResourceView(1, source.buffer.GetGPUVirtualAddress());
        list.list.SetComputeRootUnorderedAccessView(2, scratch.GetGPUVirtualAddress());
        list.list.Dispatch(count.div_ceil(256), 1, 1);
    }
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
            let at = first.wrapping_add((i as u32).wrapping_mul(stride)) % args[3];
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
    let raw = upload(host, 1, &bytes, false).unwrap();
    let raw_allocation = raw.allocation;
    check_window(host, &raw, &raw_reader, &scratch, &rb, &bytes, 255, 8193, 257);
    drop(raw);

    let old = upload(host, 1, &bytes, true).unwrap();
    assert_eq!(old.layout.codec, Codec::For8);
    assert!(old.allocation * 2 < raw_allocation);
    for first in (0..old.layout.logical / 4).step_by(WINDOW_BYTES / 4) {
        check_window(host, &old, &reader8, &scratch, &rb, &bytes, first, (WINDOW_BYTES / 4) as u32, 1);
    }
    let old_lease = Arc::clone(&old);
    let next_bytes = pattern(MAX_LOGICAL, 65535, 0xFFFF0000);
    let next = upload(host, 2, &next_bytes, true).unwrap();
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
    drop(old_lease);

    let mut random = vec![0u8; WINDOW_BYTES];
    let mut x = 0x12345678u32;
    for w in random.chunks_exact_mut(4) {
        x ^= x << 13; x ^= x >> 17; x ^= x << 5;
        w.copy_from_slice(&x.to_le_bytes());
    }
    let fallback = upload(host, 3, &random, true).unwrap();
    assert_eq!(fallback.layout.codec, Codec::Raw);
    check_window(host, &fallback, &raw_reader, &scratch, &rb, &random, 0, (WINDOW_BYTES / 4) as u32, 1);
    println!("SGM6_RESIDENT_PROOF exact=1 generation_lease=1 raw_fallback=1 raw_allocation={raw_allocation} for8_allocation={old_allocation} for16_allocation={}", next.allocation);
}
