//! Opt-in semantic replacement of the heap relocation scan, before normal GFX10
//! decode, SSA, resource tracking, and DXIL emission. The tail's allocator,
//! atomics, synchronization, stores, and indirect argument generation stay intact.
//!
//! Algorithm and handwritten GFX10 replacement: CNF/Larp (gamingwithhomie),
//! GPLv3, 85b5b41a99d7685823ce43854b5f524f3109f536,
//! crates/larp-shader/src/emit/by_hash/{code.rs,defrag_scan.rs}.
//! XMEM admission is intentionally narrower than the source's code-only FNV:
//! require both known container hash prefix and matching complete native-code
//! FNV, as well as stage, wave, group, VGPR and LDS requirements. Unknown
//! metadata/variants always use the existing translation. No title assets.
use crate::native::{HwStage, NativeProgram, StageIo};

const FROM: usize = 0xcc;
const TO: usize = 0x5dc;
const LEN: usize = 2880;
const SCAN: &[u32] = include!("semantic_relocation_scan.rs");
const NOP: u32 = 0xBF80_0000;
const KNOWN: [(u64, u64); 2] = [
    (0x0238_4a60_fda6_f2d0, 0xbb0a_7864_d480_5479),
    (0x2233_8086_ea4c_5364, 0xd18d_1f34_9527_02ae),
];

