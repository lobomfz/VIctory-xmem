// Required real-UM integration fixture. Run under the patched RADV/vkd3d
// environment used by the title, not a WARP substitute for its mapped memory.
use windows::Win32::Graphics::Direct3D12::*;
use victory_shader::dxbc::{self, FourCC};

fn fixture(count: u32) -> Vec<u8> {
    assert!((1..=4).contains(&count));
    // s0: input table; s1: separate output UAV table. One thread, texel 0.
    let mut code = vec![0xBE820300u32, 0xBE830380, 0xBE840301, 0xBE850380,
        0xF4080402, 0xFA000000, 0xBF8CC07F];
    for n in 0..count {
        code.extend([0xF40C0201, 0xFA000000 | 32*n, 0xBF8CC07F,
            0xF0000108, 0x00020200, 0xE0701000 | 4*n, 0x80040200]);
    }
    code.push(0xBF810000);
    let mut packet = [0u8; 28];
    for i in [12,14,16] { packet[i..i+2].copy_from_slice(&1u16.to_le_bytes()); }
    packet[18..20].copy_from_slice(&16u16.to_le_bytes());
    packet[20..24].copy_from_slice(&7u32.to_le_bytes());
    packet[24..28].copy_from_slice(&4u32.to_le_bytes());
    let mut meta = vec![0u8; 24];
    meta[..4].copy_from_slice(&0x403u32.to_le_bytes());
    meta[8..12].copy_from_slice(&(code.len() as u32).to_le_bytes());
    meta[20]=0x40; meta[22]=(count+1) as u8;
    for n in 0..=count {
        let output = n == count;
        let mut rec = [0u8;32];
        rec[0]=0x41; rec[4]=if output {3} else {0}; rec[5]=3;
        rec[8..12].copy_from_slice(&(if output {0} else {8*n}).to_le_bytes());
        rec[12..16].copy_from_slice(&(if output {0} else {n}).to_le_bytes());
        rec[16..20].copy_from_slice(&(if output {1u32} else {4}).to_le_bytes());
        rec[20]=if output {4} else {8}; rec[21]=output as u8; rec[22]=output as u8;
        rec[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        meta.extend_from_slice(&rec);
    }
    let mut end=[0u8;32]; end[0]=0x43; meta.extend_from_slice(&end);
    let len=(meta.len()-20) as u32; meta[4..8].copy_from_slice(&len.to_le_bytes());
    let bytes: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
    let flags=0u32.to_le_bytes();
    let entries: [(u32,&[u8]);4]=[(0,&packet),(6,&bytes),(7,&meta),(0x7f,&flags)];
    let mut fspx=vec![0u8;80]; fspx[..4].copy_from_slice(b"FSPX");
    fspx[4..8].copy_from_slice(&1u32.to_le_bytes());fspx[8..12].copy_from_slice(&4u32.to_le_bytes());
    for (i,(kind,data)) in entries.into_iter().enumerate() {
        let at=16+i*16; let offset=fspx.len() as u32;
        fspx[at..at+4].copy_from_slice(&kind.to_le_bytes());
        fspx[at+4..at+8].copy_from_slice(&offset.to_le_bytes());
        fspx[at+8..at+12].copy_from_slice(&(data.len() as u32).to_le_bytes());
        fspx.extend_from_slice(data);
    }
    let total=fspx.len() as u32; fspx[12..16].copy_from_slice(&total.to_le_bytes());
    dxbc::build(&[(FourCC(*b"ACCC"),&fspx)])
}

#[test]
#[ignore = "requires explicit process-local record switches"]
fn resolved_records_fixture_translates() {
    use victory_shader::emit;
    emit::set_host_max_wave(32);
    emit::set_records(1);
    assert!(emit::records_resolved());
    assert_eq!(emit::records_carry_places(),1);
    for count in 1..=4 {
        let translated=emit::translate(&fixture(count)).expect("production fixture translation");
        let mut words=translated.user_data.iter().filter(|u|
            u.root == victory_shader::RootType::Other(emit::USER_RESOLVED_RECORD))
            .map(|u|(u.slot as u32,u.dword as u32)).collect::<Vec<_>>();
        words.sort_unstable();
        assert_eq!(words,(0..count).map(|n|(0,n*8)).collect::<Vec<_>>());
    }
}

#[test]
#[ignore = "requires actual patched RADV UM and vkd3d execution"]
fn resolved_records_production_binder() {
    use std::time::Instant;
    let host=crate::host::host().expect("D3D12 device");
    let enabled=victory_shader::emit::records_resolved();
    assert_eq!(u32::from_le_bytes(host.adapter_id()[..4].try_into().unwrap()),0x1002);
    assert_eq!(victory_shader::emit::records_carry_places(),1);
    // Strict capability gate: no fake upload backing or skipped execution.
    assert!(crate::um::own(65536,false).is_some(),"patched UM required");
    let cache=tempfile::tempdir().unwrap();
    crate::pipeline::use_pipeline_cache(cache.path().into());
    let null=std::ptr::null();
    let iid=&crate::object::IUNKNOWN;
    let heap_desc=[64u64<<32,1,0,0];
    let mut heap=null;
    assert_eq!(crate::descriptor::create_heap(null,heap_desc.as_ptr().cast(),iid,&mut heap),S_OK);
    let table=crate::descriptor::heap(heap).start;
    assert!(table > u64::from(victory_shader::emit::RECORDS_SPACE)+0xE000_0000,"copied table required");
    let mut images=Vec::new();
    let init=host.new_list().unwrap();
    for n in 0..8 {
        let mut desc=texture(1,1,2,1); // R32G32B32A32_FLOAT
        desc.flags=1;
        let mut image=null;
        assert_eq!(create_committed(null,&PROPERTIES,0,&desc,4,null.cast(),iid,&mut image),S_OK);
        let resource=host_resource(image).expect("host texture");
        let rtv=host.rtv(Some(resource),None);
        unsafe { init.list.ClearRenderTargetView(rtv,&[(n+1) as f32,0.0,0.0,1.0],None); }
        init.keep(resource);
        images.push(image);
    }
    init.close();host.execute(&[&init]);drop(init);
    let out_desc=[39u32,1,0,0,4,0,0,0,1,0];
    let mut outputs=Vec::new();
    for i in 0..16 {
        let mut desc=buffer(65536);desc.flags=4;
        let mut output=null;
        assert_eq!(create_committed(null,&PROPERTIES,0,&desc,0,null.cast(),iid,&mut output),S_OK);
        let (data,len)=buffer_bytes(output).unwrap();
        assert!(crate::um::covers(data as u64,len),"output must be real coherent UM");
        crate::descriptor::create_uav(null,output,null,&out_desc,table+32*(8+i));
        outputs.push((output,data));
    }
    for count in 1..=4u32 {
        let guest=fixture(count);
        let mut pipeline=null;
        assert_eq!(crate::pipeline::create_compute_from(&guest,iid,&mut pipeline),S_OK);
        let p=crate::pipeline::host_pipeline_for_dispatch(pipeline).expect("translated production pipeline");
        for scenario in ["stable","late"] {
            // Two complete recording/submission batches; first is warm-up.
            for sample in 0..2 {
                let list=host.new_list().unwrap();
                let mut state=crate::draw::State::default();
                state.set_heaps(&[heap]);state.set_pipeline(pipeline);
                for n in 0..count {crate::descriptor::create_srv(null,images[n as usize],null.cast(),table+32*u64::from(n));}
                state.set_table(true,0,table);
                let mut hits=0;
                let mut bind_ns=0u128;
                // Ensure every dispatch is independently observed, even if a
                // failed dispatch leaves a previous sample's output unchanged.
                for &(_,data) in &outputs {
                    unsafe { std::ptr::write_bytes(data.cast::<u32>(),0xA5,count as usize); }
                }
                crate::draw::resolved_bind_stats_start();
                let start=Instant::now();
                for i in 0..16u64 {
                    if scenario=="late" && i==8 {
                        for n in 0..count {crate::descriptor::create_srv(null,images[4+n as usize],null.cast(),table+32*u64::from(n));}
                        state.set_table(true,0,table);
                    }
                    state.set_table(true,1,table+32*(8+i));
                    let bind_start=Instant::now();
                    assert!(state.bind(&list,p,true),"production binder");
                    bind_ns+=bind_start.elapsed().as_nanos();
                    let resolved=state.test_resolved_words(p);
                    assert_eq!(resolved.len(),if enabled {count as usize} else {0});
                    if enabled {assert!(resolved.iter().all(|&x| x!=0),"static scope must activate");}
                    hits+=resolved.iter().filter(|&&x| x!=0).count();
                    unsafe { list.list.Dispatch(1,1,1); }
                }
                list.close();
                let record_ns=start.elapsed().as_nanos();
                host.execute(&[&list]);
                let ns=start.elapsed().as_nanos();
                let stats=crate::draw::resolved_bind_stats_end();
                assert!(stats.prep_ns<=bind_ns);
                if enabled {
                    assert!(stats.cache_misses>=1 && stats.lease_new>=u64::from(count));
                    if scenario=="late" { assert!(stats.cache_misses>=2); }
                    assert_eq!(stats.lease_failed,0);
                } else {
                    assert_eq!((stats.cache_hits,stats.cache_misses,stats.lease_hits,stats.lease_new,stats.lease_failed),(0,0,0,0,0));
                }
                for (i,(_,data)) in outputs.iter().enumerate() {
                    let bank=if scenario=="late"&&i>=8 {4}else{0};
                    let got=unsafe {std::slice::from_raw_parts(data.cast::<u32>(),count as usize)};
                    let expected:Vec<u32>=(0..count).map(|n|((bank+n+1) as f32).to_bits()).collect();
                    assert_eq!(got,expected.as_slice(),"count {count} scenario {scenario} dispatch {i}");
                }
                assert_eq!(host.log_messages(),None);
                list.reset();
                if sample==1 {println!("RESOLVED_BIND_EXACT count={count} scenario={scenario} enabled={} ns={ns} hits={hits} bind_ns={bind_ns} record_ns={record_ns} prep_ns={} execute_wait_ns={} cache_hits={} cache_misses={} lease_hits={} lease_new={} lease_failed={}",enabled as u8,stats.prep_ns,ns-record_ns,stats.cache_hits,stats.cache_misses,stats.lease_hits,stats.lease_new,stats.lease_failed);}
            }
        }
        slot::<Release>(pipeline,0x10)(pipeline);
    }
    for (output,_) in outputs {slot::<Release>(output,0x10)(output);}
    for image in images {slot::<Release>(image,0x10)(image);}
    slot::<Release>(heap,0x10)(heap);
}
