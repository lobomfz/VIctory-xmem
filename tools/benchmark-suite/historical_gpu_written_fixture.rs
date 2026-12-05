// Minimal, synthetic providers for the descriptors and fields read by the
// production GpuWritten implementation and its staging decision.

#[allow(non_camel_case_types, non_snake_case)]
pub(crate) struct D3D12_RESOURCE_DESC {
    Dimension: u32,
    MipLevels: u16,
    DepthOrArraySize: u16,
}

const D3D12_RESOURCE_DIMENSION_TEXTURE3D: u32 = 4;

#[allow(dead_code)] // Only revisions with a staging precheck read footprints.
struct Footprints(usize);

#[allow(dead_code)]
impl Footprints {
    fn len(&self) -> usize {
        self.0
    }
}

#[allow(dead_code)]
struct Staging {
    footprints: Footprints,
    first: u32,
    level0: u32,
}

#[allow(dead_code)]
struct Copy {
    gpu_written: GpuWritten,
}

#[allow(dead_code)]
struct PreludeUpload {
    staging: Staging,
    copy: Copy,
}

pub(super) fn exercise(
    levels: u16,
    layers: u16,
    first: u32,
    count: usize,
    submitted: u64,
    earlier: u64,
    later: u64,
) -> (u64, bool) {
    let gpu_written = GpuWritten::of(&D3D12_RESOURCE_DESC {
        Dimension: 3,
        MipLevels: levels,
        DepthOrArraySize: layers,
    });
    let mut submitted_bits = 0;
    let mut earlier_bits = 0;
    for sub in 0..64 {
        let mask = 1u64 << sub;
        if mask & (submitted | earlier | later) != 0 {
            let written = gpu_written.record(Some(sub));
            submitted_bits |= if mask & submitted != 0 { written } else { 0 };
            earlier_bits |= if mask & earlier != 0 { written } else { 0 };
        }
    }
    gpu_written.submit(submitted_bits);
    let coverage = gpu_written.submitted_of(first, count);
    let upload = PreludeUpload {
        staging: Staging {
            footprints: Footprints(count),
            first: first + 2,
            level0: 2,
        },
        copy: Copy { gpu_written },
    };
    (coverage, upload.needs_refresh(earlier_bits))
}
