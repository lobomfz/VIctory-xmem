//! Private-snapshot Vulkan compute backend. No sharing of D3D12 objects.
//! An unsuccessful operation leaves its caller's output unchanged.
#![cfg(feature = "backend")]
use ash::{Entry, Instance, Device, vk};
use std::sync::{Mutex, OnceLock};
use victory_formats::texture::{Dimension, Layout, Swizzle};

const MAX_BYTES: usize = 16 << 20;
const MAX_RUNS: usize = 64 * 1024;
type Result<T> = std::result::Result<T, vk::Result>;

fn software_test_allowed() -> bool {
    #[cfg(test)]
    { return std::env::var("VICTORY_VK_TEST_SOFTWARE").as_deref() == Ok("1"); }
    #[cfg(not(test))]
    { false }
}

fn eligible_adapter(props: &vk::PhysicalDeviceProperties, software_test: bool) -> bool {
    let kind = props.device_type;
    let physical_amd = props.vendor_id == 0x1002 &&
        matches!(kind, vk::PhysicalDeviceType::DISCRETE_GPU | vk::PhysicalDeviceType::INTEGRATED_GPU);
    (physical_amd || (software_test && kind == vk::PhysicalDeviceType::CPU)) &&
        props.api_version >= vk::API_VERSION_1_1 &&
        props.limits.max_storage_buffer_range >= MAX_BYTES as u32 &&
        props.limits.max_compute_work_group_invocations >= 64 &&
        props.limits.max_compute_work_group_size[0] >= 64 &&
        props.limits.max_compute_work_group_count[0] >= MAX_RUNS.div_ceil(64) as u32
}

struct Context {
    _entry: Entry,
    instance: Instance,
    device: Option<Device>,
    memory: vk::PhysicalDeviceMemoryProperties,
    queue: vk::Queue,
    family: u32,
    pool: vk::CommandPool,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}