fn fnv(code: &[u8]) -> u64 {
    code.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

fn eligible(native: &NativeProgram, container_key: u64, code_key: u64) -> bool {
    let StageIo::Cs(cs) = &native.io else { return false; };
    native.stage == HwStage::Cs
        && native.wave64
        && native.vgprs >= 26
        && native.code.len() == LEN
        && cs.threads == [128, 1, 1]
        && cs.thread_id_vgprs() == 1
        && cs.lds_bytes() >= 0x4024
        && KNOWN.contains(&(container_key, code_key))
}

fn patch_scan(code: &mut [u8]) {
    assert!(code.len() >= TO && SCAN.len() * 4 <= TO - FROM);
    for (dst, word) in code[FROM..TO].chunks_exact_mut(4)
        .zip(SCAN.iter().copied().chain(std::iter::repeat(NOP)))
    {
        dst.copy_from_slice(&word.to_le_bytes());
    }
}

pub(super) fn replacement(container: &[u8], native: &NativeProgram) -> Option<NativeProgram> {
    if native.stage != HwStage::Cs || native.code.len() != LEN {
        return None;
    }
    let hash = blake3::hash(container);
    let key = u64::from_be_bytes(hash.as_bytes()[..8].try_into().ok()?);
    if !KNOWN.iter().any(|&(known, _)| key == known) || !eligible(native, key, fnv(&native.code)) {
        return None;
    }
    let mut out = native.clone();
    patch_scan(&mut out.code);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::ComputeIo;
    #[cfg(windows)]
    use crate::native::{RootParam, RootType, UsedResource, ResourceType};

    fn fixture() -> NativeProgram {
        NativeProgram {
            stage: HwStage::Cs, wave64: true, vgprs: 32, layout: vec![], used: vec![],
            io: StageIo::Cs(ComputeIo { rsrc2: 33 << 15, threads: [128, 1, 1] }),
            code: vec![0; LEN],
        }
    }

    #[test]
    fn semantic_relocation_admission_and_patch() {
        let n = fixture();
        for (key, code) in KNOWN {
            assert!(eligible(&n, key, code));
            assert!(!eligible(&n, key ^ 1, code));
            assert!(!eligible(&n, key, code ^ 1));
            let mut bad = n.clone();
            bad.wave64 = false;
            assert!(!eligible(&bad, key, code));
            bad = n.clone();
            bad.vgprs = 25;
            assert!(!eligible(&bad, key, code));
            bad = n.clone();
            bad.io = StageIo::Cs(ComputeIo { rsrc2: 1 << 15, threads: [128,1,1] });
            assert!(!eligible(&bad, key, code));
            bad = n.clone();
            bad.code.pop();
            assert!(!eligible(&bad, key, code));
        }
        assert!(replacement(b"generated, not a title shader", &n).is_none());
        let mut code = vec![0x5a; LEN];
        patch_scan(&mut code);
        assert!(code[..FROM].iter().all(|&b| b == 0x5a));
        assert!(code[TO..].iter().all(|&b| b == 0x5a));
        let words: Vec<_> = code[FROM..TO].chunks_exact(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect();
        assert_eq!(&words[..SCAN.len()], SCAN);
        assert!(words[SCAN.len()..].iter().all(|&w| w == NOP));
        let last = *SCAN.last().unwrap();
        assert_eq!(FROM + 4 * SCAN.len() + (last as i16 as usize) * 4, TO);
    }

    // Generated shader exercising the actual replacement words through the
    // normal translator. The surrounding code is original test code, not a
    // title shader. Its input is a raw synthetic heap; the output is LDS.
    #[cfg(windows)]
    fn generated() -> NativeProgram {
        let mut words = vec![
            0xBE85_0380, // s_mov_b32 s5, 0
            0xF408_0202, 0xFA00_0000, // heap SRV s8..11
            0xF408_0302, 0xFA00_0020, // output UAV s12..15
            0x7E30_0200, // v24 = s0 capacity
            0x7E32_0284, // v25 = 4 byte tag
            0x7E08_0282, // v4 = 2 unit shift
            0x7E1A_0202, // v13 = s2 first
            0x7E14_0201, // v10 = s1 last
            0xBF8C_C07F, // wait
            0x3416_0082, // v11 = lane * 4
        ];
        words.push(0x7E1C_0280); // v14 = zero
        for offset in [0x24u32, 0x1024, 0x2024, 0x3024] {
            words.extend([0xD834_0000 | offset, 0x0000_0E0B]);
        }
        words.extend([
            0x7D84_0080, // lane 0
            0xBE82_246A, // save EXEC
            0xBF88_000A, // skip initialization on other waves
            0x7E16_0280, // v11 = 0
            0xD834_0000, 0x0000_0B0B,
            0xD834_0004, 0x0000_0B0B,
            0xD834_0008, 0x0000_0B0B,
            0xD834_0010, 0x0000_0A0B,
            0xD834_0014, 0x0000_0D0B,
            0xBEFE_0402, // restore EXEC
            0xBF8C_C07F,
            0xBF8A_0000, // barrier
        ]);
        // branch target is EXEC restore, not beyond it
        let branch = words.iter().position(|&w| w == 0xBF88_000A).unwrap();
        let restore = words.iter().position(|&w| w == 0xBEFE_0402).unwrap();
        words[branch] = 0xBF88_0000 | (restore-branch-1) as u32;
        // The small synthetic prologue must fit the original scan offset.
        assert!(words.len()*4 <= FROM);
        words.resize(FROM/4, NOP);
        words.resize(TO/4, NOP);
        words.extend([0xBF8C_C07F, 0xBF8A_0000, 0x340E_0082]); // v7 = lane*4
        for (index, offset) in [0x24u32, 0x1024, 0x2024, 0x3024, 0, 4].into_iter().enumerate() {
            // Counts are read through a zero base; list words through v7.
            let base = if index < 4 { 7 } else { 14 };
            words.extend([0xD8D8_0000 | offset, 0x0A00_0000 | base, 0xBF8C_C07F,
                0xE070_1000 | (index as u32 * 512), 0x8003_0A07]);
        }
        words.push(0xBF81_0000);
        let mut n = fixture();
        n.code = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        patch_scan(&mut n.code);
        n.io = StageIo::Cs(ComputeIo { rsrc2: (33 << 15) | (5 << 1), threads: [128,1,1] });
        n.layout = vec![
            RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
            RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
        ];
        n.used = [ResourceType::Srv, ResourceType::Uav].into_iter().enumerate().map(|(i,kind)| UsedResource {
            kind, root: RootType::Table, table_offset_dwords: i as u32 * 8, lower_bound: 0,
            stride: 0, dwords: 4, user_data: 4, slot: 1,
        }).collect();
        n
    }


    // Independently authored reference for the generated header/footer ABI.
    // Repeats lane-prefix walks as the title does; group barriers and prefix
    // reduction differ from the console's wave instructions. Do not treat
    // this as a timing of the unmodified title.
    #[cfg(windows)]
    const REPEATED_WALK: &str = r#"
cbuffer Params : register(b0) { uint capacity; uint last; uint first; };
groupshared uint cursor[2], counts[2], active[2];
groupshared uint tags[128], offsets[128], selected[128], slots[128], nexts[128];
[numthreads(128,1,1)]
void main(uint lane : SV_GroupIndex) {
    ByteAddressBuffer heap = ResourceDescriptorHeap[0];
    RWByteAddressBuffer output = ResourceDescriptorHeap[1];
    uint dir=lane/64, local=lane%64;
    if(local==0) {
        cursor[dir]=dir==0 ? last:first;
        counts[dir]=0; active[dir]=cursor[dir]!=0xffffffffu;
    }
    output.Store(lane*4,0); output.Store((128+lane)*4,0);
    output.Store((256+lane)*4,0); output.Store((384+lane)*4,0);
    GroupMemoryBarrierWithGroupSync();
    while(active[0]!=0 || active[1]!=0) {
        uint p=cursor[dir], tag=0, endpoint=0, next=0xffffffffu, yes=0;
        if(active[dir]!=0) {
            for(uint k=0;k<=local;k++) {
                if(p==0xffffffffu) break;
                tag=heap.Load(p);
                uint span=(tag&0xffffffu)<<2;
                endpoint=dir==0 ? p-4-span:p+4+span;
                next=dir==0 ? endpoint-4:endpoint+4;
                if(dir==0 ? int(next)<int(first):next>last) next=0xffffffffu;
                if(k==local) {
                    yes=dir==0 ? ((tag>>31)!=0):((tag>>31)==0 && (tag&0xfffffeu)>1);
                } else p=next;
            }
        }
        tags[lane]=tag; offsets[lane]=endpoint; selected[lane]=yes; nexts[lane]=next;
        GroupMemoryBarrierWithGroupSync();
        if(local==0) {
            uint total=counts[dir];
            for(uint k=0;k<64;k++) {
                uint at=dir*64+k;
                slots[at]=total;
                total+=selected[at];
            }
            counts[dir]=total;
            cursor[dir]=nexts[dir*64+63];
            active[dir]=active[dir]!=0 && cursor[dir]!=0xffffffffu && total<capacity;
        }
        GroupMemoryBarrierWithGroupSync();
        if(selected[lane]!=0 && slots[lane]<capacity) {
            uint out_at=dir*256+slots[lane];
            output.Store(out_at*4,tags[lane]);
            output.Store((out_at+128)*4,offsets[lane]);
        }
        GroupMemoryBarrierWithGroupSync();
    }
    output.Store((512+lane)*4,counts[0]);
    output.Store((640+lane)*4,counts[1]);
}
"#;

    #[cfg(windows)]
    fn compile_reference() -> Vec<u8> {
        let dxc=std::env::var_os("VICTORY_DXC").map(std::path::PathBuf::from).or_else(|| {
            let mut paths: Vec<_>=std::fs::read_dir(r"C:\Program Files (x86)\Windows Kits\10\bin").ok()?
                .filter_map(Result::ok).map(|p|p.path().join(r"x64\dxc.exe")).filter(|p|p.exists()).collect();
            paths.sort(); paths.pop()
        }).expect("DXC required");
        let dir=std::env::temp_dir().join(format!("victory-relocation-{}",std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src=dir.join("reference.hlsl"); let dst=dir.join("reference.dxil");
        std::fs::write(&src,REPEATED_WALK).unwrap();
        let r=std::process::Command::new(dxc).args(["-T","cs_6_6","-E","main","-O3","-Fo"])
            .arg(&dst).arg(&src).output().unwrap();
        assert!(r.status.success(),"{}",String::from_utf8_lossy(&r.stderr));
        let code=std::fs::read(dst).unwrap(); let _=std::fs::remove_dir_all(dir); code
    }

    #[cfg(windows)]
    #[test]
    fn semantic_relocation_translated_scan_oracle() {
        use super::super::{host::{Host, Dispatch, Root, View, Stride}, validator};
        let _one = super::super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let n = generated();
        let bytes = crate::dxbc::build(&[]);
        let c = crate::dxbc::Container::parse(&bytes).unwrap();
        let mut shader = super::super::translate_native(&c, &n).expect("production translator");
        let mut v = validator::Validator::load(validator::Validator::default_path().as_deref()).expect("DXIL validator");
        v.validate(&mut shader.dxil).expect("valid DXIL");
        let host = Host::new(true).expect("WARP required");
        let (root,pso) = host.compute_pipeline(&shader).expect("pipeline");
        let reference=compile_reference();
        let reference_pso=host.compute_pipeline_with(&root,&reference).expect("reference pipeline");
        let pairs=std::env::var("VICTORY_RELOCATION_BLOCKS").unwrap_or("4".into()).parse::<usize>().unwrap();
        assert!(pairs==4||pairs==8);
        for (blocks,cap) in [(0usize,64u32),(1,1),(63,1),(64,32),(65,32),(127,65),(260,128)] {
            let mut heap = Vec::new();
            let mut tags = Vec::new();
            for i in 0..blocks {
                let units = 1 + (i % 5) as u32;
                let tag = units | if i%3==0 { 0x8000_0000 } else {0};
                let start = heap.len() as u32*4;
                heap.push(tag);
                heap.resize(heap.len()+units as usize, 0xdead_beef);
                let end = heap.len() as u32*4;
                heap.push(tag);
                tags.push((tag,start,end));
            }
            let first = if tags.is_empty() { u32::MAX } else { 0 };
            let last = tags.last().map(|t|t.2).unwrap_or(u32::MAX);
            if heap.is_empty(){heap.push(0);}
            let mut want = vec![0u32;768];
            for rev in [false,true] {
                let order: Vec<_> = if rev {tags.iter().rev().collect()} else {tags.iter().collect()};
                let mut count=0usize;
                for round in order.chunks(64) {
                    for &&(tag,start,end) in round {
                        let yes = if rev {tag>>31!=0} else {tag>>31==0 && tag&0x00ff_fffe>1};
                        if yes {
                            if count < cap as usize {
                                let slot = if rev {0} else {256};
                                want[slot+count]=tag;
                                want[slot+128+count]=if rev {start}else{end};
                            }
                            count+=1;
                        }
                    }
                    if count>=cap as usize{break;}
                }
                let index=if rev{512}else{640};
                want[index..index+128].fill(count as u32);
            }
            let mut ud=vec![0;shader.user_data_dwords().max(1) as usize];
            for u in &shader.user_data {
                if u.root==RootType::Constants {
                    ud[u.index as usize]=[cap,last,first,0][u.dword as usize];
                }
            }
            let start=std::time::Instant::now();
            let got=host.dispatch(&root,&pso,&Dispatch {roots:vec![(0,Root::Constants(ud))], views:&[
                View::Buffer {data:&heap,stride:Stride::Raw},View::RawUav(768)],samplers:&[],groups:[1,1,1]}).expect("execute");
            assert_eq!(got,vec![want.clone()],"blocks={blocks} cap={cap}");
            println!("SEMANTIC_RELOCATION_EXACT blocks={blocks} cap={cap} wall_us={}",start.elapsed().as_micros());
            // Separate independently compiled repeated-walk reference, identical host
            // dispatch, data, result and fence. Time includes setup/readback.
            let mut ref_ud=vec![0;shader.user_data_dwords().max(4) as usize];
            ref_ud[..3].copy_from_slice(&[cap,last,first]);
            let execute=|candidate:bool| {
                let args=if candidate {
                    let mut a=vec![0;shader.user_data_dwords().max(1) as usize];
                    for u in &shader.user_data {
                        if u.root==RootType::Constants { a[u.index as usize]=[cap,last,first,0][u.dword as usize]; }
                    }
                    a
                } else { ref_ud.clone() };
                let begin=std::time::Instant::now();
                let got=host.dispatch(&root,if candidate{&pso}else{&reference_pso},&Dispatch {
                    roots:vec![(0,Root::Constants(args))], views:&[
                    View::Buffer{data:&heap,stride:Stride::Raw},View::RawUav(768)],samplers:&[],groups:[1,1,1]
                }).expect("paired dispatch");
                let elapsed=begin.elapsed().as_nanos();
                assert_eq!(got,vec![want.clone()],"candidate={candidate} blocks={blocks} cap={cap}");
                elapsed
            };
            execute(false);
            if blocks>=65 {
                execute(true);
                for pair in 0..pairs {
                    for (arm,candidate) in (if pair%2==0{[false,true,true,false]}else{[true,false,false,true]}).into_iter().enumerate() {
                        let ns=execute(candidate);
                        println!("SEMANTIC_RELOCATION_PAIRED blocks={blocks} cap={cap} pair={pair} arm={arm} candidate={} ns={ns}",candidate as u8);
                    }
                }
            }
        }
    }
    // The title container is supplied locally, never committed or uploaded.
    // This exercises the real admission and production translate entry point.
    // It establishes translation and binding parity, not execution parity.
    #[test]
    #[ignore = "requires locally captured original title containers"]
    fn semantic_relocation_original_capture_abi() {
        use super::super::{lower,translate,translate_native,semantic_relocation_binding_abi_equal};
        let root=std::env::var_os("VICTORY_RELOCATION_CAPTURE_DIR").expect("local capture directory required");
        let root=std::path::PathBuf::from(root);
        assert!(super::super::semantic_relocation_on(),"enable actual production admission");
        lower::set_thread_max_wave(Some(32));
        let mut matched=std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(root).expect("capture directory") {
            let path=entry.unwrap().path();
            if !path.is_file() { continue; }
            let bytes=std::fs::read(path).unwrap();
            let hash=blake3::hash(&bytes);
            let key=u64::from_be_bytes(hash.as_bytes()[..8].try_into().unwrap());
            if !KNOWN.iter().any(|&(known,_)|known==key) { continue; }
            let c=crate::dxbc::Container::parse(&bytes).expect("original container");
            let part=c.part(crate::dxbc::FourCC::DXIL).or(c.part(crate::dxbc::FourCC::ACCC)).expect("native part");
            let native=crate::native_programs(part.data).unwrap().into_iter()
                .find(|p|p.stage==HwStage::Cs).expect("original compute program");
            assert!(replacement(&bytes,&native).is_some(),"original hash/native admission");
            let original=translate_native(&c,&native).expect("original production translation");
            let candidate=translate(&bytes).expect("candidate production translation");
            assert!(semantic_relocation_binding_abi_equal(&original,&candidate));
            assert_ne!(original.dxil,candidate.dxil,"candidate must actually activate");
            #[cfg(windows)]
            {
                use super::super::validator;
                let mut v=validator::Validator::load(validator::Validator::default_path().as_deref()).expect("DXIL validator");
                v.validate(&mut original.dxil.clone()).expect("original DXIL");
                v.validate(&mut candidate.dxil.clone()).expect("candidate DXIL");
            }
            if matched.insert(key) {
                println!("SEMANTIC_RELOCATION_CAPTURE_ABI hash={} original_bytes={} candidate_bytes={} activated=true oracle=exact_binding",hash.to_hex(),original.dxil.len(),candidate.dxil.len());
            }
        }
        lower::set_thread_max_wave(None);
        assert_eq!(matched.len(),KNOWN.len(),"both known original captures required");
    }

}
