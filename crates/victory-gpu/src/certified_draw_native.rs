//! Scoped native recorder for caller-proven immutable draw batches.
use crate::host::HostList;
use windows::Win32::Graphics::Direct3D12::*;

/// One immutable internally bound pass. No guest or arbitrary shader
/// can manufacture the proof from a pipeline hash or a matching scissor.
pub(crate) struct CertifiedPass<'a> {
    list:&'a HostList,
    pipeline:&'a ID3D12PipelineState,
    root:&'a ID3D12RootSignature,
    color:&'a ID3D12Resource,
    depth:&'a ID3D12Resource,
    epoch:u64,
    instances:u32,
    statistics_observable:bool,
}

impl<'a> CertifiedPass<'a> {
    /// # Safety
    /// The exact bound PSO/root/resources must stay unchanged until
    /// record() returns. Caller proves a full-screen triangle, single
    /// viewport/sample, identical draw arguments, no shader side effects,
    /// no cross-pixel reads/feedback or derivative/scissor dependence,
    /// no primitive/vertex/instance IDs affecting output, and no active
    /// query or predicate within the batch. No intervening operations.
    /// Pipeline statistics/primitive observations explicitly disable
    /// merging; callers may not infer their absence from a shader.
    pub(crate) unsafe fn new(list:&'a HostList,pipeline:&'a ID3D12PipelineState,
        root:&'a ID3D12RootSignature,color:&'a ID3D12Resource,depth:&'a ID3D12Resource,
        instances:u32,statistics_observable:bool)->Self {
        Self {list,pipeline,root,color,depth,epoch:list.epoch(),instances,statistics_observable}
    }

    /// Records the actual native commands; a stale/incompatible proof
    /// returns None before any command so the caller uses its old path.
    /// The original scissor and stencil state are restored to the last
    /// logical draw even if the last physical rectangle was merged.
    pub(crate) unsafe fn record(&self,list:&HostList,pipeline:&ID3D12PipelineState,
        root:&ID3D12RootSignature,color:&ID3D12Resource,depth:&ID3D12Resource,
        draws:&[crate::certified_draw::Draw])->Option<u32> {
        use windows::core::Interface;
        if list.queries().open() || !std::ptr::eq(list,self.list) || self.epoch!=list.epoch() ||
            self.pipeline.as_raw()!=pipeline.as_raw() || self.root.as_raw()!=root.as_raw() ||
            self.color.as_raw()!=color.as_raw() || self.depth.as_raw()!=depth.as_raw() ||
            self.instances==0 || draws.is_empty() || draws.len()>256 ||
            draws.iter().any(|d|!d.rect.valid() || d.segment!=draws[0].segment) {
            return None;
        }
        // Scope owns the entire batch. Retain the exact bound objects
        // until the list retires; no descriptor/address-only identity.
        list.keep(pipeline);list.keep(root);list.keep(color);list.keep(depth);
        let mut emitted=0;
        let mut stencil=None;
        let mut last_rect=None;
        let set_rect=|rect:crate::certified_draw::Rect| {
            unsafe {list.list.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                left:rect.left,top:rect.top,right:rect.right,bottom:rect.bottom
            }]);}
        };
        crate::certified_draw::runs(draws,!self.statistics_observable,|_,_,draw|{
            if stencil!=Some(draw.stencil) {
                unsafe {list.list.OMSetStencilRef(draw.stencil);}
                stencil=Some(draw.stencil);
            }
            set_rect(draw.rect);
            last_rect=Some(draw.rect);
            unsafe {list.list.DrawInstanced(3,self.instances,0,0);}
            emitted+=1;
        });
        let last=draws.last().unwrap().rect;
        if last_rect!=Some(last) {set_rect(last);}
        Some(emitted)
    }
}

