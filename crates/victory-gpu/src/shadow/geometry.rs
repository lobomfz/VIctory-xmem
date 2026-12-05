//! Explicitly owner-published, immutable vertex/index geometry. No inferred
//! immutability from storage completion, virtual addresses or write-watch.
#![allow(dead_code)] // experimental owner API; title family not admitted yet
use crate::host::{Host, HostList};
use std::collections::BTreeMap;
use std::sync::{Arc, atomic::{AtomicU64, Ordering}};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::DXGI_SAMPLE_DESC};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct Token(u64);

/// Backing allocation identity, not a title virtual address; aliases must
/// carry the same allocation ID and backing-relative offsets.
#[derive(Clone, Copy)]
pub(crate) struct Span {
    pub(crate) allocation: u64,
    pub(crate) start: u64,
    pub(crate) len: u64,
}
impl Span {
    fn end(self) -> Option<u64> { self.start.checked_add(self.len) }
    fn overlaps(self, other: Self) -> bool {
        self.allocation == other.allocation && self.start < other.end().unwrap_or(u64::MAX)
            && other.start < self.end().unwrap_or(u64::MAX)
    }
}
pub(crate) struct Generation {
    span: Span,
    resource: ID3D12Resource,
    // taken only under the serialized Host submission lock
    upload: std::sync::Mutex<Option<ID3D12Resource>>,
    charged: u64,
    live: Arc<AtomicU64>,
}
impl Generation {
    pub(crate) fn pending(&self) -> bool {
        self.upload.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// The first *submitted* reader uploads once in its ordinary prelude.
    /// The caller holds the host submission lock. The upload is retained
    /// by that reader until its fence; later submissions use queue ordering.
    pub(crate) fn record_upload(&self, owner: &HostList, prelude: &ID3D12GraphicsCommandList) {
        let Some(upload) = self.upload.lock().unwrap_or_else(|e| e.into_inner()).take() else { return; };
        owner.keep(&upload);
        unsafe {
            prelude.CopyBufferRegion(&self.resource, 0, &upload, 0, self.span.len);
            prelude.ResourceBarrier(&[crate::host::transition(&self.resource,
                D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_GENERIC_READ)]);
        }
        #[cfg(test)]
        UPLOADS.fetch_add(1, Ordering::Relaxed);
    }
}
#[cfg(test)]
static UPLOADS: AtomicU64 = AtomicU64::new(0);

impl Drop for Generation {
    fn drop(&mut self) { self.live.fetch_sub(self.charged, Ordering::AcqRel); }
}

/// Mutated only by the explicit streaming owner. Published generations
/// never change. The normal Shadow refresh path remains the fallback.
pub(crate) struct GeometryGenerations {
    next: u64,
    budget: u64,
    live: Arc<AtomicU64>,
    entries: BTreeMap<Token, Arc<Generation>>,
}
impl GeometryGenerations {
    pub(crate) fn new(budget: u64) -> Self {
        Self { next: 1, budget, live: Arc::new(AtomicU64::new(0)), entries: BTreeMap::new() }
    }

