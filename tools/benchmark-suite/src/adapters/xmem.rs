use std::path::Path;

use anyhow::{Context, Result};
use victory_formats::texture::{Layout, Texture};
use victory_pipeline::{Cache, Converter};
use victory_shader::{dxbc, emit, native, resource, spill, structure};

use crate::adapter::{
    AdapterOutcome, BenchmarkAdapter, DescriptorRunOutput, ShaderTranslationOutput, SyncRunOutput,
    TextureDetileOutput, TextureLayoutOutput,
};
use crate::env::GpuCapability;
use crate::fixtures::TextureJob;
use crate::gpu_bridge;
use crate::protocol::{AdapterInfo, PROTOCOL_VERSION};

pub struct XmemAdapter;

impl Default for XmemAdapter {
    fn default() -> Self {
        Self
    }
}

struct IdentityAssetConverter;

impl Converter for IdentityAssetConverter {
    fn id(&self) -> &'static str {
        "bench_pipeline_cache"
    }

    fn version(&self) -> u32 {
        1
    }

    fn convert(&self, input: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(input.len() + 4);
        out.extend_from_slice(&0x5643_4143u32.to_le_bytes());
        out.extend_from_slice(input);
        Ok(out)
    }
}

#[cfg(windows)]
mod win_runtime {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::time::Instant;

    use anyhow::{Result, bail};
    use victory_gpu::device::{CHECKED_VERSION, IID as DEVICE_IID, create as d3d12x_create_device};
    use victory_gpu::object::{HRESULT, Iid, Object};
    use victory_hle::registry;

    use crate::adapter::{DescriptorRunOutput, SyncRunOutput};

