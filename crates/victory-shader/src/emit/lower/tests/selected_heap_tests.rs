use super::*;

fn indexed_heap_buffer_shader(use_phi: bool, d16: bool) -> Result<Lowered, crate::ShaderError> {
    let select = [
        0xF408_0202, 0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0
        0xF408_0302, 0xFA00_0020, // s_load_dwordx4 s[12:15], s[4:5], 32
        0xBF06_8001, // s_cmp_eq_u32 s1, 0
        0x8590_0C08, // s_cselect_b64 s[16:17], s[8:9], s[12:13]
        0x8592_0E0A, // s_cselect_b64 s[18:19], s[10:11], s[14:15]
    ];
    let phi = [
        0xBF06_8001, // s_cmp_eq_u32 s1, 0
        0xBF84_0003, // s_cbranch_scc0 to the second slot
        0xF408_0402, 0xFA00_0000, // s_load_dwordx4 s[16:19], s[4:5], 0
        0xBF82_0002, // s_branch to the join
        0xF408_0402, 0xFA00_0020, // s_load_dwordx4 s[16:19], s[4:5], 32
    ];
    let mut words = vec![
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xBE86_0302, // s_mov_b32 s6, s2: output table
        0xBE87_0380, // s_mov_b32 s7, 0
        0xF408_0503, 0xFA00_0000, // s_load_dwordx4 s[20:23], s[6:7], 0
        0x7E00_0281, // v_mov_b32 v0, 1: nonzero element index
    ];
    words.extend(if use_phi { phi } else { select });
    let load = if d16 {
        0xE204_2000 // buffer_load_format_d16_xy
    } else {
        0xE030_2000 // buffer_load_dword
    };
    words.extend([
        load, 0x8004_0100, // v1, v0, s[16:19], 0 idxen
        0xE070_0000, 0x8005_0100, // buffer_store_dword v1, off, s[20:23], 0
        S_ENDPGM,
    ]);
    let layout = vec![
        root(RootType::ResourceHeap, 0, 0),
        root(RootType::Constants, 1, 1),
        root(RootType::Table, 2, 2),
    ];
    let output = UsedResource {
        kind: ResourceType::Uav,
        root: RootType::Table,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 2,
        slot: 2,
    };
    lower_with(&words, layout, vec![output])
}

#[test]
fn indexed_heap_buffers_use_the_selected_views_stride() {
    use super::super::super::shader::{RECORDS_HERE, RECORDS_RESERVED, SLOT_STRIDES};

    for (use_phi, d16) in [(false, false), (true, false), (false, true), (true, true)] {
        for records in [0, (1 << 21) - 1 - RECORDS_RESERVED] {
            RECORDS_HERE.set(Some(records));
            let lowered = indexed_heap_buffer_shader(use_phi, d16);
            RECORDS_HERE.set(None);
            let lowered = lowered
                .unwrap_or_else(|e| panic!("phi={use_phi} d16={d16} records={records}: {e}"));
            assert_eq!(
                lowered.root_srvs.contains(&SLOT_STRIDES),
                records == 0,
                "phi={use_phi} d16={d16} records={records}",
            );
        }
    }
}

#[cfg(windows)]
#[test]
#[ignore = "requires a D3D12 device with Shader Model 6.6"]
fn indexed_heap_buffer_selection_reads_both_strides_on_card() {
    use super::super::super::host::{Dispatch, Host, Root, Stride, View};
    use super::super::super::shader::{RAW_VIEWS_HERE, RECORDS_HERE, SLOT_STRIDES, VIEW_INTEGER};
    use super::super::super::{HostShader, validator};
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R16G16_UINT, DXGI_FORMAT_R16G16B16A16_FLOAT,
    };

    let _card = super::super::super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let host = Host::new(false).expect("a D3D12 device");
    println!("adapter {:?}", host.adapter_name());
    let raw_views = [
        View::Buffer {
            data: &[11, 12, 13, 14, 15, 16],
            stride: Stride::Raw,
        },
        View::Buffer {
            data: &[21, 22, 23, 24, 25, 26],
            stride: Stride::Raw,
        },
        View::RawUav(1),
    ];
    let typed_views = [
        View::Buffer {
            data: &[0, 0xBEEF_1234, 0, 0],
            stride: Stride::Format(DXGI_FORMAT_R16G16_UINT, 4),
        },
        View::Buffer {
            data: &[0, 0, 0x4000_3C00, 0, 0, 0],
            stride: Stride::Format(DXGI_FORMAT_R16G16B16A16_FLOAT, 8),
        },
        View::RawUav(1),
    ];
    for (use_phi, d16) in [(false, false), (true, false), (false, true), (true, true)] {
        let (views, stride_words, expected) = if d16 {
            (
                &typed_views,
                [4 | VIEW_INTEGER, 8, 1],
                [0xBEEF_1234, 0x4000_3C00],
            )
        } else {
            (&raw_views, [8, 12, 1], [13, 24])
        };
        RECORDS_HERE.set(Some(0));
        RAW_VIEWS_HERE.set(Some(0));
        let lowered = indexed_heap_buffer_shader(use_phi, d16);
        RAW_VIEWS_HERE.set(None);
        RECORDS_HERE.set(None);
        let lowered = lowered.expect("selected heap buffer translates");
        let shader = HostShader {
            stage: HwStage::Cs,
            dxil: lowered.dxil,
            user_data: lowered.user_data,
            samplers: lowered.samplers,
            static_samplers: Vec::new(),
            root_cbvs: lowered.root_cbvs,
            root_srvs: lowered.root_srvs,
            root_uavs: lowered.root_uavs,
            root_indexed_views: Vec::new(),
            half_views: lowered.half_views,
        };
        assert_eq!(shader.root_srvs, [SLOT_STRIDES]);
        if let Ok(mut v) =
            validator::Validator::load(validator::Validator::default_path().as_deref())
        {
            v.validate(&mut shader.dxil.clone()).expect("DXIL validation");
        }
        let (root, pipeline) = host.compute_pipeline(&shader).expect("pipeline");
        for (selection, expected) in expected.into_iter().enumerate() {
            let mut user_data = vec![0; shader.user_data_dwords() as usize];
            for u in &shader.user_data {
                user_data[u.index as usize] = match (u.root, u.slot, u.dword) {
                    (RootType::Constants, 1, 0) => selection as u32,
                    (RootType::Table, 2, 0) => 64,
                    binding => panic!("unexpected root binding {binding:?}"),
                };
            }
            let output = host
                .dispatch(
                    &root,
                    &pipeline,
                    &Dispatch {
                        roots: vec![
                            (0, Root::Constants(user_data)),
                            (1, Root::View { srv: true, data: stride_words.to_vec() }),
                        ],
                        views,
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .expect("dispatch");
            assert_eq!(
                output,
                [vec![expected]],
                "phi={use_phi} d16={d16} selection={selection}",
            );
            println!("phi={use_phi} d16={d16} selection={selection} output={expected:#010x}");
        }
    }
}
