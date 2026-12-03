use std::path::Path;

use crate::env::GpuCapability;
use crate::fixtures::TextureJob;
use crate::gpu_bridge::RtbenchRun;
use crate::protocol::AdapterInfo;

#[derive(Debug, Clone)]
pub enum AdapterOutcome<T> {
    Ok(T),
    Unsupported(String),
}

#[derive(Debug, Clone)]
pub struct ShaderTranslationOutput {
    pub dxil_len: usize,
    pub digest: [u8; 32],
    pub user_data_dwords: u32,
}

#[derive(Debug, Clone)]
pub struct TextureLayoutOutput {
    pub size_bytes: u64,
    pub checksum: u64,
}

#[derive(Debug, Clone)]
pub struct TextureDetileOutput {
    pub bytes_processed: u64,
    pub checksum: u64,
    pub exact_roundtrip: bool,
}

#[derive(Debug, Clone)]
pub struct DescriptorRunOutput {
    pub slots_written: usize,
    pub slots_copied: usize,
    pub checksum: u64,
}

#[derive(Debug, Clone)]
pub struct SyncRunOutput {
    pub tasks_completed: usize,
    pub fence_signals: u64,
    pub sync_ms: f64,
}

#[derive(Debug, Clone)]
pub struct RayHit {
    pub hit: bool,
    pub distance: f32,
    pub prim_id: u32,
    pub candidates_tested: u32,
}

/// Fork-portable adapter trait connecting synthetic benchmark workloads to
/// actual production implementations in a VIctory fork.
///
/// Implement this trait for another fork (e.g., ReVIctory, MiniVI, Mandy,
/// Foxhound) under `src/adapters/<fork>.rs` without altering orchestration,
/// fixtures, metrics, or reporting.
pub trait BenchmarkAdapter: Send + Sync {
    fn info(&self) -> AdapterInfo;

    fn translate_shader(&self, container: &[u8]) -> anyhow::Result<ShaderTranslationOutput>;

    /// Un-timed inspection helper returning raw translated DXIL bytes for
    /// structural/instruction verification outside benchmark timing loops.
    fn translate_shader_dxil(&self, container: &[u8]) -> anyhow::Result<Vec<u8>> {
        let _ = self.translate_shader(container)?;
        anyhow::bail!("adapter does not expose raw DXIL bytes for inspection")
    }

    fn structurise_program(
        &self,
        isa_bytes: &[u8],
        wave64: bool,
        vgprs: u16,
    ) -> anyhow::Result<u64>;

    fn track_shader_descriptors(&self, container: &[u8]) -> anyhow::Result<u64>;

    fn generate_node_probe(&self) -> anyhow::Result<(usize, [u8; 32])>;

    fn pipeline_cache_roundtrip(&self, cache_dir: &Path, blobs: &[&[u8]]) -> anyhow::Result<u64>;

    fn texture_layout_batch(&self, jobs: &[TextureJob]) -> anyhow::Result<TextureLayoutOutput>;

    fn texture_tile_detile_batch(
        &self,
        jobs: &[TextureJob],
        payloads: &[Vec<u8>],
    ) -> anyhow::Result<TextureDetileOutput>;

    fn descriptor_heap_exercise(
        &self,
        view_slots: usize,
        sampler_slots: usize,
        copy_count: usize,
    ) -> AdapterOutcome<anyhow::Result<DescriptorRunOutput>>;

    fn sync_fence_and_queue(
        &self,
        tasks: usize,
        queue_workers: usize,
    ) -> AdapterOutcome<anyhow::Result<SyncRunOutput>>;

    fn bvh_intersect_node(
        &self,
        node_words: &[u32; 28],
        kind: u32,
        origin: [f32; 3],
        direction: [f32; 3],
        extent: f32,
        sort: bool,
    ) -> AdapterOutcome<[u32; 4]>;

    fn bvh_intersect_triangle(
        &self,
        verts: &[[f32; 3]; 3],
        origin: [f32; 3],
        direction: [f32; 3],
        extent: f32,
    ) -> AdapterOutcome<[f32; 4]>;

    fn run_gpu_node_probe(
        &self,
        repo_root: &Path,
        gpu: &GpuCapability,
    ) -> AdapterOutcome<anyhow::Result<(f64, String)>>;

    fn run_gpu_rtbench(
        &self,
        repo_root: &Path,
        gpu: &GpuCapability,
    ) -> AdapterOutcome<anyhow::Result<RtbenchRun>>;
}
