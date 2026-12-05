//! Two presented planes as one image: the console's display puts the second
//! (the interface) over the first (the scene), each scaled to the screen.
//! Grand Theft Auto VI presents so on Series S.
//!
//! From the codec-d/cool_fox fork (641835a4, 581b0cb9).

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{PCSTR, s};

use crate::host::Host;

const SOURCE: &str = r#"
#define RS "DescriptorTable(SRV(t0, numDescriptors=2), visibility=SHADER_VISIBILITY_PIXEL), RootConstants(num32BitConstants=5, b0, visibility=SHADER_VISIBILITY_PIXEL), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP)"
Texture2D<float4> scene : register(t0);
Texture2D<float4> over : register(t1);
SamplerState smooth_ : register(s0);
// For `hdr`: each plane's color space (0 sRGB, 12 PQ BT.2020) and the
// brightness in nits an sRGB plane's white is shown at.
cbuffer Hdr : register(b0) {
    uint scene_space;
    uint over_space;
    float sdr_white_nits;
    // 1: the swap chain cannot show HDR10: the scene is tone mapped to sRGB
    // and the interface goes over it as in SDR.
    uint out_sdr;
    // 1: the interface plane is read through an _SRGB view, which decodes
    // it: its colour is linear already.
    uint over_linear;
};
struct V { float4 at : SV_Position; float2 uv : TEXCOORD0; };
[RootSignature(RS)]
V vs(uint id : SV_VertexID) {
    V v;
    v.uv = float2((id << 1) & 2, id & 2);
    v.at = float4(v.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return v;
}
[RootSignature(RS)]
float4 ps(V v) : SV_Target {
    float4 s = scene.SampleLevel(smooth_, v.uv, 0);
    float4 o = over.SampleLevel(smooth_, v.uv, 0);
    return float4(saturate(o.rgb + s.rgb * (1 - saturate(o.a))), 1);
}
// HDR10 (SMPTE ST 2084, PQ) to and from nits.
static const float PQ_M1 = 0.1593017578125;
static const float PQ_M2 = 78.84375;
static const float PQ_C1 = 0.8359375;
static const float PQ_C2 = 18.8515625;
static const float PQ_C3 = 18.6875;
float3 pq_nits(float3 v) {
    float3 p = pow(saturate(v), 1.0 / PQ_M2);
    return 10000.0 * pow(max(p - PQ_C1, 0) / (PQ_C2 - PQ_C3 * p), 1.0 / PQ_M1);
}
float3 nits_pq(float3 nits) {
    float3 y = pow(saturate(nits / 10000.0), PQ_M1);
    return pow((PQ_C1 + PQ_C2 * y) / (1 + PQ_C3 * y), PQ_M2);
}
float3 srgb_linear(float3 c) {
    return c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4);
}
float3 linear_srgb(float3 x) {
    return x <= 0.0031308 ? x * 12.92 : 1.055 * pow(x, 1.0 / 2.4) - 0.055;
}
// A plane's premultiplied colour in BT.2020 nits, premultiplied still.
// `decoded`: an sRGB plane read through an _SRGB view, linear already.
float3 nits_of(float4 c, uint space, uint decoded) {
    if (space == 12) {
        return pq_nits(c.rgb);
    }
    // sRGB, BT.709. The colour within the plane's coverage is decoded
    // straight, then multiplied again; what is above it (rgb over alpha,
    // as an additive glow of alpha 0 has) is added, decoded on its own.
    float a = saturate(c.a);
    float3 lin = max(c.rgb, 0);
    if (decoded == 0) {
        float3 straight = a > 0 ? min(lin, a) / a : 0;
        lin = srgb_linear(straight) * a + srgb_linear(saturate(lin - a));
    }
    lin *= sdr_white_nits;
    const float3x3 BT709_TO_BT2020 = {
        0.627404, 0.329283, 0.043313,
        0.069097, 0.919540, 0.011362,
        0.016391, 0.088013, 0.895595,
    };
    return mul(BT709_TO_BT2020, lin);
}
// BT.2020 nits as sRGB, an sRGB plane's white at 1: up to 0.8 as it is,
// then a shoulder that reaches 1 slowly.
float3 sdr_of(float3 nits) {
    const float3x3 BT2020_TO_BT709 = {
        1.660491, -0.587641, -0.072850,
        -0.124550, 1.132900, -0.008349,
        -0.018151, -0.100579, 1.118730,
    };
    float3 x = max(mul(BT2020_TO_BT709, nits) / sdr_white_nits, 0);
    float3 shoulder = 0.8 + 0.2 * (1 - exp(-(x - 0.8) / 0.2));
    return saturate(linear_srgb(x <= 0.8 ? x : shoulder));
}
// The second plane over the first in HDR10: each in nits by its own color
// space, blended there, the sum PQ encoded.
[RootSignature(RS)]
float4 hdr(V v) : SV_Target {
    float4 s = scene.SampleLevel(smooth_, v.uv, 0);
    float4 o = over.SampleLevel(smooth_, v.uv, 0);
    float a = saturate(o.a);
    float3 under = nits_of(float4(s.rgb, 1), scene_space, 0);
    float3 nits = nits_of(o, over_space, over_linear) + under * (1 - a);
    if (out_sdr != 0) {
        if (over_space == 12) {
            return float4(sdr_of(nits), 1);
        }
        // Only the scene is tone mapped; the interface goes over it as
        // `ps` puts it, so it looks as in plain SDR.
        float3 ui = over_linear != 0 ? linear_srgb(saturate(o.rgb)) : o.rgb;
        return float4(saturate(ui + sdr_of(under) * (1 - a)), 1);
    }
    return float4(nits_pq(nits), 1);
}
// The interface plane alone, scaled, its premultiplied alpha kept: for frame
// generation, which composes it over every frame itself.
[RootSignature(RS)]
float4 plane(V v) : SV_Target {
    return over.SampleLevel(smooth_, v.uv, 0);
}
"#;