impl Drop for Context {
    fn drop(&mut self) {
        unsafe {
            if let Some(d) = &self.device {
                let _ = d.device_wait_idle();
                d.destroy_pipeline(self.pipeline, None);
                d.destroy_pipeline_layout(self.layout, None);
                d.destroy_descriptor_set_layout(self.set_layout, None);
                d.destroy_command_pool(self.pool, None);
                d.destroy_device(None);
            }
            self.instance.destroy_instance(None);
        }
    }
}
impl Context {
    fn new() -> Result<Self> {
        unsafe {
            let entry = Entry::load().map_err(|_| vk::Result::ERROR_INITIALIZATION_FAILED)?;
            let info = vk::ApplicationInfo::default().application_name(c"VIctory private compute")
                .api_version(vk::API_VERSION_1_1);
            let instance = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&info), None)?;
            let mut s = Self { _entry: entry, instance, device: None, memory: Default::default(),
                queue: vk::Queue::null(), family: 0, pool: vk::CommandPool::null(),
                set_layout: vk::DescriptorSetLayout::null(), layout: vk::PipelineLayout::null(), pipeline: vk::Pipeline::null() };
            // Require explicit device selection when several compute adapters exist.
            let candidates: Vec<_> = s.instance.enumerate_physical_devices()?.into_iter().filter_map(|p| {
                let props = s.instance.get_physical_device_properties(p);
                let family = s.instance.get_physical_device_queue_family_properties(p).iter().position(|q|
                    q.queue_count > 0 && q.queue_flags.contains(vk::QueueFlags::COMPUTE))?;
                if !eligible_adapter(&props, software_test_allowed()) { return None; }
                Some((p, family as u32))
            }).collect();
            let index = match std::env::var("VICTORY_VK_DEVICE") {
                Ok(v) => v.parse::<usize>().map_err(|_| vk::Result::ERROR_INITIALIZATION_FAILED)?,
                Err(_) if candidates.len() == 1 => 0,
                _ => return Err(vk::Result::ERROR_INITIALIZATION_FAILED),
            };
            let &(physical, family) = candidates.get(index).ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
            let props = s.instance.get_physical_device_properties(physical);
            let name = std::ffi::CStr::from_ptr(props.device_name.as_ptr());
            eprintln!("VICTORY_VK_DEVICE {:?} vendor={:#x} device={:#x} type={:?}", name, props.vendor_id, props.device_id, props.device_type);
            s.family = family;
            s.memory = s.instance.get_physical_device_memory_properties(physical);
            let priority = [1.0];
            let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&priority)];
            s.device = Some(s.instance.create_device(physical, &vk::DeviceCreateInfo::default().queue_create_infos(&queues), None)?);
            let d = s.device.as_ref().unwrap();
            s.queue = d.get_device_queue(family,0);
            s.pool = d.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(family)
                .flags(vk::CommandPoolCreateFlags::TRANSIENT),None)?;
            let bindings = [0,1,2].map(|i| vk::DescriptorSetLayoutBinding::default().binding(i)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER).descriptor_count(1).stage_flags(vk::ShaderStageFlags::COMPUTE));
            s.set_layout = d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),None)?;
            let layouts = [s.set_layout];
            let push = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).size(4)];
            s.layout = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts).push_constant_ranges(&push),None)?;
            let words = ash::util::read_spv(&mut std::io::Cursor::new(include_bytes!(concat!(env!("OUT_DIR"),"/detile.spv"))))
                .map_err(|_|vk::Result::ERROR_INVALID_SHADER_NV)?;
            let shader = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words),None)?;
            let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(shader).name(c"main");
            let result = d.create_compute_pipelines(vk::PipelineCache::null(), &[vk::ComputePipelineCreateInfo::default().stage(stage).layout(s.layout)], None);
            d.destroy_shader_module(shader,None);
            s.pipeline = match result { Ok(p)=>p[0], Err((p,e))=>{ for p in p {d.destroy_pipeline(p,None);} return Err(e); } };
            Ok(s)
        }
    }
    fn run(&self, source: &[u8], plan: &[[u32;3]], bytes: usize, linear: &mut [u8], row: usize, pitch: usize) -> Result<()> {
        let d = self.device.as_ref().unwrap();
        unsafe {
            let src = Buffer::new(d,&self.memory,source.len())?;
            let dst = Buffer::new(d,&self.memory,bytes)?;
            let runs = Buffer::new(d,&self.memory,std::mem::size_of_val(plan))?;
            std::ptr::copy_nonoverlapping(source.as_ptr(),src.ptr,source.len());
            std::ptr::copy_nonoverlapping(plan.as_ptr().cast::<u8>(),runs.ptr,std::mem::size_of_val(plan));
            let mut submission = Submission { d, pool:self.pool, cmd:vk::CommandBuffer::null(), descriptors:vk::DescriptorPool::null(), fence:vk::Fence::null(), sent:false };
            let sizes = [vk::DescriptorPoolSize::default().ty(vk::DescriptorType::STORAGE_BUFFER).descriptor_count(3)];
            submission.descriptors = d.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&sizes),None)?;
            let layouts=[self.set_layout];
            let set = d.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(submission.descriptors).set_layouts(&layouts))?[0];
            let infos = [&src,&dst,&runs].map(|b| [vk::DescriptorBufferInfo::default().buffer(b.buffer).range(b.bytes as u64)]);
            let writes = [0usize,1,2].map(|i|vk::WriteDescriptorSet::default().dst_set(set).dst_binding(i as u32)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&infos[i]));
            d.update_descriptor_sets(&writes,&[]);
            submission.cmd = d.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(self.pool)
                .level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1))?[0];
            let cmd=submission.cmd;
            d.begin_command_buffer(cmd,&vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
            d.cmd_bind_pipeline(cmd,vk::PipelineBindPoint::COMPUTE,self.pipeline);
            d.cmd_bind_descriptor_sets(cmd,vk::PipelineBindPoint::COMPUTE,self.layout,0,&[set],&[]);
            d.cmd_push_constants(cmd,self.layout,vk::ShaderStageFlags::COMPUTE,0,&(plan.len() as u32).to_ne_bytes());
            d.cmd_dispatch(cmd,(plan.len() as u32).div_ceil(64),1,1);
            let barrier=[vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::SHADER_WRITE).dst_access_mask(vk::AccessFlags::HOST_READ)];
            d.cmd_pipeline_barrier(cmd,vk::PipelineStageFlags::COMPUTE_SHADER,vk::PipelineStageFlags::HOST,vk::DependencyFlags::empty(),&barrier,&[],&[]);
            d.end_command_buffer(cmd)?;
            submission.fence=d.create_fence(&vk::FenceCreateInfo::default(),None)?;
            let cmds=[cmd];
            d.queue_submit(self.queue,&[vk::SubmitInfo::default().command_buffers(&cmds)],submission.fence)?;
            submission.sent=true;
            d.wait_for_fences(&[submission.fence],true,u64::MAX)?;
            submission.sent=false;
            // publish only after successful completion, without a second output allocation
            for (y,r) in std::slice::from_raw_parts(dst.ptr,bytes).chunks_exact(row).enumerate() {
                linear[y*pitch..y*pitch+row].copy_from_slice(r);
            }
            Ok(())
        }
    }
}
struct Buffer<'a> {
    d: &'a Device, buffer:vk::Buffer, memory:vk::DeviceMemory, ptr:*mut u8, bytes:usize
}
impl Drop for Buffer<'_> {
    fn drop(&mut self) {
        unsafe {
            if !self.ptr.is_null() {self.d.unmap_memory(self.memory);}
            self.d.destroy_buffer(self.buffer,None);
            self.d.free_memory(self.memory,None);
        }
    }
}
impl<'a> Buffer<'a> {
    fn new(d:&'a Device, props:&vk::PhysicalDeviceMemoryProperties, bytes:usize)->Result<Self> {
        unsafe {
            let mut b=Self{d,buffer:vk::Buffer::null(),memory:vk::DeviceMemory::null(),ptr:std::ptr::null_mut(),bytes};
            b.buffer=d.create_buffer(&vk::BufferCreateInfo::default().size(bytes as u64)
                .usage(vk::BufferUsageFlags::STORAGE_BUFFER).sharing_mode(vk::SharingMode::EXCLUSIVE),None)?;
            let req=d.get_buffer_memory_requirements(b.buffer);
            let flags=vk::MemoryPropertyFlags::HOST_VISIBLE|vk::MemoryPropertyFlags::HOST_COHERENT;
            let index=(0..props.memory_type_count).find(|&i|req.memory_type_bits&(1<<i)!=0 &&
                props.memory_types[i as usize].property_flags.contains(flags)).ok_or(vk::Result::ERROR_FEATURE_NOT_PRESENT)?;
            b.memory=d.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(index),None)?;
            d.bind_buffer_memory(b.buffer,b.memory,0)?;
            b.ptr=d.map_memory(b.memory,0,bytes as u64,vk::MemoryMapFlags::empty())?.cast();
            Ok(b)
        }
    }
}
struct Submission<'a>{d:&'a Device,pool:vk::CommandPool,cmd:vk::CommandBuffer,descriptors:vk::DescriptorPool,fence:vk::Fence,sent:bool}
impl Drop for Submission<'_>{
    fn drop(&mut self){
        unsafe{
            if self.sent {let _=self.d.device_wait_idle();}
            self.d.destroy_fence(self.fence,None);
            if self.cmd!=vk::CommandBuffer::null(){self.d.free_command_buffers(self.pool,&[self.cmd]);}
            self.d.destroy_descriptor_pool(self.descriptors,None);
        }
    }
}

