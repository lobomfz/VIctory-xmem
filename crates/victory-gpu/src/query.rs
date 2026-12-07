//! Query heaps. Nothing runs on a GPU yet, so no query ever produces a
//! result; the heap only remembers its description.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUERY_HEAP, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;
#[cfg(windows)]
pub(crate) mod guest;

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x0d9658ae,
        0xed45,
        0x469e,
        [0xa6, 0x1d, 0x97, 0x0e, 0xc5, 0x83, 0xca, 0xb4],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Desc {
    kind: u32,
    count: u32,
    nodes: u32,
}

#[repr(C)]
struct Heap {
    object: Object,
    desc: Desc,
}

/// Device method.
pub(crate) extern "system" fn create(
    _: This,
    desc: *const Desc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "query heap");
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
    });
    let result=object::hand_out(QUERY_HEAP,heap,iid,&HEAP_IIDS,out);
    #[cfg(windows)]
    if result==object::S_OK && guest::enabled() && desc.kind==0 && desc.nodes==0 && (1..=256).contains(&desc.count) {
        guest::register(unsafe {*out},desc.count);
    }
    result
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUERY_HEAP,
        iid,
        object::is(iid, &HEAP_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    #[cfg(windows)]
    let token=guest::token(this,1);
    let remaining=object::release_boxed::<Heap>(this);
    #[cfg(windows)]
    if remaining==0 {guest::unregister(this,token);}
    remaining
}

/// IUnknown 3, object 4, device child 1.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<QUERY_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{E_NOINTERFACE, E_POINTER, S_FALSE, S_OK, slot};

    #[test]
    fn null_descriptions_are_rejected() {
        let mut heap = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), std::ptr::null(), &HEAP_IIDS[0], &mut heap),
            E_INVALIDARG
        );
        assert!(heap.is_null());
        // The description is checked first: a probe with no room for the
        // heap fails on it rather than answering S_FALSE.
        assert_eq!(
            create(
                std::ptr::null(),
                std::ptr::null(),
                &HEAP_IIDS[0],
                std::ptr::null_mut()
            ),
            E_INVALIDARG
        );
    }

    #[test]
    fn creation_without_an_out_pointer_only_probes() {
        let desc = Desc {
            kind: 1, // timestamps
            count: 64,
            nodes: 0,
        };
        // A known interface with no out pointer asks whether creation would
        // succeed; the heap is dropped instead of handed out.
        assert_eq!(
            create(std::ptr::null(), &desc, &HEAP_IIDS[0], std::ptr::null_mut()),
            S_FALSE
        );
        // A null interface id is tolerated: no interface, no heap.
        let mut heap = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), &desc, std::ptr::null(), &mut heap),
            E_NOINTERFACE
        );
        assert!(heap.is_null());
    }

    #[test]
    fn heaps_answer_their_interfaces_and_count_references() {
        let desc = Desc {
            kind: 0, // occlusion
            count: 8,
            nodes: 0,
        };
        let null = std::ptr::null();
        let mut heap = null;
        assert_eq!(create(null, &desc, &HEAP_IIDS[0], &mut heap), S_OK);
        assert!(!heap.is_null());
        let query = slot::<extern "system" fn(This, *const Iid, *mut This) -> HRESULT>(heap, 0x0);
        // Every interface the heap answers to hands out the same object.
        for iid in &HEAP_IIDS {
            let mut out = null;
            assert_eq!(query(heap, iid, &mut out), S_OK);
            assert_eq!(out as usize, heap as usize);
        }
        // An unknown interface writes null behind and reports it missing.
        let unknown = [0u8; 16];
        let mut out = heap;
        assert_eq!(query(heap, &unknown, &mut out), E_NOINTERFACE);
        assert!(out.is_null());
        // A null interface id is tolerated rather than matched.
        let mut out = heap;
        assert_eq!(query(heap, std::ptr::null(), &mut out), E_NOINTERFACE);
        assert!(out.is_null());
        // No room for the answer is a pointer error.
        assert_eq!(query(heap, &unknown, std::ptr::null_mut()), E_POINTER);
        // References: one from creation, four from the queries, one added;
        // each release hands back what is left, the last frees the heap.
        assert_eq!(slot::<extern "system" fn(This) -> u32>(heap, 0x8)(heap), 6);
        let release = slot::<extern "system" fn(This) -> u32>(heap, 0x10);
        for left in [5, 4, 3, 2, 1, 0] {
            assert_eq!(release(heap), left);
        }
    }
}

