//! Opt-in native binary query path. The default guest result stays visible.
//! Native values require a complete local producer and explicit opt-in.
use crate::{host::HostList,object::This,queue::Written};
use std::collections::HashMap;
use std::sync::{Arc,Weak,Mutex,OnceLock,atomic::{AtomicBool,AtomicU64,Ordering}};
use windows::Win32::Graphics::Direct3D12::*;

pub(crate) fn enabled()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    *ON.get_or_init(||std::env::var("VICTORY_NATIVE_BINARY_QUERY").ok().as_deref()==Some("1"))
}

fn next_id(count:u64)->u64 {
    static NEXT:AtomicU64=AtomicU64::new(1);
    NEXT.fetch_add(count,Ordering::Relaxed)
}
fn heaps()->&'static Mutex<HashMap<usize,(u64,u32)>> {
    static HEAPS:OnceLock<Mutex<HashMap<usize,(u64,u32)>>>=OnceLock::new();
    HEAPS.get_or_init(Mutex::default)
}
pub(super) fn register(heap:This,count:u32) {
    heaps().lock().unwrap_or_else(|e|e.into_inner()).insert(heap as usize,(next_id(1),count));
}
pub(crate) fn token(heap:This,kind:u32)->Option<(u64,u32)> {
    if kind!=1 || !enabled() || heap.is_null() {return None;}
    heaps().lock().unwrap_or_else(|e|e.into_inner()).get(&(heap as usize)).copied()
}
pub(super) fn unregister(heap:This,token:Option<(u64,u32)>) {
    if let Some(token)=token {
        let mut map=heaps().lock().unwrap_or_else(|e|e.into_inner());
        if map.get(&(heap as usize))==Some(&token) {map.remove(&(heap as usize));}
    }
}

// Recording tokens are offsets only. A submitted occurrence gets its own
// readback and registry identity, even when the same body runs twice.
const CAPACITY:u32=256;
type Words=HashMap<u64,Weak<Batch>>;
fn words()->&'static Mutex<Words> {
    static WORDS:OnceLock<Mutex<Words>>=OnceLock::new();
    WORDS.get_or_init(Mutex::default)
}
struct Batch {
    id:u64,
    visible:[AtomicU64;4],
}
impl Batch {
    fn new(late:bool)->Option<Arc<Self>> {
        let id=if late {
            static NEXT:AtomicU64=AtomicU64::new(1);
            NEXT.fetch_update(Ordering::Relaxed,Ordering::Relaxed,
                |n|(n<u64::MAX/256).then_some(n+1)).ok()?
        } else {0};
        let batch=Arc::new(Self {id,visible:std::array::from_fn(|_|AtomicU64::new(u64::MAX))});
        if late {
            words().lock().unwrap_or_else(|e|e.into_inner()).insert(id,Arc::downgrade(&batch));
        }
        Some(batch)
    }

    fn value(&self,index:usize)->u64 {
        (self.visible[index/64].load(Ordering::Acquire)>>(index%64))&1
    }
}
impl Drop for Batch {
    fn drop(&mut self) {
        if self.id!=0 {words().lock().unwrap_or_else(|e|e.into_inner()).remove(&self.id);}
    }
}
pub(crate) fn value(token:u64)->u64 {
    if token==0 {return 1;}
    let entry=words().lock().unwrap_or_else(|e|e.into_inner()).get(&(token>>8)).cloned();
    entry.and_then(|b|b.upgrade().map(|b|b.value((token&255) as usize))).unwrap_or(1)
}

// The body resolves into device-local storage. An ordered epilogue copies
// that occurrence into a unique readback before another body can reuse it.
struct Readback {
    resource:ID3D12Resource,
    used:u32,
}
impl Readback {
    fn new()->Option<Self> {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        let host=crate::host::host()?;
        let mut resource:Option<ID3D12Resource>=None;
        unsafe {host.device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_DEFAULT,..Default::default()},
            D3D12_HEAP_FLAG_NONE,&D3D12_RESOURCE_DESC {
                Dimension:D3D12_RESOURCE_DIMENSION_BUFFER,Width:u64::from(CAPACITY)*8,
                Height:1,DepthOrArraySize:1,MipLevels:1,
                SampleDesc:DXGI_SAMPLE_DESC {Count:1,Quality:0},
                Layout:D3D12_TEXTURE_LAYOUT_ROW_MAJOR,..Default::default()
            },D3D12_RESOURCE_STATE_COPY_DEST,None,&mut resource).ok()?;}
        Some(Self {resource:resource?,used:0})
    }
}

pub(crate) struct Submission {
    source:ID3D12Resource,
    resource:Option<ID3D12Resource>,
    batch:Arc<Batch>,
    count:u32,
    retired:AtomicBool,
}

const SNAPSHOT_BYTES:u64=CAPACITY as u64*8;

