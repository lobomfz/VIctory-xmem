//! Read back tagged 2D and 3D mip texels after explicit gradient samples.

use super::host::{Dispatch, Host, Root, View};
use super::intersect_tests::build_compute_shader;
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use windows::Win32::Graphics::Direct3D12::*;

#[test]
fn image_gradients_keep_full_words_with_a16() {
    check_image_gradients(false);
}

#[test]
fn image_gradients_unpack_half_words_with_g16() {
    check_image_gradients(true);
}

fn check_image_gradients(g16: bool) {
    let program = |op: u32, dim: u32, a16: bool, addr: &[u32]| {
        let mut words = vec![
            0xBE81_0380,
            0xBE83_0380, // high dwords of descriptor-table addresses
            0xF40C_0400,
            0xFA00_0000, // texture SRV in s[16:23]
            0xF408_0300,
            0xFA00_0020, // output UAV in s[12:15]
            0xF408_0601,
            0xFA00_0000, // sampler in s[24:27]
            0x7E1E_0280, // v15 = 0, output byte offset
        ];
        for (reg, &value) in addr.iter().enumerate() {
            words.extend([0x7E00_02FF | (reg as u32) << 17, value]);
        }
        words.extend([
            0xF000_0100 | (op & 0x7F) << 18 | (op >> 7) | dim << 3,
            0x00C4_0A00 | u32::from(a16) << 30,
            0xE070_1000,
            0x8003_0A0F, // store v10 at the output offset
            0xBF81_0000,
        ]);
        let table = |slot, user_data| RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data,
            slot,
        };
        let resource = |kind, at, dwords, slot, user_data| UsedResource {
            kind,
            root: RootType::Table,
            table_offset_dwords: at,
            lower_bound: 0,
            stride: 0,
            dwords,
            user_data,
            slot,
        };
        NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 16,
            layout: vec![table(0, 0), table(1, 2)],
            used: vec![
                resource(ResourceType::Srv, 0, 8, 0, 0),
                resource(ResourceType::Uav, 8, 4, 0, 0),
                resource(ResourceType::Sampler, 0, 4, 1, 2),
            ],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 3 << 1,
                threads: [1, 1, 1],
            }),
            code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
        }
    };
    // Gradients x then y, then the coordinates and clamp; as f16, 1/16,
    // 19/32, 0.3125, 0.75 and 4 are 0x2C00, 0x38C0, 0x3500, 0x3A00 and
    // 0x4400.
    let f = f32::to_bits;
    let addr = |g16: bool, a16: bool, cl: bool| {
        let mut a = if g16 {
            vec![0x2C00, 0x38C0_0000]
        } else {
            vec![f(1.0 / 16.0), 0, 0, f(19.0 / 32.0)]
        };
        match (a16, cl) {
            (false, false) => a.extend([f(0.3125), f(0.75)]),
            (false, true) => a.extend([f(0.3125), f(0.75), f(4.0)]),
            (true, false) => a.push(0x3A00_3500),
            (true, true) => a.extend([0x3A00_3500, 0x4400]),
        }
        a
    };
    let at = |level: u32, x: u32, y: u32| (1000 * level + 64 * y + x) as f32;
    let lower = |label: &str, native: &NativeProgram| {
        build_compute_shader(native)
            .unwrap_or_else(|e| panic!("{label}: {e}"))
            .0
    };
    // image_sample_d (0x22), _d_cl (0x23), and their `_g16` forms (0xA2,
    // 0xA3), 2D.
    let mut cases = Vec::new();
    for (cl, g16, a16) in (0..4).map(|k| (k & 2 != 0, g16, k & 1 != 0)) {
        let op = 0x22 | u32::from(cl) | u32::from(g16) << 7;
        let label = format!(
            "image_sample_d{}{}{}",
            if cl { "_cl" } else { "" },
            if g16 { "_g16" } else { "" },
            if a16 { " a16" } else { "" }
        );
        let shader = lower(&label, &program(op, 1, a16, &addr(g16, a16, cl)));
        let want = if cl { at(4, 1, 0) } else { at(3, 2, 1) };
        cases.push((label, shader, want));
    }
    // At 16x8x32, dPdx=(1/32, 0, 1/16) spans just over two texels
    // (mip 1); dPdy=(0, 1/16, -1/8) spans just over four (mip 2).
    // Only the named direction is active. Each packed direction's z
    // occupies its own VGPR, with an intentionally nonzero unused half.
    let tag = |level: u32, x: u32, y: u32, z: u32| (10000 * level + 100 * z + 16 * y + x) as f32;
    let mut volume_cases = Vec::new();
    for (dir, dx, dy, dx16, dy16, expected) in [
        (
            "dx",
            [1.0 / 32.0, 0.0, 1.0 / 16.0],
            [0.0; 3],
            [0x2800, 0x4400_2c00],
            [0, 0x4400_0000],
            tag(1, 2, 2, 9),
        ),
        (
            "dy",
            [0.0; 3],
            [0.0, 1.0 / 16.0, -1.0 / 8.0],
            [0, 0x4400_0000],
            [0x2c00_0000, 0x4400_b000],
            tag(2, 1, 1, 4),
        ),
    ] {
        for (cl, g16, a16) in (0..4).map(|k| (k & 2 != 0, g16, k & 1 != 0)) {
            let mut addr = Vec::new();
            if g16 {
                addr.extend(dx16);
                addr.extend(dy16);
            } else {
                addr.extend(dx.map(f));
                addr.extend(dy.map(f));
            }
            // u=11/32, v=11/16, w=19/32; clamp=3 shares w's VGPR under a16.
            if a16 {
                addr.extend([0x3980_3580, (if cl { 0x4200_0000 } else { 0 }) | 0x38c0]);
            } else {
                addr.extend([f(11.0 / 32.0), f(11.0 / 16.0), f(19.0 / 32.0)]);
                if cl {
                    addr.push(f(3.0));
                }
            }
            let label = format!("3D {dir} cl={cl} g16={g16} a16={a16}");
            let op = 0x22 | u32::from(cl) | u32::from(g16) << 7;
            let shader = lower(&label, &program(op, 2, a16, &addr));
            volume_cases.push((label, shader, if cl { tag(3, 0, 0, 2) } else { expected }));
        }
    }
    let samplers = [D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxAnisotropy: 1,
        MaxLOD: f32::MAX,
        ..Default::default()
    }];
    let mut texels = Vec::new();
    for level in 0..5 {
        for y in 0..16 >> level {
            for x in 0..64 >> level {
                texels.push([at(level, x, y), 0.0, 0.0, 1.0]);
            }
        }
    }
    let views = [View::TextureMips(64, 16, 5, &texels), View::RawUav(1)];
    let mut voxels = Vec::new();
    for level in 0..4 {
        for z in 0..32 >> level {
            for y in 0..8 >> level {
                for x in 0..16 >> level {
                    voxels.push([tag(level, x, y, z), 0.0, 0.0, 1.0]);
                }
            }
        }
    }
    let volume_views = [View::Volume(16, 8, 32, 4, &voxels), View::RawUav(1)];

    let mut ran = 0;
    for (adapter, warp) in [("hardware", false), ("warp", true)] {
        let Ok(host) = Host::new(warp) else {
            eprintln!("no SM 6.6 {adapter} device; skipped");
            continue;
        };
        for ((label, shader, want), views) in cases
            .iter()
            .map(|case| (case, &views))
            .chain(volume_cases.iter().map(|case| (case, &volume_views)))
        {
            let (root, pso) = host
                .compute_pipeline(shader)
                .unwrap_or_else(|e| panic!("{adapter} {label}: {e}"));
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &Dispatch {
                        roots: vec![(
                            0,
                            Root::Constants(vec![0; shader.user_data_dwords() as usize]),
                        )],
                        views,
                        samplers: &samplers,
                        groups: [1, 1, 1],
                    },
                )
                .unwrap_or_else(|e| panic!("{adapter} {label}: {e}"));
            assert_eq!(f32::from_bits(out[0][0]), *want, "{adapter}: {label}");
            eprintln!("{adapter}: verified {label}");
        }
        ran += 1;
    }
    assert!(ran > 0, "no SM 6.6 device");
}