// Isolated prototype: real guest COM identity with a separately retained native heap.
// Not wired to guest Begin/End/Resolve. Admission must be proven for the actual consumer.
#[cfg(all(windows, test))]
pub(crate) struct Dr35GuestQuery {
    guest: This,
    pub native: windows::Win32::Graphics::Direct3D12::ID3D12QueryHeap,
}
#[cfg(all(windows, test))]
impl Dr35GuestQuery {
    pub(crate) fn new(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device, count: u32) -> Self {
        use windows::Win32::Graphics::Direct3D12::*;
        let mut native: Option<ID3D12QueryHeap> = None;
        unsafe { device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_OCCLUSION, Count: count, NodeMask: 0,
        }, &mut native).unwrap(); }
        let mut guest = std::ptr::null();
        assert_eq!(create(std::ptr::null(), &Desc { kind: 0, count, nodes: 0 },
            &HEAP_IIDS[0], &mut guest), object::S_OK);
        Self { guest, native: native.unwrap() }
    }
}
#[cfg(all(windows, test))]
impl Drop for Dr35GuestQuery {
    fn drop(&mut self) {
        assert_eq!(release(self.guest), 0);
    }
}

// A proof token belongs to this recording and an exact consumer, never a naked query index.
#[cfg(all(windows, test))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Dr35VisibilityProof {
    pub generation: u64,
    pub index: u32,
    pub state: u64,
    pub side_effect_free: bool,
    pub conservative: bool,
}
#[cfg(all(windows, test))]
pub(crate) fn dr35_admit(enabled: bool, capacity: u32, producer: Dr35VisibilityProof,
    consumer: Dr35VisibilityProof) -> Option<u64> {
    (enabled && producer == consumer && producer.generation != 0 &&
        producer.index < capacity && producer.side_effect_free && producer.conservative)
        .then_some(u64::from(producer.index) * 8)
}

/// Bounded native visibility recording. The caller must prove that the
/// producer's coverage is a conservative superset of every consumer draw,
/// that intervening state/content cannot invalidate that proof, and that
/// skipped draws have no other observable effects. Guest query semantics
/// are not silently changed. Historical visibility is an admission hint,
/// never a predicate value.
#[cfg(windows)]
pub(crate) mod fused {
    use crate::host::HostList;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    /// Exact caller-owned content/state generation. A different generation
    /// rejects the plan; this is not a hash of mutable scene data.
    #[derive(Clone,Copy,PartialEq,Eq)]
    pub(crate) struct Certificate {
        pub generation: u64,
        pub conservative: bool,
        pub side_effect_free: bool,
    }

    pub(crate) struct Plan {
        certificate: Certificate,
        count: u32,
        width: u32,
        groups: u32,
        selected: [u64;4],
        queries: u32,
    }

    /// Summarized once from retired results; no per-draw history scan.
    pub(crate) struct RetiredGroups {
        count:u32,
        width:u32,
        groups:u32,
        selected:[u64;4],
        hidden:u64,
        queries:u32,
    }

    impl RetiredGroups {
        pub(crate) fn new(count:u32,width:u32,values:&[u64])->Option<Self> {
            if count==0 || count>256 || width==0 || width>8 {return None;}
            let groups=count.div_ceil(width);
            if values.len()!=groups as usize {return None;}
            let mut selected=[0u64;4];
            let mut hidden=0u64;
            let mut queries=0u32;
            for (i,&value) in values.iter().enumerate() {
                if value==0 {
                    selected[i/64]|=1u64<<(i%64);
                    hidden+=u64::from((count-i as u32*width).min(width));
                    queries+=1;
                }
            }
            Some(Self {count,width,groups,selected,hidden,queries})
        }
    }

