use victory_formats::texture::{Dimension, Pipes, Swizzle, TextureDesc};
use victory_shader::dxbc::{self, FourCC};

/// Deterministic xorshift64* PRNG so all suites use identical seeded inputs.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    pub fn next_f32(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 / (1u32 << 24) as f32
    }

    pub fn range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
}

/// Builds a synthetic `DXBC` container holding an `ACCC` (`FSPX` v1) compute
/// shader with valid packet/code/metadata/root-flags sections accepted by
/// `victory_shader::emit::translate`.
pub fn build_fspx_compute_container(
    words: &[u32],
    user_sgprs: u8,
    wave64: bool,
    table_sgpr: Option<u8>,
    srv_table_offset_dwords: Option<u32>,
    uav_table_offset_dwords: Option<u32>,
    sampler_sgpr: Option<u8>,
) -> Vec<u8> {
    build_fspx_compute_container_full(
        words,
        user_sgprs,
        wave64,
        table_sgpr,
        srv_table_offset_dwords,
        uav_table_offset_dwords,
        sampler_sgpr,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_fspx_compute_container_full(
    words: &[u32],
    user_sgprs: u8,
    wave64: bool,
    table_sgpr: Option<u8>,
    srv_table_offset_dwords: Option<u32>,
    uav_table_offset_dwords: Option<u32>,
    sampler_sgpr: Option<u8>,
    root_constants: Option<(u8, u8)>,
) -> Vec<u8> {
    build_fspx_compute_with_root_uav(
        words, user_sgprs, wave64, table_sgpr, srv_table_offset_dwords,
        uav_table_offset_dwords, sampler_sgpr, root_constants, None, false,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_fspx_compute_with_root_uav(
    words: &[u32],
    user_sgprs: u8,
    wave64: bool,
    table_sgpr: Option<u8>,
    srv_table_offset_dwords: Option<u32>,
    uav_table_offset_dwords: Option<u32>,
    sampler_sgpr: Option<u8>,
    root_constants: Option<(u8, u8)>,
    root_uav: Option<u8>,
    group_id_x: bool,
) -> Vec<u8> {
    const FSPX_VERSION: u32 = 1;
    const FSPX_HEADER: usize = 0x10;
    const FSPX_PACKET: u32 = 0;
    const FSPX_CODE: u32 = 6;
    const FSPX_METADATA: u32 = 7;
    const FSPX_ROOT_FLAGS: u32 = 0x7F;
    const PACKET_THREADS: usize = 0x0c;
    const PACKET_FLAGS: usize = 0x12;
    const PACKET_WAVE32: u16 = 1 << 4;
    const PACKET_RSRC1: usize = 0x14;
    const PACKET_RSRC2: usize = 0x18;
    const FSPX_RECORDS: usize = 0x18;
    const FSPX_RECORD: usize = 32;

    let mut packet = [0u8; PACKET_RSRC2 + 4];
    let threads_x: u16 = if wave64 { 64 } else { 32 };
    packet[PACKET_THREADS..PACKET_THREADS + 2].copy_from_slice(&threads_x.to_le_bytes());
    packet[PACKET_THREADS + 2..PACKET_THREADS + 4].copy_from_slice(&1u16.to_le_bytes());
    packet[PACKET_THREADS + 4..PACKET_THREADS + 6].copy_from_slice(&1u16.to_le_bytes());
    if !wave64 {
        packet[PACKET_FLAGS..PACKET_FLAGS + 2].copy_from_slice(&PACKET_WAVE32.to_le_bytes());
    }
    // 7 VGPR granules -> 32/64 VGPRs
    packet[PACKET_RSRC1..PACKET_RSRC1 + 4].copy_from_slice(&7u32.to_le_bytes());
    let rsrc2 = (u32::from(user_sgprs) << 1) | (u32::from(group_id_x) << 7);
    packet[PACKET_RSRC2..PACKET_RSRC2 + 4].copy_from_slice(&rsrc2.to_le_bytes());

    let mut records = Vec::<[u8; FSPX_RECORD]>::new();
    let push_rec = |records: &mut Vec<[u8; FSPX_RECORD]>,
                    res_type: u8,
                    root_type: u8,
                    table_off: u32,
                    reg: u32,
                    dim: u32,
                    dwords: u8,
                    sgpr: u8,
                    slot: u8| {
        let mut r = [0u8; FSPX_RECORD];
        r[0] = 0x41;
        r[4] = res_type;
        r[5] = root_type;
        r[8..12].copy_from_slice(&table_off.to_le_bytes());
        r[12..16].copy_from_slice(&reg.to_le_bytes());
        r[16..20].copy_from_slice(&dim.to_le_bytes());
        r[20] = dwords;
        r[21] = sgpr;
        r[22] = slot;
        r[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        records.push(r);
    };
    if let Some(sgpr) = table_sgpr {
        if let Some(off) = srv_table_offset_dwords {
            push_rec(&mut records, 0, 3, off, 0, 1, 4, sgpr, 0);
        }
        if let Some(off) = uav_table_offset_dwords {
            push_rec(&mut records, 3, 3, off, 0, 1, 4, sgpr, 0);
        }
    }
    if let Some(sgpr) = sampler_sgpr {
        push_rec(&mut records, 1, 3, 0, 0, 0, 4, sgpr, 1);
    }
    if let Some((sgpr, dwords)) = root_constants {
        push_rec(&mut records, 2, 0, 0, 0, 0, dwords, sgpr, 2);
    }
    if let Some(sgpr) = root_uav {
        push_rec(&mut records, 3, 1, 0, 0, 1, 4, sgpr, 0);
    }

    let mut metadata = vec![0u8; FSPX_RECORDS];
    metadata[0..4].copy_from_slice(&0x403u32.to_le_bytes());
    metadata[8..12].copy_from_slice(&(words.len() as u32).to_le_bytes());
    metadata[20] = 0x40;
    metadata[21] = 0;
    metadata[22] = records.len() as u8;
    for r in &records {
        metadata.extend_from_slice(r);
    }
    let mut end = [0u8; FSPX_RECORD];
    end[0] = 0x43;
    metadata.extend_from_slice(&end);
    let declared_size = (metadata.len() - 0x14) as u32;
    metadata[4..8].copy_from_slice(&declared_size.to_le_bytes());

    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let flags = 0u32.to_le_bytes();
    let entries: [(u32, &[u8]); 4] = [
        (FSPX_PACKET, &packet),
        (FSPX_CODE, &code),
        (FSPX_METADATA, &metadata),
        (FSPX_ROOT_FLAGS, &flags),
    ];
    let mut fspx = vec![0u8; FSPX_HEADER + 16 * entries.len()];
    fspx[..4].copy_from_slice(b"FSPX");
    fspx[4..8].copy_from_slice(&FSPX_VERSION.to_le_bytes());
    fspx[8..12].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    for (i, (kind, bytes)) in entries.into_iter().enumerate() {
        let index = FSPX_HEADER + 16 * i;
        let offset = fspx.len() as u32;
        fspx[index..index + 4].copy_from_slice(&kind.to_le_bytes());
        fspx[index + 4..index + 8].copy_from_slice(&offset.to_le_bytes());
        fspx[index + 8..index + 12].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        fspx.extend_from_slice(bytes);
    }
    let total_size = fspx.len() as u32;
    fspx[12..16].copy_from_slice(&total_size.to_le_bytes());

    dxbc::build(&[(FourCC(*b"ACCC"), &fspx)])
}

/// Writes lane + 1 at each of 32 consecutive dwords of a raw root UAV.
pub(crate) fn portable_root_uav() -> Vec<u8> {
    let words = [
        0xBE82_03C1, // s_mov_b32 s2, -1
        0xBE83_0380, // s_mov_b32 s3, 0
        0x4A02_0081, // v_add_nc_u32 v1, 1, v0
        0x3404_0082, // v_lshlrev_b32 v2, 2, v0
        0xE070_1000, 0x8000_0102, // buffer_store_dword v1, v2, s[0:3], 0 offen
        0xBF81_0000, // s_endpgm
    ];
    build_fspx_compute_with_root_uav(&words, 2, false, None, None, None, None, None, Some(0), false)
}

#[test]
fn portable_root_uav_uses_the_production_root_view_abi() {
    let shader = victory_shader::emit::translate(&portable_root_uav()).unwrap();
    assert_eq!(shader.root_uavs, [0]);
}

/// Each group gets its own guest page and each lane its own 64-byte record.
/// The crossing case accesses the end of the preceding page in lane zero.
pub(crate) fn portable_guest_pages(crosses_page: bool) -> Vec<u8> {
    let mut words = vec![
        0x7E02_0200, // v_mov_b32 v1, s0 (workgroup X)
        0x4A02_0281, // v_add_nc_u32 v1, 1, v1 (leave room for the preceding page)
        0x3402_028A, // v_lshlrev_b32 v1, 10, v1 (records per page)
        0x3804_0300, // v_or_b32 v2, v0, v1 (record index)
        0x3404_0486, // v_lshlrev_b32 v2, 6, v2 (byte offset)
        0x7E06_0284, // v_mov_b32 v3, 4 (upper guest address bits)
    ];
    let offsets = [0, if crosses_page { -4 } else { 8 }, 24, 8];
    for offset in offsets {
        let imm = (offset as u32) & 0x1fff;
        words.extend([
            0xDC30_8000 | imm,
            0x047D_0002, // global_load_dword v4, v[2:3], off
            0xBF8C_0070, // s_waitcnt vmcnt(0) lgkmcnt(0)
            0x4A08_0881, // v_add_nc_u32 v4, 1, v4
            0xDC70_8000 | imm,
            0x007D_0402, // global_store_dword v[2:3], v4, off
            0xBF8C_0070, // s_waitcnt vmcnt(0) lgkmcnt(0)
        ]);
    }
    words.push(0xBF81_0000); // s_endpgm
    build_fspx_compute_with_root_uav(&words, 0, false, None, None, None, None, None, None, true)
}

#[test]
fn portable_guest_pages_uses_the_production_memory_abi() {
    use victory_shader::RootType;

    for crosses_page in [false, true] {
        let shader = victory_shader::emit::translate(&portable_guest_pages(crosses_page)).unwrap();
        assert_eq!(shader.root_srvs, [254]); // Guest-page directory
        assert_eq!(shader.root_uavs, [253]); // Missing-page faults
        assert!(shader.user_data.iter().any(|d| d.root == RootType::Other(0x100))); // Memory heap base
        let dxil = crate::dxil_inspect::inspect_dxil(&shader.dxil).unwrap();
        assert!(dxil.structural_valid);
        assert!(dxil.directory_loads > 0);
    }
}

pub struct SyntheticShaderCorpus {
    pub items: Vec<(&'static str, Vec<u8>)>,
}

/// Deterministic corpus of synthetic FSPX/DXBC shaders exercising ALU,
/// dependent scalar/buffer loads, waterfall descriptor selection, and
/// wave64 cross-lane execution.
pub fn synthetic_shader_corpus() -> SyntheticShaderCorpus {
    // 1. ALU + EXEC mask narrowing
    let mut alu_words = Vec::new();
    for i in 0..8u32 {
        alu_words.push(0x7DA4_0080 | (i << 9)); // v_cmpx_eq_u32 exec, 0, v[i]
        alu_words.extend(std::iter::repeat_n(0x4A00_0081, 12)); // v_add_nc_u32 v0, 1, v0
    }
    alu_words.push(0xBF81_0000); // s_endpgm
    let alu = build_fspx_compute_container(&alu_words, 2, false, None, None, None, None);

    // 2. Dependent buffer loads through root table descriptor + raw store
    let dep_words: &[u32] = &[
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0
        0xF408_0302,
        0xFA00_0010, // s_load_dwordx4 s[12:15], s[4:5], 0x10
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x3404_0082, // v_lshlrev_b32 v2, 2, v0
        0xE030_1000,
        0x8002_0102, // buffer_load_dword v1, v2, s[8:11], 0 offen
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0x4A02_0284, // v_add_nc_u32 v1, 4, v1
        0xE070_1000,
        0x8003_0102, // buffer_store_dword v1, v2, s[12:15], 0 offen
        0xBF81_0000, // s_endpgm
    ];
    let dep = build_fspx_compute_container(
        dep_words,
        2,
        false,
        Some(0),
        Some(0),
        Some(4),
        None,
    );

    // 3. Waterfall loop over per-lane indexed descriptor offset
    let waterfall_words: &[u32] = &[
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xBE86_0301, // s_mov_b32 s6, s1
        0xBE87_0380, // s_mov_b32 s7, 0
        0xF408_0203,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[6:7], 0x0
        0xF408_0A02,
        0xFA00_0040, // s_load_dwordx4 s[40:43], s[4:5], 0x40
        0x7E04_0D00, // v_cvt_f32_u32 v2, v0
        0x7E06_0302, // v_mov_b32 v3, v2
        0x3420_0082, // v_lshlrev_b32 v16, 2, v0
        0x360E_0081, // v_and_b32 v7, 1, v0
        0x340E_0E85, // v_lshlrev_b32 v7, 5, v7
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xBE97_037E, // s_mov_b32 s23, exec_lo
        0xBE95_037E, // s_mov_b32 s21, exec_lo
        0x7E28_0507, // v_readfirstlane_b32 s20, v7
        0x7DA4_0E14, // v_cmpx_eq_u32 exec_lo, s20, v7
        0xF40C_0302,
        0x2800_0000, // s_load_dwordx8 s[12:19], s[4:5], s20
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xF09C_0F08,
        0x0043_0C02, // image_sample_lz v[12:15], v[2:3], s[12:19], s[8:11]
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0xBE95_4715, // s_andn2_wrexec_b32 s21, s21
        0xBF89_FFF6, // s_cbranch_execnz -> loop
        0xBEFE_0317, // s_mov_b32 exec_lo, s23
        0xE070_1000,
        0x800A_0C10, // buffer_store_dword v12, v16, s[40:43], 0 offen
        0xBF81_0000, // s_endpgm
    ];
    let waterfall = build_fspx_compute_container(
        waterfall_words,
        2,
        false,
        Some(0),
        Some(0),
        Some(16),
        Some(1),
    );

    // 4. Wave64 program (translated to host wave32/64 paths)
    let wave64_words: &[u32] = &[
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E02_0281, // v_mov_b32 v1, 1
        0x3404_0282, // v_lshlrev_b32 v2, 2, v1
        0x3406_0082, // v_lshlrev_b32 v3, 2, v0
        0xE070_1000,
        0x8002_0203, // buffer_store_dword v2, v3, s[8:11], 0 offen
        0xBF81_0000, // s_endpgm
    ];
    let wave64 = build_fspx_compute_container(
        wave64_words,
        2,
        true,
        Some(0),
        None,
        Some(0),
        None,
    );

    let guest_clusters = guest_load_cluster_container();

    SyntheticShaderCorpus {
        items: vec![
            ("alu_exec_masks", alu),
            ("dependent_buffer_loads", dep),
            ("descriptor_waterfall", waterfall),
            ("wave64_store", wave64),
            ("guest_load_clusters", guest_clusters),
        ],
    }
}

fn build_guest_load_cluster_program(
    align_mask: u32,
    low_or: u32,
    loads: &[(u32, u32)],
    store_reg: u32,
) -> Vec<u8> {
    let mut words = vec![
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0 (UAV)
        0x7E02_02FF,
        align_mask,  // v_mov_b32 v1, literal(align_mask) -> proven trailing_zeros in bitcode::low_bits_of
        0x3604_0300, // v_and_b32 v2, v0, v1 (dynamic term keeps resource::track on MEMORY path)
        0x7E06_0284, // v_mov_b32 v3, 4 (high bits inside [4G, 128G))
    ];
    if low_or != 0 {
        words.extend([
            0x7E02_02FF,
            low_or,      // v_mov_b32 v1, literal(low_or)
            0x3804_0302, // v_or_b32 v2, v2, v1
        ]);
    }
    for &(dst, offset) in loads {
        // global_load_dword v[dst], v[2:3], off offset:offset
        words.extend([0xDC30_8000 | offset, (dst << 24) | 0x007D_0002]);
    }
    words.push(0xBF8C_0070); // s_waitcnt vmcnt(0) lgkmcnt(0)
    let first_dst = loads.first().map(|l| l.0).unwrap_or(store_reg);
    if first_dst != store_reg {
        words.push(0x7E00_0300 | (store_reg << 17) | first_dst); // v_mov_b32 v[store_reg], v[first_dst]
    }
    for &(dst, _) in loads.iter().skip(1) {
        if dst != store_reg {
            // v_add_nc_u32 v[store_reg], v[dst], v[store_reg]
            words.push(0x4A00_0100 | (store_reg << 17) | (store_reg << 9) | dst);
        }
    }
    words.extend([
        0x3428_0082, // v_lshlrev_b32 v20, 2, v0
        0xE070_1000,
        0x8002_0014 | (store_reg << 8), // buffer_store_dword v[store_reg], v20, s[8:11], 0 offen
        0xBF81_0000, // s_endpgm
    ]);
    build_fspx_compute_container(&words, 2, false, Some(0), None, Some(0), None)
}

/// Qualifying synthetic FSPX compute containers matching PR #305's actual
/// same-page clustering preconditions (`low_bits_of`, contiguous/sparse runs <= 8).
pub fn guest_load_cluster_qualifying_containers() -> Vec<(&'static str, Vec<u8>)> {
    let contig_8: Vec<(u32, u32)> = (0..8u32).map(|i| (4 + i, 4 * i)).collect();
    let contig_4: Vec<(u32, u32)> = (0..4u32).map(|i| (4 + i, 4 * i)).collect();
    let sparse_3 = vec![(4, 0), (5, 8), (6, 24)];
    vec![
        (
            "cluster_8_contiguous",
            build_guest_load_cluster_program(0xFFFF_FF80, 0, &contig_8, 4),
        ),
        (
            "cluster_4_contiguous",
            build_guest_load_cluster_program(0xFFFF_FF80, 0, &contig_4, 4),
        ),
        (
            "cluster_3_sparse_gaps",
            build_guest_load_cluster_program(0xFFFF_FF80, 0, &sparse_3, 4),
        ),
    ]
}

/// Rejected PR #305 boundary cases (page crossing, overlapping destinations,
/// out-of-order offsets, >256B span) that must remain byte-identical.
pub fn guest_load_cluster_rejected_containers() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (
            "rejected_page_cross",
            build_guest_load_cluster_program(0xFFFF_FF80, 124, &[(4, 0), (5, 4)], 4),
        ),
        (
            "rejected_overlap_dst",
            build_guest_load_cluster_program(0xFFFF_FF80, 0, &[(4, 0), (4, 4)], 4),
        ),
        (
            "rejected_out_of_order",
            build_guest_load_cluster_program(0xFFFF_FF80, 0, &[(4, 4), (5, 0)], 4),
        ),
        (
            "rejected_span_gt_256",
            build_guest_load_cluster_program(0xFFFF_FF80, 0, &[(4, 0), (5, 256)], 4),
        ),
    ]
}

/// Builds a primary qualifying FSPX compute container for PR #305 guest-load clustering.
pub fn guest_load_cluster_container() -> Vec<u8> {
    guest_load_cluster_qualifying_containers()
        .into_iter()
        .next()
        .map(|(_, b)| b)
        .unwrap_or_default()
}

/// Qualifying synthetic FSPX compute containers for PR #302 (`s_load_dwordx4`
/// with dispatch-uniform user-data SGPR guest addresses `s[2:3]`).
pub fn uniform_guest_load_qualifying_containers() -> Vec<(&'static str, Vec<u8>)> {
    // user_sgprs = 4: s0 = root UAV table, s[2:3] = user-data guest 64-bit address (no root param -> MEMORY).
    let user_data_words = [
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0 (root UAV)
        0xF408_0301,
        0xFA00_0000, // s_load_dwordx4 s[12:15], s[2:3], 0x0 (uniform user-data guest load 1)
        0xF408_0401,
        0xFA00_0040, // s_load_dwordx4 s[16:19], s[2:3], 0x40 (uniform user-data guest load 2)
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E04_020C, // v_mov_b32 v2, s12
        0x4A04_0410, // v_add_nc_u32 v2, s16, v2
        0x3428_0082, // v_lshlrev_b32 v20, 2, v0
        0xE070_1000,
        0x8002_0214, // buffer_store_dword v2, v20, s[8:11], 0 offen
        0xBF81_0000, // s_endpgm
    ];
    let uniform_user = build_fspx_compute_container_full(
        &user_data_words,
        4,
        false,
        Some(0),
        None,
        Some(0),
        None,
        Some((2, 2)),
    );
    vec![("uniform_user_data_smem_guest", uniform_user)]
}

/// Rejected PR #302 scalar guest load where the address depends on `v_readfirstlane_b32`
/// (non-user-data / dynamic address), forcing fallback to nonuniform handle selection.
pub fn uniform_guest_load_rejected_containers() -> Vec<(&'static str, Vec<u8>)> {
    let dynamic_words = [
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0 (root UAV)
        0x7E04_0500, // v_readfirstlane_b32 s2, v0 (not proven user-data / literal)
        0xBE83_0384, // s_mov_b32 s3, 4
        0xF408_0301,
        0xFA00_0000, // s_load_dwordx4 s[12:15], s[2:3], 0x0
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E04_020C, // v_mov_b32 v2, s12
        0x3428_0082, // v_lshlrev_b32 v20, 2, v0
        0xE070_1000,
        0x8002_0214, // buffer_store_dword v2, v20, s[8:11], 0 offen
        0xBF81_0000, // s_endpgm
    ];
    let dynamic =
        build_fspx_compute_container(&dynamic_words, 4, false, Some(0), None, Some(0), None);
    vec![("rejected_dynamic_smem_guest", dynamic)]
}

fn build_cluster_load_test_shader(
    preamble: &[u32],
    loads: &[(u32, u32, Option<u8>)],
    user_data: bool,
) -> Vec<u8> {
    let mut words = vec![
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0 (root UAV)
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
    ];
    words.extend_from_slice(preamble);
    for &(dst, offset, saddr_sgpr) in loads {
        let saddr_bits = saddr_sgpr.map_or(0x007D_0000, |s| u32::from(s) << 16);
        words.extend([0xDC30_8000 | offset, (dst << 24) | saddr_bits | 2]);
    }
    words.push(0xBF8C_0070); // s_waitcnt vmcnt(0) lgkmcnt(0)
    let first_dst = loads.first().map_or(8, |&(d, _, _)| d);
    if first_dst != 12 {
        words.push(0x7E00_0300 | (12 << 17) | first_dst); // v_mov_b32 v12, v[first_dst]
    }
    for &(dst, _, _) in loads.iter().skip(1) {
        if dst != 12 {
            // v_add_nc_u32 v12, v[dst], v12
            words.push(0x4A00_0100 | (12 << 17) | (12 << 9) | dst);
        }
    }
    words.extend([
        0x3428_0082, // v_lshlrev_b32 v20, 2, v0
        0xE070_1000,
        0x8002_0C14, // buffer_store_dword v12, v20, s[8:11], 0 offen
        0xBF81_0000, // s_endpgm
    ]);
    if user_data {
        build_fspx_compute_container_full(
            &words,
            4,
            false,
            Some(0),
            None,
            Some(0),
            None,
            Some((2, 2)),
        )
    } else {
        build_fspx_compute_container(&words, 2, false, Some(0), None, Some(0), None)
    }
}

/// Qualifying synthetic FSPX compute containers matching PR #351 (`v_lshlrev+v_add`,
/// `v_mul_lo` strided addressing, and GFX10 `saddr` aligned SGPR base + VGPR offset).
pub fn guest_load_cluster_extended_qualifying_containers() -> Vec<(&'static str, Vec<u8>)> {
    let loads_4: Vec<(u32, u32, Option<u8>)> = (0..4u32).map(|k| (12 + k, 4 * k, None)).collect();
    let saddr_4: Vec<(u32, u32, Option<u8>)> = (0..4u32).map(|k| (12 + k, 4 * k, Some(4))).collect();
    let shifted = build_cluster_load_test_shader(
        &[
            0x3404_0084, // v_lshlrev_b32 v2, 4, v0
            0x7E08_02FF,
            0x0000_1000, // v_mov_b32 v4, 0x1000
            0x7E06_0284, // v_mov_b32 v3, 4
            0x4A04_0504, // v_add_nc_u32 v2, v4, v2
        ],
        &loads_4,
        false,
    );
    let mul_strided = build_cluster_load_test_shader(
        &[
            0xD569_0002,
            0x0001_2100, // v_mul_lo_u32 v2, v0, 16
            0x7E06_0284, // v_mov_b32 v3, 4
        ],
        &loads_4,
        false,
    );
    let saddr_aligned = build_cluster_load_test_shader(
        &[
            0x8704_FF02,
            0xFFFF_FF80, // s_and_b32 s4, s2, 0xffff_ff80 (user-data SGPR aligned)
            0xBE85_0303, // s_mov_b32 s5, s3
            0x3404_0084, // v_lshlrev_b32 v2, 4, v0
        ],
        &saddr_4,
        true,
    );
    vec![
        ("cluster_4_shifted_add", shifted),
        ("cluster_4_mul_stride", mul_strided),
        ("cluster_4_saddr", saddr_aligned),
    ]
}

/// Rejected PR #351 `saddr` boundary cases (stride-crossing base, page-crossing base)
/// that must remain byte-identical with guest-load clustering enabled.
pub fn guest_load_cluster_extended_rejected_containers() -> Vec<(&'static str, Vec<u8>)> {
    let saddr_2 = [(12, 0, Some(4)), (13, 4, Some(4))];
    let stride_cross = build_cluster_load_test_shader(
        &[
            0x8704_FF02,
            0xFFFF_FF00, // s_and_b32 s4, s2, 0xffff_ff00
            0x8804_FF04,
            60,          // s_or_b32 s4, s4, 60 (crosses 16-byte stride with v0 << 4)
            0xBE85_0303, // s_mov_b32 s5, s3
            0x3404_0084, // v_lshlrev_b32 v2, 4, v0
        ],
        &saddr_2,
        true,
    );
    let page_cross = build_cluster_load_test_shader(
        &[
            0x8704_FF02,
            0xFFFF_0000, // s_and_b32 s4, s2, 0xffff_0000
            0x8804_FF04,
            65532,       // s_or_b32 s4, s4, 65532 (crosses 64 KiB guest page)
            0xBE85_0303, // s_mov_b32 s5, s3
            0x3404_0084, // v_lshlrev_b32 v2, 4, v0
        ],
        &saddr_2,
        true,
    );
    vec![
        ("rejected_saddr_stride_cross", stride_cross),
        ("rejected_saddr_page_cross", page_cross),
    ]
}

/// Qualifying synthetic FSPX compute containers matching PR #352 (shifted dispatch-uniform
/// user-data SMEM guest loads and aligned `s_load_dwordx8`/`x16` page-shared SMEM loads).
pub fn uniform_smem_wide_qualifying_containers() -> Vec<(&'static str, Vec<u8>)> {
    // user_sgprs = 4: s0 = root UAV table, s[2:3] = user-data 64-bit base / constants.
    let shifted_uniform_words = [
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0 (root UAV)
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xBE84_0302, // s_mov_b32 s4, s2
        0xBE85_0303, // s_mov_b32 s5, s3
        0x8F06_8402, // s_lshl_b32 s6, s2, 4 (s2 = user-data root constant)
        0xF400_0302,
        0x0C00_0000, // s_load_dword s12, s[4:5], s6
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E04_020C, // v_mov_b32 v2, s12
        0x3428_0082, // v_lshlrev_b32 v20, 2, v0
        0xE070_1000,
        0x8002_0214, // buffer_store_dword v2, v20, s[8:11], 0 offen
        0xBF81_0000, // s_endpgm
    ];
    let shifted_uniform = build_fspx_compute_container_full(
        &shifted_uniform_words,
        4,
        false,
        Some(0),
        None,
        Some(0),
        None,
        Some((2, 2)),
    );

    let x8_aligned_words = [
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0 (root UAV)
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x8704_FF02,
        0xFFFF_FF80, // s_and_b32 s4, s2, 0xffff_ff80 (64 KiB-safe aligned user-data base)
        0xBE85_0303, // s_mov_b32 s5, s3
        0xF40C_0302,
        0xFA00_0000, // s_load_dwordx8 s[12:19], s[4:5], 0
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E04_020C, // v_mov_b32 v2, s12
        0x4A04_0410, // v_add_nc_u32 v2, s16, v2
        0x3428_0082, // v_lshlrev_b32 v20, 2, v0
        0xE070_1000,
        0x8002_0214, // buffer_store_dword v2, v20, s[8:11], 0 offen
        0xBF81_0000, // s_endpgm
    ];
    let x8_aligned = build_fspx_compute_container_full(
        &x8_aligned_words,
        4,
        false,
        Some(0),
        None,
        Some(0),
        None,
        Some((2, 2)),
    );

    let x16_aligned_words = [
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0602,
        0xFA00_0000, // s_load_dwordx4 s[24:27], s[4:5], 0x0 (root UAV)
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x8704_FF02,
        0xFFFF_FF80, // s_and_b32 s4, s2, 0xffff_ff80
        0xBE85_0303, // s_mov_b32 s5, s3
        0xF410_0202,
        0xFA00_0000, // s_load_dwordx16 s[8:23], s[4:5], 0
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E04_0208, // v_mov_b32 v2, s8
        0x4A04_0414, // v_add_nc_u32 v2, s20, v2
        0x3428_0082, // v_lshlrev_b32 v20, 2, v0
        0xE070_1000,
        0x8006_0214, // buffer_store_dword v2, v20, s[24:27], 0 offen
        0xBF81_0000, // s_endpgm
    ];
    let x16_aligned = build_fspx_compute_container_full(
        &x16_aligned_words,
        4,
        false,
        Some(0),
        None,
        Some(0),
        None,
        Some((2, 2)),
    );

    vec![
        ("shifted_uniform_user_data_smem", shifted_uniform),
        ("wide_smem_x8_aligned", x8_aligned),
        ("wide_smem_x16_aligned", x16_aligned),
    ]
}

/// Rejected PR #352 cases (shifted SMEM fed by `v_readfirstlane_b32`, and page-crossing
/// `s_load_dwordx8`) that must remain byte-identical.
pub fn uniform_smem_wide_rejected_containers() -> Vec<(&'static str, Vec<u8>)> {
    let shifted_nonuniform_words = [
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0 (root UAV)
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xBE84_0302, // s_mov_b32 s4, s2
        0xBE85_0303, // s_mov_b32 s5, s3
        0x7E0C_0500, // v_readfirstlane_b32 s6, v0
        0x8F06_8406, // s_lshl_b32 s6, s6, 4
        0xF400_0302,
        0x0C00_0000, // s_load_dword s12, s[4:5], s6
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E04_020C, // v_mov_b32 v2, s12
        0x3428_0082, // v_lshlrev_b32 v20, 2, v0
        0xE070_1000,
        0x8002_0214, // buffer_store_dword v2, v20, s[8:11], 0 offen
        0xBF81_0000, // s_endpgm
    ];
    let shifted_nonuniform = build_fspx_compute_container_full(
        &shifted_nonuniform_words,
        4,
        false,
        Some(0),
        None,
        Some(0),
        None,
        Some((2, 2)),
    );

    let x8_cross_words = [
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0 (root UAV)
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E08_0500, // v_readfirstlane_b32 s4, v0 (non-user-data -> never uniform)
        0x8704_FF04,
        0xFFFF_0000, // s_and_b32 s4, s4, 0xffff_0000
        0x8804_FF04,
        65520,       // s_or_b32 s4, s4, 65520 (65520 + 32 > 65536 crosses guest page)
        0xBE85_0303, // s_mov_b32 s5, s3
        0xF40C_0302,
        0xFA00_0000, // s_load_dwordx8 s[12:19], s[4:5], 0
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E04_020C, // v_mov_b32 v2, s12
        0x4A04_0410, // v_add_nc_u32 v2, s16, v2
        0x3428_0082, // v_lshlrev_b32 v20, 2, v0
        0xE070_1000,
        0x8002_0214, // buffer_store_dword v2, v20, s[8:11], 0 offen
        0xBF81_0000, // s_endpgm
    ];
    let x8_cross = build_fspx_compute_container_full(
        &x8_cross_words,
        4,
        false,
        Some(0),
        None,
        Some(0),
        None,
        Some((2, 2)),
    );

    vec![
        ("rejected_shifted_nonuniform_smem", shifted_nonuniform),
        ("rejected_wide_smem_x8_page_cross", x8_cross),
    ]
}

/// Generates synthetic GFX10 ISA bytes matching `guard_runs.rs` for structurisation microbenchmarks.
pub fn guard_run_isa(masks: u32, run: usize) -> Vec<u8> {
    let mut words = Vec::with_capacity(masks.max(1) as usize * (run + 1) + 1);
    for i in 0..masks.max(1) {
        if masks != 0 {
            words.push(0x7DA4_0080 | (i << 9));
        }
        words.extend(std::iter::repeat_n(0x4A00_0081, run));
    }
    words.push(0xBF81_0000);
    words.into_iter().flat_map(u32::to_le_bytes).collect()
}

#[derive(Debug, Clone)]
pub struct TextureJob {
    pub desc: TextureDesc,
    pub pipes: Pipes,
    pub pipe_bank_xor: u32,
    pub priority: u8, // 0 = decoration bake (high), 1 = background stream
}

pub fn synthetic_texture_jobs(seed: u64, count: usize) -> Vec<TextureJob> {
    let mut rng = Rng::new(seed ^ 0x5445_5854);
    let formats = [28u32, 61, 71, 77, 87, 98];
    let swizzles = [
        Swizzle::SW_64KB_D,
        Swizzle::SW_64KB_S,
        Swizzle::SW_4KB_D,
        Swizzle::SW_256B_S,
        Swizzle::LINEAR,
    ];
    let dims = [64u32, 128, 256, 512, 1024];
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let fmt = formats[(rng.next_u32() as usize) % formats.len()];
        let swizzle = swizzles[(rng.next_u32() as usize) % swizzles.len()];
        let w = dims[(rng.next_u32() as usize) % dims.len()];
        let h = dims[(rng.next_u32() as usize) % dims.len()];
        let pipes = if i % 4 == 0 {
            Pipes::SERIES_S
        } else {
            Pipes::SERIES_X
        };
        let desc = TextureDesc {
            dimension: Dimension::Tex2d,
            width: w,
            height: h,
            depth_or_array: 1,
            mips: if w >= 256 && h >= 256 { 4 } else { 1 },
            format: fmt,
            samples: 1,
            swizzle,
        };
        out.push(TextureJob {
            desc,
            pipes,
            pipe_bank_xor: (rng.next_u32() & 7),
            priority: if i % 8 == 0 { 0 } else { 1 },
        });
    }
    out
}

pub fn synthetic_streaming_jobs(seed: u64, count: usize) -> (Vec<TextureJob>, Vec<Vec<u8>>) {
    let mut rng = Rng::new(seed ^ 0x5354_524D);
    let mut jobs = Vec::with_capacity(count);
    let mut payloads = Vec::with_capacity(count);
    let candidates = [
        (28u32, 128u32, 128u32, Swizzle::SW_64KB_D),
        (98u32, 256u32, 256u32, Swizzle::SW_64KB_D),
        (71u32, 256u32, 256u32, Swizzle::SW_64KB_S),
        (61u32, 256u32, 128u32, Swizzle::SW_4KB_S),
    ];
    for i in 0..count {
        let (format, width, height, swizzle) = candidates[i % candidates.len()];
        let desc = TextureDesc {
            dimension: Dimension::Tex2d,
            width,
            height,
            depth_or_array: 1,
            mips: 1,
            format,
            samples: 1,
            swizzle,
        };
        let tex = victory_formats::texture::Texture::for_gpu(&desc, Pipes::SERIES_X, 0)
            .expect("valid synthetic streaming descriptor");
        let mip0 = &tex.planes[0].layout.mips[0];
        let linear_bytes = (mip0.width as usize)
            * (mip0.height as usize)
            * (tex.planes[0].layout.desc.element_bytes as usize);
        let mut buf = vec![0u8; linear_bytes];
        for chunk in buf.chunks_exact_mut(4) {
            chunk.copy_from_slice(&rng.next_u32().to_le_bytes());
        }
        jobs.push(TextureJob {
            desc,
            pipes: Pipes::SERIES_X,
            pipe_bank_xor: 0,
            priority: if i % 6 == 0 { 0 } else { 1 },
        });
        payloads.push(buf);
    }
    (jobs, payloads)
}

#[derive(Debug, Clone)]
pub struct SynthTriangle {
    pub id: u32,
    pub verts: [[f32; 3]; 3],
    pub center: [f32; 3],
    pub min: [f32; 3],
    pub max: [f32; 3],
}

#[derive(Debug, Clone)]
pub struct SynthBvhScene {
    pub nodes: Vec<[u32; 28]>,
    pub node_kinds: Vec<u32>,
    /// For each leaf triangle node index + tri sub-index, original triangle ID.
    pub leaf_tri_ids: Vec<[u32; 4]>,
    pub triangles: Vec<SynthTriangle>,
    pub rays: Vec<([f32; 3], [f32; 3], f32)>,
}

/// Builds a deterministic 4-ary RDNA2 BVH (box32 internal nodes + 5-vertex
/// 4-triangle leaf nodes) plus coherent & incoherent test rays.
pub fn build_synthetic_bvh_scene(seed: u64, triangle_count: usize, ray_count: usize) -> SynthBvhScene {
    let mut rng = Rng::new(seed ^ 0x4256_4836);
    let tri_count = triangle_count.max(16);
    let mut triangles = Vec::with_capacity(tri_count);

    for i in 0..tri_count {
        let gx = (i % 32) as f32 * 2.5 - 40.0;
        let gy = ((i / 32) % 32) as f32 * 2.5 - 40.0;
        let gz = (i / 1024) as f32 * 4.0 + 10.0 + rng.range_f32(-0.5, 0.5);
        let s = rng.range_f32(0.6, 1.4);
        let p0 = [gx, gy, gz];
        let p1 = [gx + s, gy + 0.2 * s, gz + 0.15];
        let p2 = [gx + 0.15, gy + s, gz - 0.15];
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for p in [p0, p1, p2] {
            for a in 0..3 {
                min[a] = min[a].min(p[a]);
                max[a] = max[a].max(p[a]);
            }
        }
        let center = [
            0.5 * (min[0] + max[0]),
            0.5 * (min[1] + max[1]),
            0.5 * (min[2] + max[2]),
        ];
        triangles.push(SynthTriangle {
            id: i as u32,
            verts: [p0, p1, p2],
            center,
            min,
            max,
        });
    }

    let mut nodes = Vec::new();
    let mut node_kinds = Vec::new();
    let mut leaf_tri_ids = Vec::new();
    let mut indices: Vec<usize> = (0..triangles.len()).collect();

    fn build_node(
        triangles: &[SynthTriangle],
        indices: &mut [usize],
        nodes: &mut Vec<[u32; 28]>,
        node_kinds: &mut Vec<u32>,
        leaf_tri_ids: &mut Vec<[u32; 4]>,
    ) -> (u32, [f32; 3], [f32; 3]) {
        if indices.len() <= 4 {
            // Pack up to 4 disjoint triangles into one RDNA2 triangle leaf node?
            // Each RDNA2 triangle node shares 5 vertices across 4 triangles (`TRIANGLE_VERTICES`);
            // for disjoint synthetic triangles, store 1 independent triangle per leaf node (slot 0)
            // or a 3-vert triangle strip; storing 1 triangle per leaf guarantees exact independent
            // vertex coordinates for brute-force parity verification!
            if indices.len() == 1 {
                let t = &triangles[indices[0]];
                let mut words = [0u32; 28];
                for v in 0..3 {
                    for c in 0..3 {
                        words[v * 3 + c] = t.verts[v][c].to_bits();
                    }
                }
                words[15] = 0b00_00_10_01; // i=vertex1, j=vertex2 for tri 0
                let idx = nodes.len();
                nodes.push(words);
                node_kinds.push(0); // triangle 0
                leaf_tri_ids.push([t.id, u32::MAX, u32::MAX, u32::MAX]);
                let ptr = (idx as u32) << 3;
                return (ptr, t.min, t.max);
            }
        }

        // Partition along longest centroid extent into up to 4 children.
        let mut cmin = [f32::INFINITY; 3];
        let mut cmax = [f32::NEG_INFINITY; 3];
        for &idx in indices.iter() {
            for a in 0..3 {
                cmin[a] = cmin[a].min(triangles[idx].center[a]);
                cmax[a] = cmax[a].max(triangles[idx].center[a]);
            }
        }
        let ext = [cmax[0] - cmin[0], cmax[1] - cmin[1], cmax[2] - cmin[2]];
        let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
            0
        } else if ext[1] >= ext[2] {
            1
        } else {
            2
        };
        indices.sort_by(|&a, &b| {
            triangles[a].center[axis]
                .partial_cmp(&triangles[b].center[axis])
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let n_children = indices.len().min(4);
        let node_idx = nodes.len();
        nodes.push([0u32; 28]);
        node_kinds.push(5); // box32
        leaf_tri_ids.push([u32::MAX; 4]);

        let mut child_ptrs = [u32::MAX; 4];
        let mut child_bounds = [[0.0f32; 6]; 4];
        let mut bmin = [f32::INFINITY; 3];
        let mut bmax = [f32::NEG_INFINITY; 3];

        let mut start = 0;
        for c in 0..n_children {
            let rem_items = indices.len() - start;
            let rem_slots = n_children - c;
            let take = rem_items.div_ceil(rem_slots);
            let slice = &mut indices[start..start + take];
            start += take;
            let (cptr, c_min, c_max) =
                build_node(triangles, slice, nodes, node_kinds, leaf_tri_ids);
            child_ptrs[c] = cptr;
            child_bounds[c] = [c_min[0], c_min[1], c_min[2], c_max[0], c_max[1], c_max[2]];
            for a in 0..3 {
                bmin[a] = bmin[a].min(c_min[a]);
                bmax[a] = bmax[a].max(c_max[a]);
            }
        }
        for c in n_children..4 {
            child_bounds[c] = [
                f32::INFINITY,
                f32::INFINITY,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
            ];
        }

        let mut words = [0u32; 28];
        words[..4].copy_from_slice(&child_ptrs);
        for c in 0..4 {
            for k in 0..6 {
                words[4 + 6 * c + k] = child_bounds[c][k].to_bits();
            }
        }
        nodes[node_idx] = words;
        (((node_idx as u32) << 3) | 5, bmin, bmax)
    }

    let _ = build_node(
        &triangles,
        &mut indices,
        &mut nodes,
        &mut node_kinds,
        &mut leaf_tri_ids,
    );

    let mut rays = Vec::with_capacity(ray_count);
    for i in 0..ray_count {
        if i % 3 != 0 {
            // Coherent camera-like ray aimed across the grid
            let tx = ((i % 40) as f32 - 20.0) * 1.9 + rng.range_f32(-0.25, 0.25);
            let ty = (((i / 40) % 40) as f32 - 20.0) * 1.9 + rng.range_f32(-0.25, 0.25);
            let origin = [tx * 0.25, ty * 0.25, -5.0];
            let dir = [tx - origin[0], ty - origin[1], 25.0];
            let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
            rays.push((origin, [dir[0] / len, dir[1] / len, dir[2] / len], 200.0));
        } else {
            // Incoherent bounce ray
            let ox = rng.range_f32(-30.0, 30.0);
            let oy = rng.range_f32(-30.0, 30.0);
            let oz = rng.range_f32(-2.0, 20.0);
            let dx = rng.range_f32(-1.0, 1.0);
            let dy = rng.range_f32(-1.0, 1.0);
            let dz = rng.range_f32(-0.5, 1.0);
            let len = (dx * dx + dy * dy + dz * dz).sqrt().max(0.01);
            rays.push(([ox, oy, oz], [dx / len, dy / len, dz / len], 150.0));
        }
    }

    SynthBvhScene {
        nodes,
        node_kinds,
        leaf_tri_ids,
        triangles,
        rays,
    }
}