fn shape(layout:&Layout,mip:u32,slice:u32,tiled_len:usize,linear_len:usize,pitch:usize)->Option<(usize,usize)> {
    let d=&layout.desc;
    let m=layout.mips.get(mip as usize)?;
    if d.dimension!=Dimension::Tex2d || d.samples!=1 || d.swizzle==Swizzle::LINEAR || d.swizzle.xor()
        || d.element_bytes<4 || d.element_bytes%4!=0 || tiled_len>MAX_BYTES || tiled_len%4!=0 || tiled_len<layout.bytes_from(mip) as usize {
        return None;
    }
    if m.tail.is_some() || m.depth!=1 || slice>=layout.slices {return None;}
    let row=(m.width as usize).checked_mul(d.element_bytes as usize)?;
    let bytes=row.checked_mul(m.height as usize)?;
    if bytes==0 || bytes>MAX_BYTES || pitch<row || (m.height as usize-1).checked_mul(pitch)?.checked_add(row)?>linear_len {return None;}
    Some((row,bytes))
}

fn plan(layout:&Layout,mip:u32,slice:u32,tiled_len:usize,row:usize)->Option<Vec<[u32;3]>> {
    let d=&layout.desc;
    let m=layout.mips.get(mip as usize)?;
    let mut runs=Vec::<[u32;3]>::new();
    for y in 0..m.height {
        for x in 0..m.width {
            let s=usize::try_from(layout.offset(mip,x,y,slice).ok()?).ok()?;
            let n=d.element_bytes as usize;
            if s%4!=0 || s.checked_add(n)?>tiled_len {return None;}
            let out=(y as usize*row+x as usize*n)/4;
            if let Some(last)=runs.last_mut() && last[0]+last[2]==(s/4) as u32 && last[1]+last[2]==out as u32 {
                last[2]+= (n/4) as u32;
            }else{
                if runs.len()>=MAX_RUNS {return None;}
                runs.push([(s/4) as u32,out as u32,(n/4) as u32]);
            }
        }
    }
    Some(runs)
}
/// Production staging conversion. Only publish a complete private result;
/// the D3D12 caller owns the final image and all unsupported work.
pub fn detile(layout:&Layout,tiled:&[u8],mip:u32,slice:u32,linear:&mut[u8],pitch:usize)->bool{
    static ON:OnceLock<bool>=OnceLock::new();
    if !*ON.get_or_init(||std::env::var("VICTORY_VK_COMPUTE").as_deref()==Ok("1")){return false;}
    let Some((row,bytes))=shape(layout,mip,slice,tiled.len(),linear.len(),pitch) else{return false;};
    static CTX:OnceLock<Option<Mutex<Context>>>=OnceLock::new();
    let Some(ctx)=CTX.get_or_init(||Context::new().ok().map(Mutex::new)) else{return false;};
    let Some(runs)=plan(layout,mip,slice,tiled.len(),row) else{return false;};
    ctx.lock().unwrap_or_else(|e|e.into_inner()).run(tiled,&runs,bytes,linear,row,pitch).is_ok()
}