    impl Plan {
        /// No allocation or history scan on the rejected path.
        pub(crate) fn admit(enabled:bool,current:Certificate,prior:Certificate,
            count:u32,width:u32,instances:u32,retired:&RetiredGroups)->Option<Self> {
            if !enabled || current!=prior || current.generation==0 || !current.conservative ||
                !current.side_effect_free || retired.count!=count || retired.width!=width ||
                retired.hidden*u64::from(instances)*3<8192 {
                return None;
            }
            Some(Self {certificate:current,count,width,groups:retired.groups,
                selected:retired.selected,queries:retired.queries})
        }

        #[cfg(test)]
        fn selected(&self,group:u32)->bool {
            self.selected[(group/64) as usize] & (1u64<<(group%64)) != 0
        }

        // Skip entire unselected groups; enumerate only set bits in order.
        fn selected_ranges(&self) -> impl Iterator<Item=std::ops::Range<u32>> + '_ {
            self.selected.iter().copied().enumerate().flat_map(move |(word,mut bits)| {
                std::iter::from_fn(move || {
                    if bits==0 {return None;}
                    let group=word as u32*64+bits.trailing_zeros();
                    bits &= bits-1;
                    debug_assert!(group<self.groups);
                    Some(group*self.width..((group+1)*self.width).min(self.count))
                })
            })
        }
    }

    /// One recording owns its native heap and predicate buffer. No pooling
    /// or reuse until retirement is needed for correctness.
    pub(crate) struct Recording {
        plan: Plan,
        heap: ID3D12QueryHeap,
        result: ID3D12Resource,
    }

    pub(crate) struct Resolved {
        plan: Plan,
        result: ID3D12Resource,
    }

    impl Recording {
        pub(crate) fn new(device: &ID3D12Device, plan: Plan) -> Option<Self> {
            let mut heap:Option<ID3D12QueryHeap>=None;
            unsafe {device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC {
                Type:D3D12_QUERY_HEAP_TYPE_OCCLUSION, Count:plan.queries, NodeMask:0,
            },&mut heap).ok()?;}
            let mut result:Option<ID3D12Resource>=None;
            unsafe {device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_DEFAULT,..Default::default()},
                D3D12_HEAP_FLAG_NONE,&D3D12_RESOURCE_DESC {
                    Dimension:D3D12_RESOURCE_DIMENSION_BUFFER,Width:u64::from(plan.queries)*8,
                    Height:1,DepthOrArraySize:1,MipLevels:1,
                    SampleDesc:DXGI_SAMPLE_DESC {Count:1,Quality:0},
                    Layout:D3D12_TEXTURE_LAYOUT_ROW_MAJOR,..Default::default()
                },D3D12_RESOURCE_STATE_COPY_DEST,None,&mut result).ok()?;}
            Some(Self {plan,heap:heap?,result:result?})
        }

        /// Wrap the already required producer draws, never add a proxy pass.
        /// This method consumes the recording; every query is initialized in
        /// this recording before it is resolved.
        /// # Safety
        /// The caller records a valid direct list and draws with no nested
        /// queries or predication. The certificate covers all consumer effects.
        pub(crate) unsafe fn produce(self, list: &HostList, mut draw: impl FnMut(u32)) -> Resolved {
            list.keep(&self.heap);
            list.keep(&self.result);
            let mut cursor=0;
            for (query,range) in self.plan.selected_ranges().enumerate() {
                for index in cursor..range.start {draw(index);}
                unsafe {list.list.BeginQuery(&self.heap,D3D12_QUERY_TYPE_BINARY_OCCLUSION,query as u32);}
                cursor=range.end;
                for index in range {draw(index);}
                unsafe {list.list.EndQuery(&self.heap,D3D12_QUERY_TYPE_BINARY_OCCLUSION,query as u32);}
            }
            for index in cursor..self.plan.count {draw(index);}
            unsafe {
                list.list.ResolveQueryData(&self.heap,D3D12_QUERY_TYPE_BINARY_OCCLUSION,0,self.plan.queries,&self.result,0);
                list.list.ResourceBarrier(&[crate::host::transition(&self.result,
                    D3D12_RESOURCE_STATE_COPY_DEST,D3D12_RESOURCE_STATE_PREDICATION)]);
            }
            Resolved {plan:self.plan,result:self.result}
        }
    }

    /// Ordered mandatory producer and consumer recording. Rejection, failed
    /// allocation, or invalidated consumer proof executes the original draws.
    /// # Safety
    /// Caller proves the producer/consumer coverage and side-effect contract,
    /// no nested predication, and ordered submission with no intervening reset.
    /// The intermediate callback records only the ordinary pass boundary.
    #[inline]
    pub(crate) unsafe fn record_pair(device:&ID3D12Device,producer:&HostList,consumer:&HostList,
        plan:Option<Plan>,count:u32,consumer_certificate:Certificate,
        mut producer_draw:impl FnMut(u32),between:impl FnOnce()->Certificate,mut consumer_draw:impl FnMut(u32))
        ->Option<Resolved> {
        // Reject before constructing native objects or entering either
        // predication loop. Keep the ordinary path as one linear block.
        let recording=plan.filter(|p|p.count==count && p.certificate==consumer_certificate)
            .and_then(|p|Recording::new(device,p));
        let Some(recording)=recording else {
            for i in 0..count {producer_draw(i);}
            between();
            for i in 0..count {consumer_draw(i);}
            return None;
        };
        let resolved=unsafe {recording.produce(producer,producer_draw)};
        let observed=between();
        unsafe {resolved.consume(consumer,observed,consumer_draw)};
        Some(resolved)
    }

    impl Resolved {
        /// Must be recorded after the producer in the same ordered GPU
        /// submission. A changed certificate takes the original draw path.
        /// No CPU visibility read, no fence wait, no previous zero culling.
        /// # Safety
        /// The producer is submitted before this list, with no reset or
        /// intervening content change that invalidates the certificate. No
        /// existing predicate, nested query, or side-effecting draw is allowed.
        pub(crate) unsafe fn consume(&self,list: &HostList,current: Certificate,mut draw: impl FnMut(u32)) {
            if current!=self.plan.certificate {
                for index in 0..self.plan.count {draw(index);}
                return;
            }
            list.keep(&self.result);
            let mut cursor=0;
            let mut predicated=false;
            for (query,range) in self.plan.selected_ranges().enumerate() {
                if cursor<range.start {
                    if predicated {
                        unsafe {list.list.SetPredication(None::<&ID3D12Resource>,0,D3D12_PREDICATION_OP_EQUAL_ZERO);}
                    }
                    for index in cursor..range.start {draw(index);}
                }
                unsafe {list.list.SetPredication(&self.result,query as u64*8,D3D12_PREDICATION_OP_EQUAL_ZERO);}
                predicated=true;
                cursor=range.end;
                for index in range {draw(index);}
            }
            if predicated {unsafe {list.list.SetPredication(None::<&ID3D12Resource>,0,D3D12_PREDICATION_OP_EQUAL_ZERO);}}
            for index in cursor..self.plan.count {draw(index);}
        }

        #[cfg(test)]
        pub(crate) fn result(&self)->&ID3D12Resource {&self.result}
        pub(crate) fn groups(&self)->u32 {self.plan.queries}
    }
    #[cfg(test)]
    #[test]
    fn dr40_selected_ranges_exact() {
        let cert=Certificate {generation:1,conservative:true,side_effect_free:true};
        for count in 1u32..=256 {
            for width in 1u32..=8 {
                let groups=count.div_ceil(width);
                for pattern in 0..8 {
                    let values:Vec<u64>=(0..groups).map(|g| match pattern {
                        0=>0,1=>1,2=>u64::from(g%2),3=>u64::from((g+1)%2),
                        4=>u64::from(g!=0),5=>u64::from(g+1!=groups),
                        6=>u64::from(g%64!=63),_=>u64::from(g%64!=0),
                    }).collect();
                    let retired=RetiredGroups::new(count,width,&values).unwrap();
                    let plan=Plan {certificate:cert,count,width,groups,selected:retired.selected,queries:retired.queries};
                    let ranges:Vec<_>=plan.selected_ranges().collect();
                    assert_eq!(ranges.len(),retired.queries as usize);
                    let expected:Vec<_>=(0..groups).filter(|&g|plan.selected(g))
                        .map(|g|g*width..((g+1)*width).min(count)).collect();
                    assert_eq!(ranges,expected);
                    let mut cursor=0;
                    let mut observed=Vec::new();
                    for range in ranges {
                        observed.extend((cursor..range.start).map(|i|(i,false)));
                        cursor=range.end;
                        observed.extend(range.map(|i|(i,true)));
                    }
                    observed.extend((cursor..count).map(|i|(i,false)));
                    assert_eq!(observed,(0..count).map(|i|(i,values[(i/width) as usize]==0)).collect::<Vec<_>>());
                }
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn dr39_retired_admission_exact_and_timing() {
        let cert=Certificate {generation:1,conservative:true,side_effect_free:true};
        let stale=Certificate {generation:2,..cert};
        assert!(RetiredGroups::new(0,8,&[]).is_none());
        assert!(RetiredGroups::new(257,8,&[]).is_none());
        assert!(RetiredGroups::new(65,0,&[]).is_none());
        assert!(RetiredGroups::new(65,9,&[]).is_none());
        assert!(RetiredGroups::new(65,8,&[0;8]).is_none());
        let visible=RetiredGroups::new(65,8,&[1;9]).unwrap();
        assert!(Plan::admit(true,cert,cert,65,8,512,&visible).is_none());
        let tail=RetiredGroups::new(65,8,&[1,1,1,1,1,1,1,1,0]).unwrap();
        assert_eq!((tail.hidden,tail.queries),(1,1));
        assert!(Plan::admit(true,cert,cert,65,8,128,&tail).is_none());
        let all=RetiredGroups::new(65,8,&[0;9]).unwrap();
        assert!(Plan::admit(false,cert,cert,65,8,512,&all).is_none());
        assert!(Plan::admit(true,cert,stale,65,8,512,&all).is_none());
        assert!(Plan::admit(true,cert,cert,64,8,512,&all).is_none());
        let p=Plan::admit(true,cert,cert,65,8,512,&all).unwrap();
        assert_eq!(p.queries,9);
        let edge=RetiredGroups::new(256,1,&[0;256]).unwrap();
        let p=Plan::admit(true,cert,cert,256,1,512,&edge).unwrap();
        assert!((0..256).all(|i|p.selected(i)));
        // Isolate recurring admission: summary constructed once at retirement,
        // compared with constructing the exact same summary for each call.
        for (count,width) in [(65u32,8u32),(256,8),(256,1)] {
            let values:Vec<u64>=(0..count.div_ceil(width)).map(|i|u64::from(i%2)).collect();
            let retired=RetiredGroups::new(count,width,&values).unwrap();
            let measure=|cached:bool| {
                let t=std::time::Instant::now();
                let mut sum=0u64;
                for _ in 0..8192 {
                    let result=if cached {
                        Plan::admit(true,cert,cert,count,width,512,std::hint::black_box(&retired))
                    } else {
                        let rebuilt=RetiredGroups::new(count,width,std::hint::black_box(&values)).unwrap();
                        Plan::admit(true,cert,cert,count,width,512,&rebuilt)
                    };
                    sum+=std::hint::black_box(result).map_or(0,|p|u64::from(p.queries));
                }
                (t.elapsed().as_nanos(),sum)
            };
            let mut deltas=Vec::new();
            for pair in 0..16 {
                let (a,b)=if pair%2==0 {(measure(false),measure(true))}
                    else {let b=measure(true);(measure(false),b)};
                assert_eq!(a.1,b.1);
                deltas.push((b.0 as f64/a.0 as f64-1.0)*100.0);
                println!("DR39_ADMISSION_PAIR count={count} width={width} pair={pair} scan_ns={} cached_ns={} checksum={}",a.0,b.0,a.1);
            }
            deltas.sort_by(f64::total_cmp);
            let median=(deltas[7]+deltas[8])/2.0;
            println!("DR39_ADMISSION_GATE count={count} width={width} pct={median:+.6} exact");
            assert!(median<=0.0);
        }
    }

}