    type This = *const Object;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct HeapDesc {
        kind: u32,
        count: u32,
        flags: u32,
        nodes: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Placement {
        address: u64,
        size: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PlacedHeapDesc {
        desc: HeapDesc,
        placement: Placement,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[inline]
    unsafe fn vtable_slot<F: Copy>(this: *const c_void, byte_offset: usize) -> F {
        // SAFETY: caller ensures `this` points to a valid COM object whose first
        // word is a vtable pointer and `byte_offset` is within the vtable.
        unsafe {
            let table = *(this as *const *const *const ());
            let fn_ptr = *table.add(byte_offset / size_of::<*const ()>());
            std::mem::transmute_copy(&fn_ptr)
        }
    }

    fn ensure_d3d12x_device() -> Result<This> {
        let mut dev: This = std::ptr::null();
        let version = CHECKED_VERSION;
        let hr = d3d12x_create_device(std::ptr::null(), &version, &DEVICE_IID, &mut dev);
        if hr < 0 || dev.is_null() {
            bail!("victory_gpu::device::create failed with HRESULT {hr:#x}");
        }
        Ok(dev)
    }

    fn release_com(obj: This) {
        if obj.is_null() {
            return;
        }
        type ReleaseFn = extern "system" fn(This) -> u32;
        // SAFETY: valid COM object with IUnknown::Release at slot 2 (0x10).
        let release = unsafe { vtable_slot::<ReleaseFn>(obj.cast(), 0x10) };
        release(obj);
    }

    fn find_hle_export(dll: &str, name: &str) -> Option<usize> {
        registry()
            .iter()
            .filter(|m| m.serves(dll))
            .flat_map(|m| m.exports.iter())
            .find(|e| e.name == name)
            .map(|e| e.address)
    }

    pub fn descriptor_heap_exercise(
        view_slots: usize,
        sampler_slots: usize,
        copy_count: usize,
    ) -> Result<DescriptorRunOutput> {
        let dev = ensure_d3d12x_device()?;
        const HEAP_IID: Iid = [
            0x1d, 0x47, 0xfb, 0x8e, 0x6c, 0x61, 0x49, 0x4f, 0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63,
            0xfa, 0x51,
        ];
        type CreateHeapFn =
            extern "system" fn(This, *const PlacedHeapDesc, *const Iid, *mut This) -> HRESULT;
        type IncSizeFn = extern "system" fn(This, u32) -> u32;
        type CreateCbvFn = extern "system" fn(This, *const [u32; 4], u64);
        type CreateSrvFn = extern "system" fn(This, This, *const [u32; 10], u64);
        type CreateSamplerFn = extern "system" fn(This, *const [u32; 13], u64);
        type CopySimpleFn = extern "system" fn(This, u32, u64, u64, u32);
        type HeapStartFn = extern "system" fn(This) -> u64;

        // SAFETY: dev is a valid victory-gpu D3D12.X device with documented table offsets.
        let (create_heap, inc_size, create_cbv, create_srv, create_sampler, copy_simple) = unsafe {
            (
                vtable_slot::<CreateHeapFn>(dev.cast(), 0x70),
                vtable_slot::<IncSizeFn>(dev.cast(), 0x78),
                vtable_slot::<CreateCbvFn>(dev.cast(), 0x88),
                vtable_slot::<CreateSrvFn>(dev.cast(), 0x90),
                vtable_slot::<CreateSamplerFn>(dev.cast(), 0xb0),
                vtable_slot::<CopySimpleFn>(dev.cast(), 0xc0),
            )
        };

        let view_step = u64::from(inc_size(dev, 0));
        let sampler_step = u64::from(inc_size(dev, 1));
        if view_step == 0 || sampler_step == 0 {
            bail!("unexpected zero descriptor increment size");
        }

        let make_heap = |kind: u32, count: u32, flags: u32| -> Result<(This, u64)> {
            let desc = PlacedHeapDesc {
                desc: HeapDesc {
                    kind,
                    count,
                    flags,
                    nodes: 1,
                },
                placement: Placement {
                    address: 0,
                    size: 0,
                },
            };
            let mut h: This = std::ptr::null();
            let hr = create_heap(dev, &desc, &HEAP_IID, &mut h);
            if hr < 0 || h.is_null() {
                bail!("CreateDescriptorHeap(kind={kind}, count={count}) failed: {hr:#x}");
            }
            // SAFETY: slot 0x48 is GetCPUDescriptorHandleForHeapStart.
            let start_fn = unsafe { vtable_slot::<HeapStartFn>(h.cast(), 0x48) };
            Ok((h, start_fn(h)))
        };

        let (src_views, src_start) = make_heap(0, view_slots as u32, 0)?;
        let (dst_views, dst_start) = make_heap(0, view_slots as u32, 1)?;
        let (samplers, samp_start) = make_heap(1, sampler_slots as u32, 1)?;

        let mut slots_written = 0usize;
        for i in 0..view_slots {
            let handle = src_start + (i as u64) * view_step;
            if i % 2 == 0 {
                let addr = 0x6_0000_0000u64 + (i as u64) * 256;
                let cbv = [addr as u32, (addr >> 32) as u32, 256, 0];
                create_cbv(dev, &cbv, handle);
            } else {
                // The Windows recorder inspects non-null resource objects.
                // Use the same null SRV path as the descriptor copy tests.
                create_srv(dev, std::ptr::null(), std::ptr::null(), handle);
            }
            slots_written += 1;
        }
        for i in 0..sampler_slots {
            let handle = samp_start + (i as u64) * sampler_step;
            let mut desc = [0u32; 13];
            desc[0] = i as u32 & 3;
            desc[5] = 0x4000_0000;
            create_sampler(dev, &desc, handle);
            slots_written += 1;
        }

        let copy_n = copy_count.min(view_slots);
        copy_simple(dev, copy_n as u32, dst_start, src_start, 0);

        let mut checksum = 0u64;
        for i in (0..copy_n).step_by(17) {
            // SAFETY: dst_start and src_start span `view_slots * view_step` bytes.
            let (d_words, s_words) = unsafe {
                (
                    *((dst_start + (i as u64) * view_step) as *const [u32; 4]),
                    *((src_start + (i as u64) * view_step) as *const [u32; 4]),
                )
            };
            if d_words != s_words {
                release_com(samplers);
                release_com(dst_views);
                release_com(src_views);
                release_com(dev);
                bail!("descriptor copy mismatch at slot {i}");
            }
            checksum = checksum.wrapping_add(u64::from(d_words[0]) ^ u64::from(d_words[1]));
        }

        release_com(samplers);
        release_com(dst_views);
        release_com(src_views);
        release_com(dev);

        Ok(DescriptorRunOutput {
            slots_written,
            slots_copied: copy_n,
            checksum,
        })
    }

    #[cfg(test)]
    #[test]
    fn windows_descriptor_fixture_uses_valid_console_descriptors() {
        let result = descriptor_heap_exercise(16, 8, 8).unwrap();
        assert_eq!(result.slots_written, 24);
        assert_eq!(result.slots_copied, 8);
    }

    pub fn sync_fence_and_queue(tasks: usize) -> Result<SyncRunOutput> {
        let dev = ensure_d3d12x_device()?;
        const FENCE_IID: Iid = [
            0xcf, 0x3d, 0x75, 0x0a, 0xd8, 0xc4, 0x91, 0x4b, 0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9,
            0x5a, 0x76,
        ];
        type CreateFenceFn = extern "system" fn(This, u64, u32, *const Iid, *mut This) -> HRESULT;
        type CompletedFn = extern "system" fn(This) -> u64;
        type SignalFn = extern "system" fn(This, u64) -> HRESULT;

        // SAFETY: dev is a valid victory-gpu device.
        let create_fence = unsafe { vtable_slot::<CreateFenceFn>(dev.cast(), 0x120) };
        let mut fence: This = std::ptr::null();
        let hr = create_fence(dev, 0, 0, &FENCE_IID, &mut fence);
        if hr < 0 || fence.is_null() {
            release_com(dev);
            bail!("CreateFence failed: {hr:#x}");
        }
        // SAFETY: fence vtable slots 0x40 (GetCompletedValue) and 0x50 (Signal).
        let (completed_fn, signal_fn) = unsafe {
            (
                vtable_slot::<CompletedFn>(fence.cast(), 0x40),
                vtable_slot::<SignalFn>(fence.cast(), 0x50),
            )
        };

        let query_api_addr = find_hle_export("xgameruntime.dll", "QueryApiImpl")
            .ok_or_else(|| anyhow::anyhow!("missing xgameruntime.dll!QueryApiImpl"))?;
        type QueryApiFn =
            extern "system" fn(*const Guid, *const Guid, *mut *const c_void) -> HRESULT;
        // SAFETY: HLE export address for QueryApiImpl.
        let query_api: QueryApiFn = unsafe { std::mem::transmute(query_api_addr) };
        const TASK_QUEUE_PROVIDER: Guid = Guid {
            data1: 0x073b_7dcb,
            data2: 0x1fcf,
            data3: 0x4030,
            data4: [0x94, 0xbe, 0xe3, 0xc9, 0xeb, 0x62, 0x34, 0x28],
        };
        let mut tq_obj: *const c_void = std::ptr::null();
        let hr = query_api(&TASK_QUEUE_PROVIDER, &TASK_QUEUE_PROVIDER, &mut tq_obj);
        if hr < 0 || tq_obj.is_null() {
            release_com(fence);
            release_com(dev);
            bail!("QueryApiImpl(XTaskQueue) failed: {hr:#x}");
        }

        type CreateQueueFn =
            extern "system" fn(*const c_void, u32, u32, *mut *const c_void) -> HRESULT;
        type DispatchFn = extern "system" fn(*const c_void, *const c_void, u32, u32) -> bool;
        type CloseQueueFn = extern "system" fn(*const c_void, *const c_void);
        type CallbackFn = extern "system" fn(*mut c_void, bool);
        type SubmitFn = extern "system" fn(
            *const c_void,
            *const c_void,
            u32,
            *mut c_void,
            Option<CallbackFn>,
        ) -> HRESULT;
        type TerminateFn = extern "system" fn(
            *const c_void,
            *const c_void,
            u8,
            *mut c_void,
            Option<extern "system" fn(*mut c_void)>,
        ) -> HRESULT;

        // SAFETY: xasync VTABLE slots 0x60, 0x80, 0x88, 0x90, 0xb0.
        let (q_create, q_dispatch, q_close, q_submit, q_terminate) = unsafe {
            (
                vtable_slot::<CreateQueueFn>(tq_obj, 0x60),
                vtable_slot::<DispatchFn>(tq_obj, 0x80),
                vtable_slot::<CloseQueueFn>(tq_obj, 0x88),
                vtable_slot::<SubmitFn>(tq_obj, 0x90),
                vtable_slot::<TerminateFn>(tq_obj, 0xb0),
            )
        };

        let mut queue: *const c_void = std::ptr::null();
        let hr = q_create(tq_obj, 1, 0, &mut queue);
        if hr < 0 || queue.is_null() {
            release_com(fence);
            release_com(dev);
            bail!("XTaskQueueCreate failed: {hr:#x}");
        }

        struct Ctx {
            done: AtomicUsize,
            checksum: AtomicU64,
            tq_obj: *const c_void,
            queue: *const c_void,
            submit: SubmitFn,
        }
        unsafe impl Send for Ctx {}
        unsafe impl Sync for Ctx {}

        extern "system" fn work_cb(ctx_ptr: *mut c_void, canceled: bool) {
            if canceled {
                return;
            }
            // SAFETY: valid pointer to `Ctx` alive for entire benchmark call.
            let ctx = unsafe { &*(ctx_ptr.cast::<Ctx>()) };
            let _ = (ctx.submit)(ctx.tq_obj, ctx.queue, 1, ctx_ptr, Some(done_cb));
        }
        extern "system" fn done_cb(ctx_ptr: *mut c_void, canceled: bool) {
            if canceled {
                return;
            }
            // SAFETY: valid pointer to `Ctx` alive for entire benchmark call.
            let ctx = unsafe { &*(ctx_ptr.cast::<Ctx>()) };
            let idx = ctx.done.fetch_add(1, Ordering::AcqRel);
            ctx.checksum
                .fetch_xor((idx as u64).wrapping_mul(0x9e37_79b9), Ordering::Relaxed);
        }

        let mut ctx = Ctx {
            done: AtomicUsize::new(0),
            checksum: AtomicU64::new(0),
            tq_obj,
            queue,
            submit: q_submit,
        };
        let ctx_ptr = (&raw mut ctx).cast::<c_void>();

        for _ in 0..tasks {
            let shr = q_submit(tq_obj, queue, 0, ctx_ptr, Some(work_cb));
            if shr < 0 {
                bail!("XTaskQueueSubmitCallback failed: {shr:#x}");
            }
        }

        let sync_start = Instant::now();
        let mut fence_signals = 0u64;
        while ctx.done.load(Ordering::Acquire) < tasks {
            if q_dispatch(tq_obj, queue, 1, 2) {
                fence_signals += 1;
                let _ = signal_fn(fence, fence_signals);
            }
        }
        let _ = signal_fn(fence, tasks as u64);
        let final_fence = completed_fn(fence);
        let sync_ms = sync_start.elapsed().as_secs_f64() * 1000.0;

        let _ = q_terminate(tq_obj, queue, 1, std::ptr::null_mut(), None);
        q_close(tq_obj, queue);
        release_com(fence);
        release_com(dev);

        if final_fence < tasks as u64 {
            bail!("fence completed value mismatch: got {final_fence}, expected >= {tasks}");
        }

        Ok(SyncRunOutput {
            tasks_completed: ctx.done.load(Ordering::Acquire),
            fence_signals,
            sync_ms,
        })
    }
}

impl BenchmarkAdapter for XmemAdapter {
    fn info(&self) -> AdapterInfo {
        let mut caps = vec![
            "victory-shader::emit::translate".to_owned(),
            "victory-shader::structure::structure".to_owned(),
            "victory-shader::resource::track".to_owned(),
            "victory-formats::texture::{for_gpu,offset,tile,detile}".to_owned(),
            "victory-pipeline::Cache".to_owned(),
        ];
        if cfg!(has_pub_bvh) {
            caps.push("victory-shader::bvh::{intersect,triangle}".to_owned());
        }
        if cfg!(windows) {
            caps.push("victory-gpu::device::{descriptor,fence}".to_owned());
            caps.push("victory-hle::xgameruntime::xasync".to_owned());
        }
        AdapterInfo {
            name: "xmem".to_owned(),
            fork: "VIctory-xmem".to_owned(),
            protocol_version: PROTOCOL_VERSION,
            capabilities: caps,
        }
    }

    fn translate_shader(&self, container: &[u8]) -> Result<ShaderTranslationOutput> {
        let host = emit::translate(container).context("victory_shader::emit::translate")?;
        let digest = *blake3::hash(&host.dxil).as_bytes();
        Ok(ShaderTranslationOutput {
            dxil_len: host.dxil.len(),
            digest,
            user_data_dwords: host.user_data_dwords(),
        })
    }

    fn translate_shader_dxil(&self, container: &[u8]) -> Result<Vec<u8>> {
        let host = emit::translate(container).context("victory_shader::emit::translate")?;
        Ok(host.dxil)
    }

    fn structurise_program(&self, isa_bytes: &[u8], wave64: bool, vgprs: u16) -> Result<u64> {
        let prog = native::NativeProgram {
            stage: native::HwStage::Cs,
            wave64,
            vgprs,
            layout: Vec::new(),
            used: Vec::new(),
            io: native::StageIo::Cs(native::ComputeIo {
                rsrc2: 0,
                threads: [if wave64 { 64 } else { 32 }, 1, 1],
            }),
            code: isa_bytes.to_vec(),
        };
        let program = spill::build(&prog).context("spill::build")?;
        let structured = structure::structure(&program).context("structure::structure")?;
        Ok(structured.guards.len() as u64)
    }

    fn track_shader_descriptors(&self, container: &[u8]) -> Result<u64> {
        let parsed = dxbc::Container::parse(container).context("dxbc::Container::parse")?;
        let part = parsed
            .part(dxbc::FourCC(*b"ACCC"))
            .ok_or_else(|| anyhow::anyhow!("missing ACCC part"))?;
        let prog = native::fspx_program(part.data).context("native::fspx_program")?;
        let ir = spill::build(&prog).context("spill::build")?;
        let st = structure::structure(&ir).context("structure::structure")?;
        let tracked =
            resource::track(&ir, &prog.layout, prog.stage, Some(&st)).context("resource::track")?;
        let desc_count = tracked.descriptors.len() as u64;
        let wf_count = tracked.waterfall.reads.len() as u64;
        let scalar_count = tracked.scalar.len() as u64;
        Ok((desc_count << 32) ^ (wf_count << 16) ^ scalar_count)
    }

    fn generate_node_probe(&self) -> Result<(usize, [u8; 32])> {
        let probe = emit::node_probe();
        let writer = emit::node_probe_writer();
        let mut hasher = blake3::Hasher::new();
        hasher.update(&probe);
        hasher.update(&writer);
        Ok((probe.len() + writer.len(), *hasher.finalize().as_bytes()))
    }

    fn pipeline_cache_roundtrip(&self, cache_dir: &Path, blobs: &[&[u8]]) -> Result<u64> {
        let cache =
            Cache::open(cache_dir.to_path_buf()).context("opening victory_pipeline::Cache")?;
        let conv = IdentityAssetConverter;
        let mut checksum = 0u64;
        for blob in blobs {
            let p = cache.get_or_convert(&conv, blob)?;
            let meta = std::fs::metadata(&p)?;
            checksum = checksum.wrapping_add(meta.len());
        }
        Ok(checksum)
    }

    fn texture_layout_batch(&self, jobs: &[TextureJob]) -> Result<TextureLayoutOutput> {
        let mut total_size = 0u64;
        let mut checksum = 0u64;
        for (i, job) in jobs.iter().enumerate() {
            let tex = Texture::for_gpu(&job.desc, job.pipes, job.pipe_bank_xor)
                .map_err(|e| anyhow::anyhow!("texture layout error: {e:?}"))?;
            let layout = &tex.planes[0].layout;
            let off = layout
                .offset(0, (i as u32) & 15, ((i >> 4) as u32) & 15, 0)
                .map_err(|e| anyhow::anyhow!("texture offset error: {e:?}"))?;
            total_size = total_size.wrapping_add(tex.size);
            checksum = checksum.wrapping_add(tex.size ^ off);
        }
        Ok(TextureLayoutOutput {
            size_bytes: total_size,
            checksum,
        })
    }

    fn texture_tile_detile_batch(
        &self,
        jobs: &[TextureJob],
        payloads: &[Vec<u8>],
    ) -> Result<TextureDetileOutput> {
        let mut bytes_processed = 0u64;
        let mut checksum = 0u64;
        let mut exact_roundtrip = true;

        let mut order: Vec<usize> = (0..jobs.len()).collect();
        order.sort_by_key(|&idx| (jobs[idx].priority, idx));

        let mut tiled_scratch = Vec::new();
        let mut detiled_scratch = Vec::new();
        for idx in order {
            let job = &jobs[idx];
            let src = &payloads[idx];
            let tex = Texture::for_gpu(&job.desc, job.pipes, job.pipe_bank_xor)
                .map_err(|e| anyhow::anyhow!("texture layout: {e:?}"))?;
            let layout: &Layout = &tex.planes[0].layout;
            let needed_tiled = layout.size as usize;
            if tiled_scratch.len() < needed_tiled {
                tiled_scratch.resize(needed_tiled, 0);
            }
            if detiled_scratch.len() < src.len() {
                detiled_scratch.resize(src.len(), 0);
            }
            let mip0 = &layout.mips[0];
            let row_pitch = (mip0.width as usize) * (layout.desc.element_bytes as usize);
            let depth_pitch = row_pitch * (mip0.height as usize);
            let tiled = &mut tiled_scratch[..needed_tiled];
            let detiled = &mut detiled_scratch[..src.len()];

            layout
                .tile(tiled, 0, 0, src, row_pitch, depth_pitch)
                .map_err(|e| anyhow::anyhow!("tile failed: {e:?}"))?;
            layout
                .detile(tiled, 0, 0, detiled, row_pitch, depth_pitch)
                .map_err(|e| anyhow::anyhow!("detile failed: {e:?}"))?;

            if detiled != src.as_slice() {
                exact_roundtrip = false;
            }
            bytes_processed += (src.len() as u64) * 2;
            let sample = u64::from_le_bytes(detiled[..8].try_into().unwrap_or([0; 8]));
            checksum = checksum.wrapping_add(sample ^ (tiled.len() as u64));
        }

        Ok(TextureDetileOutput {
            bytes_processed,
            checksum,
            exact_roundtrip,
        })
    }

    fn descriptor_heap_exercise(
        &self,
        view_slots: usize,
        sampler_slots: usize,
        copy_count: usize,
    ) -> AdapterOutcome<Result<DescriptorRunOutput>> {
        #[cfg(windows)]
        {
            AdapterOutcome::Ok(win_runtime::descriptor_heap_exercise(
                view_slots,
                sampler_slots,
                copy_count,
            ))
        }
        #[cfg(not(windows))]
        {
            let _ = (view_slots, sampler_slots, copy_count);
            AdapterOutcome::Unsupported(
                "requires Windows or x86_64-pc-windows-msvc Wine target (victory-gpu is Windows-target)".to_owned(),
            )
        }
    }

    fn sync_fence_and_queue(
        &self,
        tasks: usize,
        _queue_workers: usize,
    ) -> AdapterOutcome<Result<SyncRunOutput>> {
        #[cfg(windows)]
        {
            AdapterOutcome::Ok(win_runtime::sync_fence_and_queue(tasks))
        }
        #[cfg(not(windows))]
        {
            let _ = tasks;
            AdapterOutcome::Unsupported(
                "requires Windows or x86_64-pc-windows-msvc Wine target (victory-hle/victory-gpu are Windows-target)".to_owned(),
            )
        }
    }

    #[cfg(has_pub_bvh)]
    fn bvh_intersect_node(
        &self,
        node_words: &[u32; 28],
        kind: u32,
        origin: [f32; 3],
        direction: [f32; 3],
        extent: f32,
        sort: bool,
    ) -> AdapterOutcome<[u32; 4]> {
        let ray = victory_shader::bvh::Ray::new(origin, direction, extent);
        AdapterOutcome::Ok(victory_shader::bvh::intersect(node_words, kind, &ray, sort))
    }

    #[cfg(not(has_pub_bvh))]
    fn bvh_intersect_node(
        &self,
        _node_words: &[u32; 28],
        _kind: u32,
        _origin: [f32; 3],
        _direction: [f32; 3],
        _extent: f32,
        _sort: bool,
    ) -> AdapterOutcome<[u32; 4]> {
        AdapterOutcome::Unsupported(
            "victory-shader::bvh is crate-private in this fork/commit".to_owned(),
        )
    }

    #[cfg(has_pub_bvh)]
    fn bvh_intersect_triangle(
        &self,
        verts: &[[f32; 3]; 3],
        origin: [f32; 3],
        direction: [f32; 3],
        extent: f32,
    ) -> AdapterOutcome<[f32; 4]> {
        let ray = victory_shader::bvh::Ray::new(origin, direction, extent);
        AdapterOutcome::Ok(victory_shader::bvh::triangle(verts, 1, 2, &ray))
    }

    #[cfg(not(has_pub_bvh))]
    fn bvh_intersect_triangle(
        &self,
        _verts: &[[f32; 3]; 3],
        _origin: [f32; 3],
        _direction: [f32; 3],
        _extent: f32,
    ) -> AdapterOutcome<[f32; 4]> {
        AdapterOutcome::Unsupported(
            "victory-shader::bvh is crate-private in this fork/commit".to_owned(),
        )
    }

    fn run_gpu_node_probe(
        &self,
        repo_root: &Path,
        gpu: &GpuCapability,
    ) -> AdapterOutcome<Result<(f64, String)>> {
        gpu_bridge::run_node_probe(repo_root, gpu)
    }

    fn run_gpu_rtbench(
        &self,
        repo_root: &Path,
        gpu: &GpuCapability,
    ) -> AdapterOutcome<Result<gpu_bridge::RtbenchRun>> {
        gpu_bridge::run_rtbench(repo_root, gpu)
    }
}