#[cfg(test)]
mod tests{
    use super::*;
    use victory_formats::texture::Desc;
    #[test]
    fn adapter_policy_rejects_non_amd_and_software() {
        let mut p = vk::PhysicalDeviceProperties::default();
        p.api_version = vk::API_VERSION_1_1;
        p.limits.max_storage_buffer_range = MAX_BYTES as u32;
        p.limits.max_compute_work_group_invocations = 64;
        p.limits.max_compute_work_group_size[0] = 64;
        p.limits.max_compute_work_group_count[0] = MAX_RUNS.div_ceil(64) as u32;
        p.device_type = vk::PhysicalDeviceType::CPU;
        assert!(!eligible_adapter(&p, false));
        assert!(eligible_adapter(&p, true));
        p.device_type = vk::PhysicalDeviceType::DISCRETE_GPU;
        p.vendor_id = 0x10de;
        assert!(!eligible_adapter(&p, true));
        p.vendor_id = 0x1002;
        assert!(eligible_adapter(&p, false));
        p.limits.max_compute_work_group_invocations = 32;
        assert!(!eligible_adapter(&p, false));
    }

    #[test]
    #[ignore = "isolated software-only ICD, override disabled"]
    fn software_adapter_falls_back_unchanged() {
        assert!(!software_test_allowed());
        let layout = Layout::new(&Desc{dimension:Dimension::Tex2d,width:128,height:128,depth:1,mips:1,element_bytes:4,block:1,samples:1,swizzle:Swizzle(5)}).unwrap();
        let tiled = vec![7; layout.size as usize];
        let mut output = vec![0xA5; 65536];
        for _ in 0..2 {
            assert!(!detile(&layout,&tiled,0,0,&mut output,512));
            assert!(output.iter().all(|&x| x == 0xA5));
        }
    }