impl Drop for Submission {
    fn drop(&mut self) {
        // Only a positively completed occurrence can reenter the existing
        // bounded pool. A failed signal or device removal never qualifies.
        if self.retired.load(Ordering::Acquire) {
            if let Some(resource)=self.resource.take() {
                crate::texback::recycle(SNAPSHOT_BYTES,resource);
            }
        }
    }
}

impl Submission {
    fn new(source:&Readback,host:&crate::host::Host,late:bool)->Option<Self> {
        if source.used==0 {return None;}
        let batch=Batch::new(late)?;
        let resource=crate::texback::ready_buffer(SNAPSHOT_BYTES)
            .or_else(||host.read_back_buffer(SNAPSHOT_BYTES))?;
        Some(Self {
            source:source.resource.clone(),
            resource:Some(resource),
            batch,
            count:source.used,
            retired:AtomicBool::new(false),
        })
    }

    pub(crate) fn record(&self,list:&ID3D12GraphicsCommandList) {
        unsafe {
            list.ResourceBarrier(&[crate::host::transition(&self.source,
                D3D12_RESOURCE_STATE_COPY_DEST,D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(self.resource.as_ref().unwrap(),0,&self.source,0,u64::from(self.count)*8);
            list.ResourceBarrier(&[crate::host::transition(&self.source,
                D3D12_RESOURCE_STATE_COPY_SOURCE,D3D12_RESOURCE_STATE_COPY_DEST)]);
        }
    }

    pub(crate) fn land(&self,completed:bool) {
        if !completed {return;}
        let resource=self.resource.as_ref().unwrap();
        let mut data=std::ptr::null_mut();
        let mapped=unsafe {resource.Map(0,None,Some(&mut data))}.is_ok();
        if mapped && !data.is_null() {
            // Publish one compact word per 64 binary query results.
            // Unused bits retain the conservative visible fallback.
            for word in 0..self.count.div_ceil(64) as usize {
                let first=word*64;
                let end=(first+64).min(self.count as usize);
                let mut visible=u64::MAX;
                for i in first..end {
                    if unsafe {data.cast::<u64>().add(i).read_unaligned()}==0 {
                        visible &= !(1u64<<(i-first));
                    }
                }
                self.batch.visible[word].store(visible,Ordering::Release);
            }
        }
        if mapped {unsafe {resource.Unmap(0,None);}}
        self.retired.store(true,Ordering::Release);
    }

    // The synchronous path already holds the exact submission owner.
    // Avoid registry lookup/Weak upgrade for every published query word.
    pub(crate) fn resolve_written(written:Written,snapshot:Option<&Self>)->Written {
        match written {
            Written::NativeBinary(offset)=>Written::Value(snapshot
                .filter(|s|offset<u64::from(s.count))
                .map_or(1,|s|s.batch.value(offset as usize))),
            other=>other,
        }
    }

    pub(crate) fn rebind(written:Written,snapshot:Option<&Self>)->Written {
        match written {
            Written::NativeBinary(offset)=>Written::NativeBinary(snapshot
                .filter(|s|offset<u64::from(s.count))
                .map_or(0,|s|(s.batch.id<<8)|offset)),
            other=>other,
        }
    }
}

pub(crate) struct State {
    identity:u64,
    count:u32,
    heap:Option<ID3D12QueryHeap>,
    active:Option<u32>,
    ended:[bool;256],
    invalid:bool,
    readback:Option<Readback>,
}
impl Default for State {
    fn default()->Self {Self {identity:0,count:0,heap:None,active:None,ended:[false;256],invalid:false,readback:None}}
}
impl State {
    pub(crate) fn submission(&self,host:&crate::host::Host,late:bool)->Option<Submission> {
        Submission::new(self.readback.as_ref()?,host,late)
    }
    pub(crate) fn uncertain(&mut self,list:&HostList) {
        if self.active.is_some() {self.finish(list);}
    }
    pub(crate) fn finish(&mut self,list:&HostList) {
        if let Some(index)=self.active.take() {
            if let Some(heap)=&self.heap {
                unsafe {list.list.EndQuery(heap,D3D12_QUERY_TYPE_BINARY_OCCLUSION,index);}
            }
            self.invalid=true;
        }
    }
    pub(crate) fn mark(&mut self,list:&HostList,id:u64,count:u32,index:u32,begin:bool) {
        if self.invalid {return;}
        if id==0 || count==0 || count>256 || index>=count || (self.identity!=0 && (self.identity!=id || self.count!=count)) {
            self.finish(list);self.invalid=true;return;
        }
        if self.heap.is_none() {
            if !begin {self.invalid=true;return;}
            let Some(host)=crate::host::host() else {self.invalid=true;return;};
            let mut heap=None;
            if unsafe {host.device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC {
                Type:D3D12_QUERY_HEAP_TYPE_OCCLUSION,Count:count,NodeMask:0,
            },&mut heap)}.is_err() || heap.is_none() {self.invalid=true;return;}
            self.identity=id;self.count=count;self.heap=heap;
        }
        if begin {
            if self.active.is_some() {self.finish(list);self.invalid=true;return;}
            self.ended[index as usize]=false;
            unsafe {list.list.BeginQuery(self.heap.as_ref().unwrap(),D3D12_QUERY_TYPE_BINARY_OCCLUSION,index);}
            self.active=Some(index);
        } else if self.active==Some(index) {
            unsafe {list.list.EndQuery(self.heap.as_ref().unwrap(),D3D12_QUERY_TYPE_BINARY_OCCLUSION,index);}
            self.active=None;self.ended[index as usize]=true;
        } else {self.finish(list);self.invalid=true;}
    }
    pub(crate) fn resolve(&mut self,list:&HostList,id:u64,first:u32,count:u32,buffer:This,dst:*mut u8)->bool {
        let Some(end)=first.checked_add(count) else {return false;};
        if self.invalid || id==0 || self.identity!=id || self.active.is_some() || count==0 ||
            count>CAPACITY || end>self.count || !self.ended[first as usize..end as usize].iter().all(|v|*v) {return false;}
        let Some(heap)=&self.heap else {return false;};
        if self.readback.is_none() {self.readback=Readback::new();}
        let Some(readback)=&mut self.readback else {return false;};
        let at=readback.used;
        if count>CAPACITY-at {return false;}
        unsafe {list.list.ResolveQueryData(heap,D3D12_QUERY_TYPE_BINARY_OCCLUSION,first,count,&readback.resource,u64::from(at)*8);}
        readback.used=at+count;
        list.defer_native_query_words(buffer,dst,u64::from(at),count);
        true
    }
}
#[cfg(test)]
pub(crate) fn test_heap(count:u32)->This {
    let mut heap=std::ptr::null();
    assert_eq!(super::create(std::ptr::null(),&super::Desc {kind:0,count,nodes:0},&super::HEAP_IIDS[0],&mut heap),crate::object::S_OK);
    heap
}

#[cfg(test)]
#[test]
fn dr48_guest_binary_submission_tokens_exact() {
    let a=Batch::new(true).unwrap();
    let b=Batch::new(true).unwrap();
    let ta=(a.id<<8)|17;
    let tb=(b.id<<8)|17;
    assert_ne!(ta,tb);
    a.visible[0].store(u64::MAX & !(1<<17),Ordering::Release);
    assert_eq!((value(ta),value(tb),value(0)),(0,1,1));
    for i in [0,63,64,127,128,191,192,255] {assert_eq!(a.value(i),1);}
    for word in 0..4 {a.visible[word].store(1,Ordering::Release);}
    for i in 0..256 {assert_eq!(a.value(i),u64::from(i%64==0));}
    b.visible[0].store(u64::MAX & !(1<<17),Ordering::Release);
    drop(a);
    assert_eq!((value(ta),value(tb)),(1,0));
    drop(b);
    assert_eq!(value(tb),1);
}

#[cfg(test)]
#[test]
fn dr51_guest_binary_retired_snapshot_pool() {
    use windows::core::Interface;
    let host=crate::host::host().expect("WARP host");
    let mut source=Readback::new().unwrap();
    source.used=1;
    let local=Submission::new(&source,host,false).unwrap();
    let late=Submission::new(&source,host,true).unwrap();
    assert_eq!(local.batch.id,0);
    assert_ne!(late.batch.id,0);
    let local_resource=local.resource.as_ref().unwrap().clone();
    let late_resource=late.resource.as_ref().unwrap().clone();
    assert_ne!(local_resource.as_raw(),late_resource.as_raw());
    // An unsubmitted/uncompleted occurrence cannot return to the pool.
    late.land(false);
    drop(late);
    let another=Submission::new(&source,host,false).unwrap();
    assert_ne!(another.resource.as_ref().unwrap().as_raw(),late_resource.as_raw());
    assert_ne!(another.resource.as_ref().unwrap().as_raw(),local_resource.as_raw());
    let body=host.new_list().unwrap();
    local.record(&body.list);
    body.close();
    host.execute(&[&body]);
    assert!(unsafe {host.device.GetDeviceRemovedReason()}.is_ok());
    local.land(true);
    drop(local);
    let reused=Submission::new(&source,host,false).unwrap();
    assert_eq!(reused.resource.as_ref().unwrap().as_raw(),local_resource.as_raw());
    assert_eq!(reused.batch.value(0),1);
    assert_eq!(value(0),1);
    println!("DR51_SNAPSHOT_POOL distinct live buffers, completed-only recycling, fresh visibility");
}