/// How [`Composer::record_hdr`] shows two planes on an HDR10 swap chain:
/// each plane's color space (a `DXGI_COLOR_SPACE_TYPE`, 0 sRGB or 12 PQ
/// BT.2020) and the nits an sRGB plane's white is shown at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HdrPlanes {
    pub(crate) scene_space: u32,
    pub(crate) over_space: u32,
    pub(crate) sdr_white_nits: f32,
    /// The swap chain cannot show HDR10: the scene is tone mapped to sRGB
    /// and the interface goes over it as in SDR.
    pub(crate) out_sdr: bool,
}

/// The color space of HDR10 (PQ, BT.2020), as a title gives it a plane.
pub(crate) const PQ_SPACE: u32 = 12;

/// With HDR on, which of two presented planes is the scene and which goes
/// over it, from their color spaces (`spaces`, as the title gave them): the
/// one in HDR10 (PQ) is the scene and an sRGB one is the interface over it,
/// whichever order the title lists them in. When both are HDR10, the
/// first is the scene and the second goes over it, each decoded from PQ.
/// `None` when neither is HDR10: then the second is over the first, as in
/// SDR. `true` in the answer: the planes are swapped (the first plane is
/// drawn over the second).
pub(crate) fn hdr_order(spaces: [Option<u32>; 2]) -> Option<bool> {
    match spaces {
        [Some(PQ_SPACE), _] => Some(false),
        [_, Some(PQ_SPACE)] => Some(true),
        _ => None,
    }
}

/// Whether a view of `format` decodes sRGB as it is read.
fn decodes_srgb(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
    )
}

/// The nits the white of an sRGB plane is shown at in HDR
/// (`VICTORY_HDR_UI_NITS`, 203 by default, the reference white of
/// ITU-R BT.2408). A value that is not a number from 10 to 1000 is
/// warned about once and taken as 203.
pub(crate) fn sdr_white_nits() -> f32 {
    static NITS: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *NITS.get_or_init(|| {
        let Ok(v) = std::env::var("VICTORY_HDR_UI_NITS") else {
            return 203.0;
        };
        match v.trim().parse::<f32>() {
            Ok(n) if (10.0..=1000.0).contains(&n) => n,
            _ => {
                tracing::warn!(
                    value = v,
                    "VICTORY_HDR_UI_NITS is not a number of nits from 10 to 1000: 203 used"
                );
                203.0
            }
        }
    })
}

pub(crate) struct Composer {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    plane: ID3D12PipelineState,
    /// [`hdr`](Self::record_hdr): made only for a 10-bit target.
    hdr: Option<ID3D12PipelineState>,
    views: Vec<ID3D12DescriptorHeap>,
    step: u32,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Composer {}
// SAFETY: as above.
unsafe impl Sync for Composer {}

fn compile(entry: PCSTR, target: PCSTR) -> windows::core::Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; the out pointer is
    // ours.
    unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("compose"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            None,
        )?;
    }
    code.ok_or_else(windows::core::Error::empty)
}