    #[test]
    fn actual_vulkan_detile_exact(){
        assert_eq!(std::env::var("VICTORY_VK_COMPUTE").as_deref(),Ok("1"));
        for (width,height,element_bytes) in [(128,128,4),(257,129,8),(128,64,16)]{
            let layout=Layout::new(&Desc{dimension:Dimension::Tex2d,width,height,depth:1,mips:1,element_bytes,block:1,samples:1,swizzle:Swizzle(5)}).unwrap();
            let tiled:Vec<u8>=(0..layout.size).map(|i|(i.wrapping_mul(73)^ (i>>8)) as u8).collect();
            let pitch=(width as usize*element_bytes as usize).next_multiple_of(256);
            let mut expected=vec![0xA5;pitch*height as usize];
            let mut actual=expected.clone();
            layout.detile(&tiled,0,0,&mut expected,pitch,pitch*height as usize).unwrap();
            assert!(detile(&layout,&tiled,0,0,&mut actual,pitch),"actual Vulkan dispatch required");
            assert_eq!(actual,expected);
            println!("DIRECT_VK_DETILE_EXACT {width} {height} {element_bytes}");
        }
    }

    #[test]
    fn unsupported_shape_preserves_output(){
        let layout=Layout::new(&Desc{dimension:Dimension::Tex2d,width:128,height:128,depth:1,mips:1,element_bytes:4,block:1,samples:1,swizzle:Swizzle(5)}).unwrap();
        let tiled=vec![0u8;layout.size as usize];
        let mut output=vec![0xA5;65536];
        for (mip,slice,pitch) in [(1,0,512),(0,1,512),(0,0,256)] {
            assert!(!detile(&layout,&tiled,mip,slice,&mut output,pitch));
            assert!(output.iter().all(|&x|x==0xA5));
        }
    }

    #[test]
    #[ignore = "paired benchmark; run explicitly with Vulkan enabled"]
    fn paired_conversion_cost(){
        assert_eq!(std::env::var("VICTORY_VK_COMPUTE").as_deref(),Ok("1"));
        for (width,height,element_bytes) in [(128,128,4),(257,129,8),(128,64,16)]{
            let layout=Layout::new(&Desc{dimension:Dimension::Tex2d,width,height,depth:1,mips:1,element_bytes,block:1,samples:1,swizzle:Swizzle(5)}).unwrap();
            let tiled:Vec<u8>=(0..layout.size).map(|i|(i.wrapping_mul(73)^(i>>8)) as u8).collect();
            let pitch=(width as usize*element_bytes as usize).next_multiple_of(256);
            let mut expected=vec![0xA5;pitch*height as usize];
            layout.detile(&tiled,0,0,&mut expected,pitch,pitch*height as usize).unwrap();
            let mut actual=vec![0xA5;expected.len()];
            let start=std::time::Instant::now();
            assert!(detile(&layout,&tiled,0,0,&mut actual,pitch));
            println!("DIRECT_VK_WARMUP {width} {height} {element_bytes} {}",start.elapsed().as_nanos());
            assert_eq!(actual,expected);
            for block in 0..8 {
                let order=if block%2==0 {[false,true,true,false]} else {[true,false,false,true]};
                for (arm,vulkan) in order.into_iter().enumerate(){
                    actual.fill(0xA5);
                    let start=std::time::Instant::now();
                    if vulkan {
                        assert!(detile(&layout,&tiled,0,0,&mut actual,pitch));
                    } else {
                        layout.detile(&tiled,0,0,&mut actual,pitch,pitch*height as usize).unwrap();
                    }
                    let ns=start.elapsed().as_nanos();
                    assert_eq!(actual,expected);
                    println!("DIRECT_VK_PAIRED {width} {height} {element_bytes} {block} {arm} {vulkan} {ns}");
                }
            }
        }
    }
}