    /// The caller transfers an owned immutable byte snapshot, not an
    /// unprotected title pointer. Publication does not submit or wait.
    /// The first submitted reader's prelude makes the generation visible.
    /// Unsubmitted/invalidated generations never consume GPU copy work.
    pub(crate) fn publish(&mut self, host: &Host, span: Span, bytes: Vec<u8>) -> Option<Token> {
        if span.len == 0 || span.end().is_none() || span.len != bytes.len() as u64
            || self.entries.values().any(|g| g.span.overlaps(span)) { return None; }
        let charged = span.len.checked_add(65535)? & !65535;
        if self.live.load(Ordering::Acquire).checked_add(charged)? > self.budget { return None; }
        let token = Token(self.next);
        let next = self.next.checked_add(1)?;
        let (upload, ptr) = host.upload_buffer(span.len)?;
        if ptr.is_null() { return None; }
        let heap = D3D12_HEAP_PROPERTIES { Type:D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension:D3D12_RESOURCE_DIMENSION_BUFFER, Width:span.len, Height:1,
            DepthOrArraySize:1, MipLevels:1, SampleDesc:DXGI_SAMPLE_DESC{Count:1,Quality:0},
            Layout:D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default()
        };
        let mut resource: Option<ID3D12Resource> = None;
        unsafe {
            host.device.CreateCommittedResource(&heap,D3D12_HEAP_FLAG_NONE,&desc,
                D3D12_RESOURCE_STATE_COPY_DEST,None,&mut resource).ok()?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(),ptr,bytes.len());
            upload.Unmap(0,None);
        }
        let resource = resource?;
        self.live.fetch_add(charged,Ordering::AcqRel);
        self.entries.insert(token,Arc::new(Generation{span,resource,upload:std::sync::Mutex::new(Some(upload)),charged,live:self.live.clone()}));
        self.next=next;
        Some(token)
    }

    /// Resolve only a current token and in-range read. The list retains the
    /// generation until its final fence/reset even after owner invalidation.
    pub(crate) fn bind_read(&self, list: &HostList, token: Token, offset: u64, len: u64) -> Option<u64> {
        let g = self.entries.get(&token)?;
        if len == 0 || offset.checked_add(len)? > g.span.len { return None; }
        let va = unsafe { g.resource.GetGPUVirtualAddress() }.checked_add(offset)?;
        list.keep_geometry(g.clone());
        Some(va)
    }