impl Composer {
    pub(crate) fn new(host: &Host, format: DXGI_FORMAT) -> windows::core::Result<Self> {
        let (vs, ps, plane) = (
            compile(s!("vs"), s!("vs_5_1"))?,
            compile(s!("ps"), s!("ps_5_1"))?,
            compile(s!("plane"), s!("ps_5_1"))?,
        );
        // SAFETY: the blobs' own bytes, alive through the calls.
        unsafe {
            let bytes = |b: &ID3DBlob| {
                std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
            };
            let device = &host.device;
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes(&vs))?;
            let code = |b: &ID3DBlob| D3D12_SHADER_BYTECODE {
                pShaderBytecode: b.GetBufferPointer(),
                BytecodeLength: b.GetBufferSize(),
            };
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: code(&vs),
                PS: code(&ps),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            desc.RTVFormats[0] = format;
            desc.BlendState.RenderTarget[0].RenderTargetWriteMask =
                D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
            let pso = device.CreateGraphicsPipelineState(&desc)?;
            desc.PS = code(&plane);
            let plane = device.CreateGraphicsPipelineState(&desc)?;
            let hdr = if format == DXGI_FORMAT_R10G10B10A2_UNORM {
                let hdr = compile(s!("hdr"), s!("ps_5_1"))?;
                desc.PS = code(&hdr);
                Some(device.CreateGraphicsPipelineState(&desc)?)
            } else {
                None
            };
            Ok(Composer {
                root,
                pso,
                plane,
                hdr,
                views: Vec::new(),
                step: device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
            })
        }
    }

    /// Each presenter command-list slot owns its own pair of SRVs. The swap
    /// chain may have several outstanding presents; the slot is selected by
    /// the completion fence, and its descriptors are only overwritten on reuse.
    ///
    /// The planes go into `rect` (left, top, width, height) of `back`, a
    /// render target of `back_size`; outside it is black (the bars of
    /// [`crate::pillarbox`]).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(
        &mut self,
        host: &Host,
        slot: usize,
        list: &ID3D12GraphicsCommandList,
        planes: [(&ID3D12Resource, DXGI_FORMAT); 2],
        back: &ID3D12Resource,
        back_size: (u32, u32),
        rect: (u32, u32, u32, u32),
    ) -> windows::core::Result<()> {
        let pso = self.pso.clone();
        let black = [0.0, 0.0, 0.0, 1.0];
        self.draw(
            host,
            slot,
            list,
            &pso,
            planes,
            (back, back_size),
            rect,
            black,
            [0; 5],
        )
    }

    /// As [`record`](Self::record), for an HDR10 swap chain: the planes are
    /// blended in nits by their color spaces (`how`) and PQ encoded, or,
    /// with `how.out_sdr`, the scene tone mapped to sRGB. `planes`
    /// are the scene first, then what goes over it. Needs a composer made
    /// for `DXGI_FORMAT_R10G10B10A2_UNORM`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_hdr(
        &mut self,
        host: &Host,
        slot: usize,
        list: &ID3D12GraphicsCommandList,
        planes: [(&ID3D12Resource, DXGI_FORMAT); 2],
        how: HdrPlanes,
        back: &ID3D12Resource,
        back_size: (u32, u32),
        rect: (u32, u32, u32, u32),
    ) -> windows::core::Result<()> {
        let Some(pso) = self.hdr.clone() else {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_INVALIDARG,
                "the composer was not made for an HDR10 target",
            ));
        };
        let constants = [
            how.scene_space,
            how.over_space,
            how.sdr_white_nits.to_bits(),
            u32::from(how.out_sdr),
            u32::from(decodes_srgb(planes[1].1)),
        ];
        // PQ of 0 nits is 0: black around the frame.
        let black = [0.0, 0.0, 0.0, 1.0];
        self.draw(
            host,
            slot,
            list,
            &pso,
            planes,
            (back, back_size),
            rect,
            black,
            constants,
        )
    }

    /// `plane` (pixel-shader readable) scaled into `rect` of `target` (a
    /// render target of `size`), alpha and all, transparent around it. Uses
    /// `slot`'s views like [`record`](Self::record).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resample(
        &mut self,
        host: &Host,
        slot: usize,
        list: &ID3D12GraphicsCommandList,
        plane: (&ID3D12Resource, DXGI_FORMAT),
        target: &ID3D12Resource,
        size: (u32, u32),
        rect: (u32, u32, u32, u32),
    ) -> windows::core::Result<()> {
        let pso = self.plane.clone();
        let clear = [0.0; 4];
        self.draw(
            host,
            slot,
            list,
            &pso,
            [plane, plane],
            (target, size),
            rect,
            clear,
            [0; 5],
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        host: &Host,
        slot: usize,
        list: &ID3D12GraphicsCommandList,
        pso: &ID3D12PipelineState,
        planes: [(&ID3D12Resource, DXGI_FORMAT); 2],
        (back, (back_width, back_height)): (&ID3D12Resource, (u32, u32)),
        (left, top, width, height): (u32, u32, u32, u32),
        around: [f32; 4],
        constants: [u32; 5],
    ) -> windows::core::Result<()> {
        while self.views.len() <= slot {
            let heap = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 2,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })?
            };
            self.views.push(heap);
        }
        let views = &self.views[slot];
        // SAFETY: an open list; the views are made in slots no frame in flight
        // reads; live textures.
        unsafe {
            let (cpu, gpu) = (
                views.GetCPUDescriptorHandleForHeapStart(),
                views.GetGPUDescriptorHandleForHeapStart(),
            );
            for (i, plane) in planes.iter().enumerate() {
                let at = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu.ptr + (i * self.step as usize),
                };
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: plane.1,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            ..Default::default()
                        },
                    },
                };
                host.device
                    .CreateShaderResourceView(Some(plane.0), Some(&desc), at);
            }
            let rtv = host.rtv(Some(back), None);
            if (left, top, width, height) != (0, 0, back_width, back_height) {
                list.ClearRenderTargetView(rtv, &around, None);
            }
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.SetDescriptorHeaps(&[Some(views.clone())]);
            list.SetGraphicsRootSignature(&self.root);
            list.SetPipelineState(pso);
            list.SetGraphicsRootDescriptorTable(0, gpu);
            list.SetGraphicsRoot32BitConstants(1, 5, constants.as_ptr().cast(), 0);
            list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
            list.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: left as f32,
                TopLeftY: top as f32,
                Width: width as f32,
                Height: height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
            list.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                left: left as i32,
                top: top as i32,
                right: (left + width) as i32,
                bottom: (top + height) as i32,
            }]);
            list.DrawInstanced(3, 1, 0, 0);
        }
        Ok(())
    }
}