    /// Before any write, alias remapping or release, revoke every overlapping
    /// generation for this backing allocation. Previously recorded GPU reads
    /// still name their immutable old resource; future binds must republish.
    pub(crate) fn invalidate(&mut self, span: Span) {
        if span.len == 0 { return; }
        self.entries.retain(|_,g| !g.span.overlaps(span));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    fn record_read(host: &Host, store: &GeometryGenerations, token: Token, size:u64) -> (HostList,ID3D12Resource) {
        let list=host.new_list().unwrap();
        assert!(store.bind_read(&list,token,0,size).is_some());
        assert!(store.bind_read(&list,token,size,1).is_none());
        let back=host.read_back_buffer(size).unwrap();list.keep(&back);
        let g=store.entries.get(&token).unwrap();
        unsafe { list.list.CopyBufferRegion(&back,0,&g.resource,0,size); }
        list.close();(list,back)
    }
    fn verify(back:&ID3D12Resource,want:&[u8]) {
        let mut p=std::ptr::null_mut();
        unsafe {
            back.Map(0,None,Some(&mut p)).unwrap();
            assert!(!p.is_null());
            assert_eq!(std::slice::from_raw_parts(p.cast::<u8>(),want.len()),want);
            back.Unmap(0,None);
        }
    }
    // Real write-watched title allocation and the ordinary registered Shadow
    // path, including refresh deduplication, upload and synchronous retirement.
    struct Watched {
        at: usize,
        size: usize,
    }
    impl Watched {
        fn new(size: usize) -> Self {
            use windows_sys::Win32::System::Memory::*;
            let at = unsafe { VirtualAlloc(std::ptr::null(), size,
                MEM_RESERVE | MEM_COMMIT | 0x20_0000, PAGE_READWRITE) } as usize;
            assert_ne!(at, 0);
            super::super::register(at, at as u64, size as u64);
            Self { at, size }
        }
    }
    impl Drop for Watched {
        fn drop(&mut self) {
            super::super::unregister(self.at, self.at as u64);
            crate::watch::title_memory_unmapping(self.at, self.size);
            unsafe { windows_sys::Win32::System::Memory::VirtualFree(
                self.at as _, 0, windows_sys::Win32::System::Memory::MEM_RELEASE); }
        }
    }

    #[test]
    #[ignore = "real production Shadow and immutable prelude comparison"]
    fn owned_geometry_against_shadow_cache() {
        let host = crate::host::host().expect("D3D12 device");
        let blocks = std::env::var("GEOMETRY_BLOCKS").unwrap_or("4".into()).parse::<usize>().unwrap();
        assert!(blocks == 4 || blocks == 8);
        for size in [65536usize, 1048576] {
            for period in [1usize, 4, 16] {
                let inputs: Vec<Vec<u8>> = (0..16).map(|g|
                    (0..size).map(|i| (i.wrapping_mul(17) + g * 113) as u8).collect()
                ).collect();
                let run = |candidate: bool| {
                    let source = Watched::new(size);
                    let span = Span { allocation: source.at as u64, start: 0, len: size as u64 };
                    let mut store = GeometryGenerations::new(4 * size as u64);
                    let mut token = None;
                    let back = host.read_back_buffer(size as u64).unwrap();
                    let list = host.new_list().unwrap();
                    let before = UPLOADS.load(Ordering::Relaxed);
                    let shadow_before = super::super::CARD_STATS[0].load(Ordering::Relaxed);
                    let mut refreshes = 0;
                    let mut verified = 0;
                    let mut ns = 0u128;
                    for i in 0..16 {
                        let data = &inputs[i / period];
                        let start = Instant::now();
                        if i % period == 0 {
                            // The explicit fixture owner revokes before mutation.
                            store.invalidate(span);
                            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), source.at as *mut u8, size); }
                            if candidate {
                                let owned = unsafe { std::slice::from_raw_parts(source.at as *const u8, size) }.to_vec();
                                token = Some(store.publish(host, span, owned).expect("publish"));
                            }
                        }
                        let buffer = if candidate {
                            let token = token.unwrap();
                            assert!(store.bind_read(&list, token, 0, size as u64).is_some());
                            store.entries.get(&token).unwrap().resource.clone()
                        } else {
                            let shadow = super::super::find(source.at as u64, size as u64).expect("registered shadow");
                            assert!(!shadow.in_place(), "this control is the two-sided cache, not UM");
                            shadow.refresh(&list, source.at as u64, size as u64);
                            refreshes += 1;
                            shadow.buffer.clone()
                        };
                        list.keep(&buffer);
                        list.keep(&back);
                        unsafe { list.list.CopyBufferRegion(&back, 0, &buffer, 0, size as u64); }
                        list.close();
                        host.execute(&[&list]);
                        list.reset();
                        ns += start.elapsed().as_nanos();
                        // Exclude the independent oracle's CPU comparison, not the
                        // actual GPU copy or fence, from the measured wall time.
                        verify(&back, data);
                        verified += 1;
                    }
                    assert_eq!(verified, 16);
                    let uploads = UPLOADS.load(Ordering::Relaxed) - before;
                    let shadow_bytes = super::super::CARD_STATS[0].load(Ordering::Relaxed) - shadow_before;
                    assert_eq!(uploads, if candidate { (16 / period) as u64 } else { 0 });
                    if !candidate {
                        assert_eq!(shadow_bytes, (16 / period * size) as u64,
                            "baseline must actually reuse its write-watched cached copies");
                    } else {
                        assert_eq!(shadow_bytes, 0);
                    }
                    assert_eq!(host.log_messages(), None);
                    (ns, refreshes, shadow_bytes + uploads * size as u64)
                };
                for arm in [false, true] { run(arm); }
                for block in 0..blocks {
                    for candidate in if block % 2 == 0 { [false,true,true,false] } else { [true,false,false,true] } {
                        let (ns, refreshes, bytes) = run(candidate);
                        println!("GEOMETRY_SHADOW_EXACT size={size} period={period} block={block} candidate={} ns={ns} refreshes={refreshes} uploaded_bytes={bytes}", candidate as u8);
                    }
                }
            }
        }
    }

    #[test]
    #[ignore="explicit D3D12 execution required"]
    fn owned_geometry_generations_exact() {
        let host=crate::host::host().expect("D3D12 device");
        let span=Span{allocation:19,start:65536,len:65536};
        let alias=Span{allocation:19,start:65536+100,len:4};
        let mut store=GeometryGenerations::new(2*65536);
        let old=vec![0x31;span.len as usize];let new=vec![0xa7;span.len as usize];
        let before=UPLOADS.load(Ordering::Relaxed);
        let first=store.publish(host,span,old.clone()).unwrap();
        assert_eq!(UPLOADS.load(Ordering::Relaxed),before,"publication must not submit");
        let (abandoned,_)=record_read(host,&store,first,span.len);
        abandoned.reset();
        assert_eq!(UPLOADS.load(Ordering::Relaxed),before);
        assert!(store.publish(host,span,new.clone()).is_none());
        let (old_list,old_back)=record_read(host,&store,first,span.len);
        store.invalidate(alias);
        assert!(store.bind_read(&old_list,first,0,1).is_none());
        let second=store.publish(host,span,new.clone()).unwrap();
        let (new_list,new_back)=record_read(host,&store,second,span.len);
        let (other_list,other_back)=record_read(host,&store,second,span.len);
        store.invalidate(span);
        // Both retired resources are still charged while their lists hold them.
        assert_eq!(store.live.load(Ordering::Acquire),2*65536);
        assert!(store.publish(host,span,old.clone()).is_none());
        assert_eq!(UPLOADS.load(Ordering::Relaxed),before);
        host.execute(&[&other_list,&old_list,&new_list]);
        verify(&old_back,&old);verify(&new_back,&new);verify(&other_back,&new);
        assert_eq!(UPLOADS.load(Ordering::Relaxed)-before,2,"one actual prelude copy per generation");
        old_list.reset();new_list.reset();other_list.reset();
        assert_eq!(store.live.load(Ordering::Acquire),0);
        assert_eq!(host.log_messages(),None);
        println!("GEOMETRY_GENERATIONS_EXACT alias stale-token overlap budget fence old/new");
        let blocks=std::env::var("GEOMETRY_BLOCKS").unwrap_or("4".into()).parse::<usize>().unwrap();
        assert!(blocks==4||blocks==8);
        for size in [65536u64,1048576] {
            for period in [4usize,16] {
                let span=Span{allocation:22,start:0,len:size};
                let inputs:Vec<Vec<u8>>=(0..4).map(|g|(0..size).map(|i|(i.wrapping_mul(17)+g*113) as u8).collect()).collect();
                for b in 0..blocks {
                    for a in 0..4 {
                        let candidate=((a==1||a==2)^(b%2==1));
                        let mut store=GeometryGenerations::new(4*size);
                        let mut token=None;let mut uploads=0;
                        let actual_before=UPLOADS.load(Ordering::Relaxed);
                        let start=Instant::now();
                        for i in 0..16 {
                            let data=&inputs[i/period];
                            if !candidate||i%period==0 {
                                store.invalidate(span);
                                token=Some(store.publish(host,span,data.clone()).unwrap());uploads+=1;
                            }
                            let (list,back)=record_read(host,&store,token.unwrap(),size);
                            host.execute(&[&list]);verify(&back,data);list.reset();
                        }
                        assert_eq!(uploads,if candidate{16/period}else{16});
                        assert_eq!(UPLOADS.load(Ordering::Relaxed)-actual_before,uploads as u64);
                        println!("GEOMETRY_SAMPLE size={size} period={period} block={b} arm={a} candidate={} uploads={uploads} bytes={} ms={:.6}",candidate as u8,uploads as u64*size,start.elapsed().as_secs_f64()*1000.0);
                    }
                }
            }
        }
        assert_eq!(host.log_messages(),None);
        println!("GEOMETRY_COMPLETE blocks={blocks}");
    }
}