/// Select a legal float-sampled view of a display plane, preserving a typed
/// resource's format. Typeless resources use the corresponding display type.
pub(crate) fn view(d: &D3D12_RESOURCE_DESC) -> Option<DXGI_FORMAT> {
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.DepthOrArraySize != 1
        || d.SampleDesc.Count != 1
        || d.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
    {
        return None;
    }
    match d.Format.0 {
        9 => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        23 => Some(DXGI_FORMAT_R10G10B10A2_UNORM),
        27 => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        90 => Some(DXGI_FORMAT_B8G8R8A8_UNORM),
        10 | 11 | 13 | 24 | 26 | 28 | 29 | 31 | 67 | 87 | 91 => Some(d.Format),
        _ => None,
    }
}

#[cfg(test)]
mod order_tests {
    use super::*;

    #[test]
    fn the_hdr10_plane_is_the_scene_whichever_place_it_has() {
        // A title in HDR as seen: its interface first, in sRGB, then
        // the scene in HDR10.
        assert_eq!(hdr_order([Some(0), Some(PQ_SPACE)]), Some(true));
        assert_eq!(hdr_order([Some(PQ_SPACE), Some(0)]), Some(false));
        assert_eq!(hdr_order([Some(PQ_SPACE), None]), Some(false));
        // No HDR10 plane: the second over the first, as in SDR.
        assert_eq!(hdr_order([Some(0), Some(0)]), None);
        assert_eq!(hdr_order([None, None]), None);
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod tests {
    use super::*;

    /// Nits as HDR10 (PQ) signal, 0 to 1.
    fn pq(nits: f64) -> f64 {
        let (m1, m2) = (0.159_301_757_812_5, 78.843_75);
        let (c1, c2, c3) = (0.835_937_5, 18.851_562_5, 18.687_5);
        let y = (nits / 10000.0).powf(m1);
        ((c1 + c2 * y) / (1.0 + c3 * y)).powf(m2)
    }

    fn target(host: &Host, width: u64, format: DXGI_FORMAT) -> ID3D12Resource {
        let mut resource = None;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        // SAFETY: plain creation; the out pointer is ours.
        unsafe {
            host.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    None,
                    &mut resource,
                )
                .unwrap()
        };
        resource.unwrap()
    }

    /// An HDR10 scene of 100 nits grey and an sRGB interface over it of
    /// nothing, half white (premultiplied), white and an additive glow
    /// (alpha 0), blended in nits and read back as PQ; and the same with
    /// the scene tone mapped to sRGB. The interface is in an 8-bit format
    /// and in its _SRGB twin, whose view decodes it.
    #[test]
    fn blends_an_srgb_interface_over_an_hdr10_scene_in_nits() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping HDR display-plane readback: no D3D12 device");
            return;
        };
        let ten = DXGI_FORMAT_R10G10B10A2_UNORM;
        let white = 203.0;
        let grey = pq(100.0) as f32;
        let srgb = |x: f64| {
            if x <= 0.003_130_8 {
                x * 12.92
            } else {
                1.055 * x.powf(1.0 / 2.4) - 0.055
            }
        };
        let linear = |c: f64| {
            if c <= 0.040_45 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let mut compositor = Composer::new(host, ten).unwrap();
        for eight in [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB] {
            for out_sdr in [false, true] {
                let list = host.new_list().unwrap();
                let scene = target(host, 1, ten);
                let over = target(host, 4, eight);
                let output = target(host, 4, ten);
                let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
                let read = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
                let cmds = &list.list;
                // SAFETY: an open list of ours; live textures.
                let pixels: [u32; 4] = unsafe {
                    cmds.ClearRenderTargetView(
                        host.rtv(Some(&scene), None),
                        &[grey, grey, grey, 1.0],
                        None,
                    );
                    let over_rtv = host.rtv(Some(&over), None);
                    let colors = [
                        [0.0, 0.0, 0.0, 0.0],
                        [0.5, 0.5, 0.5, 0.5],
                        [1.0, 1.0, 1.0, 1.0],
                        [0.25, 0.25, 0.25, 0.0],
                    ];
                    for (i, color) in colors.iter().enumerate() {
                        let rect = windows::Win32::Foundation::RECT {
                            left: i as i32,
                            right: i as i32 + 1,
                            top: 0,
                            bottom: 1,
                        };
                        cmds.ClearRenderTargetView(over_rtv, color, Some(&[rect]));
                    }
                    cmds.ResourceBarrier(&[
                        crate::host::transition(&scene, rt, read),
                        crate::host::transition(&over, rt, read),
                    ]);
                    compositor
                        .record_hdr(
                            host,
                            0,
                            cmds,
                            [(&scene, ten), (&over, eight)],
                            HdrPlanes {
                                scene_space: PQ_SPACE,
                                over_space: 0,
                                sdr_white_nits: white,
                                out_sdr,
                            },
                            &output,
                            (4, 1),
                            (0, 0, 4, 1),
                        )
                        .unwrap();
                    cmds.ResourceBarrier(&[crate::host::transition(
                        &output,
                        rt,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    let (buffer, footprint) =
                        crate::capture::read_back(&host.device, cmds, &output).unwrap();
                    list.close();
                    host.execute(&[&list]);
                    host.device.GetDeviceRemovedReason().unwrap();
                    let mut mapped = std::ptr::null_mut();
                    buffer.Map(0, None, Some(&mut mapped)).unwrap();
                    let start = mapped.cast::<u8>().add(footprint.Offset as usize);
                    let bytes = std::slice::from_raw_parts(start, 16);
                    let pixels = [0, 1, 2, 3]
                        .map(|i| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()));
                    buffer.Unmap(0, None);
                    pixels
                };
                let red = pixels.map(|p| f64::from(p & 1023) / 1023.0);
                // Grey stays grey: red, green and blue alike.
                for p in pixels {
                    let [r, g, b] = [0, 10, 20].map(|s| (p >> s) & 1023);
                    assert!(
                        r.abs_diff(g) <= 1 && r.abs_diff(b) <= 1,
                        "not grey: {pixels:x?}"
                    );
                }
                // What the interface's cleared values are, as sRGB and as
                // light: an _SRGB target keeps them linear.
                let decoded = eight == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB;
                let glow = 0.25;
                let expected = if out_sdr {
                    // 100 / 203 nits of white is below the shoulder, so the
                    // scene is only sRGB encoded; the interface goes over
                    // it as in SDR: white is white.
                    let under = srgb(100.0 / 203.0);
                    let enc = |c: f64| if decoded { srgb(c) } else { c };
                    [
                        under,
                        (enc(0.5) + under * 0.5).min(1.0),
                        1.0,
                        (enc(glow) + under).min(1.0),
                    ]
                } else {
                    // Nothing over the scene; half of white (101.5 nits)
                    // and half the scene; white; the glow added to the
                    // scene.
                    let lin = |c: f64| if decoded { c } else { linear(c) };
                    [
                        pq(100.0),
                        pq(101.5 + 50.0),
                        pq(203.0),
                        pq(100.0 + lin(glow) * f64::from(white)),
                    ]
                };
                // The scene's PQ is decoded by the card's `pow`, about 1% off
                // in nits at 100; sRGB's steeper slope there makes that 3
                // steps. An _SRGB target rounds what it keeps to 8 bits.
                let steps = if out_sdr { 4.0 } else { 2.0 };
                for (actual, expected) in red.iter().zip(expected) {
                    assert!(
                        (actual - expected).abs() <= steps / 1023.0,
                        "format={} out_sdr={out_sdr}: {red:?}, expected {expected:?}",
                        eight.0
                    );
                }
                eprintln!(
                    "HDR display-plane readback (format={}, out_sdr={out_sdr}): {red:?}",
                    eight.0
                );
            }
        }
    }

    #[test]
    fn composes_scaled_premultiplied_plane_on_gpu() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping display-plane readback: no D3D12 device");
            return;
        };
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let mut compositor = Composer::new(host, format).unwrap();
        let list = host.new_list().unwrap();
        let texture = |width: u64| -> ID3D12Resource {
            let mut resource = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: width,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        None,
                        &mut resource,
                    )
                    .unwrap()
            };
            resource.unwrap()
        };
        // A half-red base at one resolution. The overlay at output resolution
        // contains transparent, half-opaque green and fully opaque blue pixels.
        let base = texture(1);
        let overlay = texture(3);
        let output = texture(3);
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        let read = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        let cmds = &list.list;
        unsafe {
            cmds.ClearRenderTargetView(host.rtv(Some(&base), None), &[0.5, 0.0, 0.0, 1.0], None);
            let overlay_rtv = host.rtv(Some(&overlay), None);
            let colors = [
                [0.0, 0.0, 0.0, 0.0],
                [0.0, 0.5, 0.0, 0.5],
                [0.0, 0.0, 1.0, 1.0],
            ];
            for (i, color) in colors.iter().enumerate() {
                let rect = windows::Win32::Foundation::RECT {
                    left: i as i32,
                    right: i as i32 + 1,
                    top: 0,
                    bottom: 1,
                };
                cmds.ClearRenderTargetView(overlay_rtv, color, Some(&[rect]));
            }
            cmds.ResourceBarrier(&[
                crate::host::transition(&base, target, read),
                crate::host::transition(&overlay, target, read),
            ]);
            compositor
                .record(
                    host,
                    0,
                    cmds,
                    [(&base, format), (&overlay, format)],
                    &output,
                    (3, 1),
                    (0, 0, 3, 1),
                )
                .unwrap();
            cmds.ResourceBarrier(&[crate::host::transition(
                &output,
                target,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let (buffer, footprint) =
                crate::capture::read_back(&host.device, cmds, &output).unwrap();
            list.close();
            host.execute(&[&list]);
            host.device.GetDeviceRemovedReason().unwrap();
            let mut mapped = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut mapped)).unwrap();
            let start = mapped.cast::<u8>().add(footprint.Offset as usize);
            let pixels: [u8; 12] = std::slice::from_raw_parts(start, 12).try_into().unwrap();
            buffer.Unmap(0, None);
            for (actual, expected) in pixels
                .iter()
                .zip([128, 0, 0, 255, 64, 128, 0, 255, 0, 0, 255, 255])
            {
                assert!(
                    actual.abs_diff(expected) <= 1,
                    "unexpected composite {pixels:?}"
                );
            }
            eprintln!("D3D12 display-plane readback RGBA: {pixels:?}");
        }
    }
}
