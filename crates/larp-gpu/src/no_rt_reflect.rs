//! Engine-native interior stencil masks for hosts without inline RT
//! (e.g. NVIDIA GTX 16-series / DXR Tier 1.0):
//!
//! 1. **Missed RT reflections (`CS_RayMiss_de6b91a6`, `06bb6e728c7c99bf`):**
//!    Attenuates missed sky radiance on interior pixels (`(stencil & 8) != 0`)
//!    using the full-res `gbMetaTex` stencil SRV captured from `CS_GenerateMaterialMasks`.
//! 2. **Indoor volumetric air inscattering (`CS_AccumulateLocalLightInscatteringVolume`,
//!    `tab1` dword 32) & alpha haze volume (`CS_SpatialFilterAlpha`, `tab1` dword 24):**
//!    Without inline RT, sky-visibility rays inside 3D volumetric froxels always miss,
//!    flooding indoor malls/atriums with unoccluded midday sky radiance and blowing out
//!    bloom. This ~0.02 ms 3D compute pass checks the same engine-native `gbMetaTex`
//!    interior stencil: strictly no-op outdoors (`g_cam_inside == 0`), and smoothly
//!    attenuates + soft-compresses indoor air/alpha glare while keeping skylight shafts
//!    and local indoor lights crisp.
//!
//! Completely inert on inline-RT GPUs.

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::descriptor::View;
use crate::host::{HostList, host};

/// `CS_RayMiss_de6b91a6` (`06bb6e728c7c99bf`): shades missed reflection rays.
pub(crate) fn is_ray_miss(hash: &str) -> bool {
    hash == "06bb6e728c7c99bf"
}

/// `CS_GenerateMaterialMasks` (`f0c91b4d2578f5bf`): runs before `CS_RayMiss_de6b91a6` every frame
/// and binds the exact full-res G-buffer stencil SRV (`gbMetaTex`) at `tab0 + 1728` (432 dwords).
pub(crate) fn is_material_masks(hash: &str) -> bool {
    hash == "f0c91b4d2578f5bf"
}

/// `CS_AccumulateLocalLightInscatteringVolume`: 3D volumetric air inscattering pass.
pub(crate) fn is_air_volume(container: &[u8]) -> bool {
    contains_bytes(container, b"CS_AccumulateLocalLightInscatteringVolume")
}

/// `CS_SpatialFilterAlpha`: 3D transparent/particle lighting volume pass.
pub(crate) fn is_alpha_volume(container: &[u8]) -> bool {
    contains_bytes(container, b"CS_SpatialFilterAlpha")
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Root parameter and dword offset of `gbMetaTex` (`X32_TYPELESS_G8X24_UINT` stencil SRV) in
/// `CS_GenerateMaterialMasks` (`tab0` byte offset 1728 = 432 dwords).
pub(crate) const MAT_MASKS_STENCIL_SRV: (usize, u64) = (0, 432);

/// Root parameter and dword offset of `CS_RayMiss_de6b91a6`'s reflection output UAV
/// (`tab1` entry 13 = byte 416).
pub(crate) const REFLECT_UAV: (usize, u64) = (1, 104);

/// Root parameter and dword offset of `CS_AccumulateLocalLightInscatteringVolume`'s 3D UAV
/// (`tab1` entry 4 = byte 128).
pub(crate) const AIR_VOLUME_UAV: (usize, u64) = (1, 32);

/// Root parameter and dword offset of `CS_SpatialFilterAlpha`'s 3D UAV
/// (`tab1` entry 3 = byte 96).
pub(crate) const ALPHA_VOLUME_UAV: (usize, u64) = (1, 24);

fn cached_stencil() -> &'static Mutex<Option<View>> {
    static STENCIL: OnceLock<Mutex<Option<View>>> = OnceLock::new();
    STENCIL.get_or_init(|| Mutex::new(None))
}

/// Caches the full-res `gbMetaTex` stencil SRV (`X32_TYPELESS_G8X24_UINT`) observed on
/// `CS_GenerateMaterialMasks` so reflection and volumetric passes can read it safely.
pub(crate) fn note_stencil_view(view: View) {
    *cached_stencil().lock().unwrap_or_else(|e| e.into_inner()) = Some(view);
}

/// Returns the most recently cached `gbMetaTex` stencil SRV view, if any.
pub(crate) fn stencil_view() -> Option<View> {
    cached_stencil().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Whether the no-RT interior masks should run (non-inline-RT hosts only).
#[inline]
pub(crate) fn on() -> bool {
    !larp_shader::emit::host_inline_rt()
}

/// Views bound from the title's already-active shader-visible descriptor heap (2D reflection).
pub(crate) struct Views {
    pub(crate) stencil: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) reflect: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) uav_size: [u32; 2],
    pub(crate) stencil_size: [u32; 2],
}

/// Which 3D volumetric pass is being clamped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VolumeKind {
    Air,
    Alpha,
}

/// Views bound from the title's shader-visible descriptor heap (3D volumetric air/alpha).
pub(crate) struct VolumeViews {
    pub(crate) kind: VolumeKind,
    pub(crate) stencil: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) volume: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) vol_size: [u32; 3],
    pub(crate) stencil_size: [u32; 2],
    /// `true` for 4-channel formats (`RGBA16F`/`RGBA32F`) so `.a` is preserved;
    /// `false` for 3-channel `R11G11B10_FLOAT`.
    pub(crate) has_alpha_channel: bool,
    pub(crate) dxgi_format: i32,
}

const HLSL_REFLECT: &[u8] = br#"
cbuffer Params : register(b0) { uint4 dims; };
Texture2D<uint2>    stencil_tex : register(t0);
RWTexture2D<float4> reflect_tex : register(u0);

groupshared uint  g_inside_sum;
groupshared float g_cam_inside;

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gidx : SV_GroupIndex) {
    if (gidx == 0u) {
        g_inside_sum = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    // Parallel 8x8 x 2x2 = 256-sample full-screen interior stencil check (bit 0x08).
    // Eliminates camera-tilt flicker on glass-roofed malls/atriums while staying 0.0 outdoors.
    if (gidx < 64u) {
        uint gx = gidx & 7u;
        uint gy = gidx >> 3u;
        uint c = 0u;
        [unroll]
        for (uint sy = 0u; sy < 2u; ++sy) {
            [unroll]
            for (uint sx = 0u; sx < 2u; ++sx) {
                uint2 p = uint2(
                    ((gx * 4u + sx * 2u + 1u) * dims.z) / 32u,
                    ((gy * 4u + sy * 2u + 1u) * dims.w) / 32u
                );
                if ((stencil_tex.Load(int3(p, 0)).g & 8u) != 0u) {
                    c += 1u;
                }
            }
        }
        if (c != 0u) {
            InterlockedAdd(g_inside_sum, c);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (gidx == 0u) {
        g_cam_inside = smoothstep(0.18f, 0.55f, (float)g_inside_sum * (1.0f / 256.0f));
    }
    GroupMemoryBarrierWithGroupSync();

    if (id.x >= dims.x || id.y >= dims.y) return;
    uint2 st = uint2((id.x * dims.z) / max(dims.x, 1u), (id.y * dims.w) / max(dims.y, 1u));
    uint flags = stencil_tex.Load(int3(st, 0)).g;
    float4 c = reflect_tex[id.xy];
    float3 rgb = (any(isnan(c.rgb)) || any(isinf(c.rgb))) ? 0.0f : max(c.rgb, 0.0f);
    if ((flags & 8u) != 0u) {
        // Indoors: suppress midday sky-miss glare on floors, nightstands, mirrors, glass.
        // Outdoors looking into storefront windows: keep natural glossy sky reflection on glass.
        float3 scale = lerp(float3(0.50f, 0.50f, 0.50f), float3(0.028f, 0.024f, 0.019f), g_cam_inside);
        reflect_tex[id.xy] = float4(rgb * scale, c.a);
    } else if (g_cam_inside > 0.50f) {
        // Deep inside a closed interior (e.g. shops with glass display cases that don't stamp bit 0x08):
        // attenuate sky-miss reflections and soft-cap extreme HDR blowups.
        float deep_in = smoothstep(0.50f, 0.85f, g_cam_inside);
        float3 scale = lerp(float3(1.0f, 1.0f, 1.0f), float3(0.06f, 0.055f, 0.048f), deep_in);
        rgb *= scale;
        float luma = dot(rgb, float3(0.2126f, 0.7152f, 0.0722f));
        if (luma > 1.5f) {
            float soft = (1.5f * luma) / (1.5f + luma);
            rgb *= lerp(1.0f, soft / luma, deep_in);
        }
        reflect_tex[id.xy] = float4(rgb, c.a);
    }
}
"#;

const HLSL_VOLUME_F3: &[u8] = br#"
cbuffer Params : register(b0) { uint4 vol; uint4 stInfo; }; // vol=(w,h,d,isAlpha), stInfo=(stW,stH,0,0)
Texture2D<uint2>    stencil_tex : register(t0);
RWTexture3D<float3> vol_tex     : register(u0);

groupshared uint  g_inside_sum;
groupshared float g_cam_inside;

static const float3 LUMA_W = float3(0.2126f, 0.7152f, 0.0722f);

float3 clamp_indoor_vol(float3 rgb, float g_in, float local_in, float far_t, uint is_alpha) {
    if (any(isnan(rgb)) || any(isinf(rgb))) return 0.0f;
    rgb = max(rgb, 0.0f);
    float target = (is_alpha != 0u)
        ? lerp(0.30f, 0.18f, local_in)
        : lerp(lerp(0.18f, 0.30f, far_t), 0.14f, local_in);
    rgb *= lerp(1.0f, target, g_in);
    float cap = (is_alpha != 0u) ? 0.85f : 0.65f;
    float luma = dot(rgb, LUMA_W);
    if (luma > 1e-4f) {
        float soft = (cap * luma) / (cap + luma);
        rgb *= lerp(1.0f, soft / luma, g_in);
    }
    return rgb;
}

[numthreads(8, 8, 2)]
void main(uint3 id : SV_DispatchThreadID, uint gidx : SV_GroupIndex) {
    if (gidx == 0u) {
        g_inside_sum = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    if (gidx < 64u) {
        uint gx = gidx & 7u;
        uint gy = gidx >> 3u;
        uint c = 0u;
        [unroll]
        for (uint sy = 0u; sy < 2u; ++sy) {
            [unroll]
            for (uint sx = 0u; sx < 2u; ++sx) {
                uint2 p = uint2(
                    ((gx * 4u + sx * 2u + 1u) * stInfo.x) / 32u,
                    ((gy * 4u + sy * 2u + 1u) * stInfo.y) / 32u
                );
                if ((stencil_tex.Load(int3(p, 0)).g & 8u) != 0u) {
                    c += 1u;
                }
            }
        }
        if (c != 0u) {
            InterlockedAdd(g_inside_sum, c);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (gidx == 0u) {
        g_cam_inside = smoothstep(0.18f, 0.55f, (float)g_inside_sum * (1.0f / 256.0f));
    }
    GroupMemoryBarrierWithGroupSync();

    if (g_cam_inside <= 0.001f) return;
    if (id.x >= vol.x || id.y >= vol.y || id.z >= vol.z) return;

    uint2 stMax = max(stInfo.xy, uint2(1u, 1u)) - 1u;
    float2 uv = (float2(id.xy) + 0.5f) / max(float2(vol.xy), 1.0f);
    uint2 stC = min(uint2(uv * float2(stInfo.xy)), stMax);
    uint2 stO = max(stInfo.xy / max(vol.xy * 2u, 1u), uint2(1u, 1u));
    float local_in = 0.0f;
    local_in += ((stencil_tex.Load(int3(stC, 0)).g & 8u) != 0u) ? 0.25f : 0.0f;
    local_in += ((stencil_tex.Load(int3(min(stC + uint2(stO.x, 0u), stMax), 0)).g & 8u) != 0u) ? 0.25f : 0.0f;
    local_in += ((stencil_tex.Load(int3(min(stC + uint2(0u, stO.y), stMax), 0)).g & 8u) != 0u) ? 0.25f : 0.0f;
    local_in += ((stencil_tex.Load(int3(min(stC + stO, stMax), 0)).g & 8u) != 0u) ? 0.25f : 0.0f;

    float far_t = (float(id.z) + 0.5f) / max(float(vol.z), 1.0f);
    vol_tex[id] = clamp_indoor_vol(vol_tex[id], g_cam_inside, local_in, far_t, vol.w);
}
"#;

const HLSL_VOLUME_F4: &[u8] = br#"
cbuffer Params : register(b0) { uint4 vol; uint4 stInfo; }; // vol=(w,h,d,isAlpha), stInfo=(stW,stH,0,0)
Texture2D<uint2>    stencil_tex : register(t0);
RWTexture3D<float4> vol_tex     : register(u0);

groupshared uint  g_inside_sum;
groupshared float g_cam_inside;

static const float3 LUMA_W = float3(0.2126f, 0.7152f, 0.0722f);

float3 clamp_indoor_vol(float3 rgb, float g_in, float local_in, float far_t, uint is_alpha) {
    if (any(isnan(rgb)) || any(isinf(rgb))) return 0.0f;
    rgb = max(rgb, 0.0f);
    float target = (is_alpha != 0u)
        ? lerp(0.30f, 0.18f, local_in)
        : lerp(lerp(0.18f, 0.30f, far_t), 0.14f, local_in);
    rgb *= lerp(1.0f, target, g_in);
    float cap = (is_alpha != 0u) ? 0.85f : 0.65f;
    float luma = dot(rgb, LUMA_W);
    if (luma > 1e-4f) {
        float soft = (cap * luma) / (cap + luma);
        rgb *= lerp(1.0f, soft / luma, g_in);
    }
    return rgb;
}

[numthreads(8, 8, 2)]
void main(uint3 id : SV_DispatchThreadID, uint gidx : SV_GroupIndex) {
    if (gidx == 0u) {
        g_inside_sum = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    if (gidx < 64u) {
        uint gx = gidx & 7u;
        uint gy = gidx >> 3u;
        uint c = 0u;
        [unroll]
        for (uint sy = 0u; sy < 2u; ++sy) {
            [unroll]
            for (uint sx = 0u; sx < 2u; ++sx) {
                uint2 p = uint2(
                    ((gx * 4u + sx * 2u + 1u) * stInfo.x) / 32u,
                    ((gy * 4u + sy * 2u + 1u) * stInfo.y) / 32u
                );
                if ((stencil_tex.Load(int3(p, 0)).g & 8u) != 0u) {
                    c += 1u;
                }
            }
        }
        if (c != 0u) {
            InterlockedAdd(g_inside_sum, c);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (gidx == 0u) {
        g_cam_inside = smoothstep(0.18f, 0.55f, (float)g_inside_sum * (1.0f / 256.0f));
    }
    GroupMemoryBarrierWithGroupSync();

    if (g_cam_inside <= 0.001f) return;
    if (id.x >= vol.x || id.y >= vol.y || id.z >= vol.z) return;

    uint2 stMax = max(stInfo.xy, uint2(1u, 1u)) - 1u;
    float2 uv = (float2(id.xy) + 0.5f) / max(float2(vol.xy), 1.0f);
    uint2 stC = min(uint2(uv * float2(stInfo.xy)), stMax);
    uint2 stO = max(stInfo.xy / max(vol.xy * 2u, 1u), uint2(1u, 1u));
    float local_in = 0.0f;
    local_in += ((stencil_tex.Load(int3(stC, 0)).g & 8u) != 0u) ? 0.25f : 0.0f;
    local_in += ((stencil_tex.Load(int3(min(stC + uint2(stO.x, 0u), stMax), 0)).g & 8u) != 0u) ? 0.25f : 0.0f;
    local_in += ((stencil_tex.Load(int3(min(stC + uint2(0u, stO.y), stMax), 0)).g & 8u) != 0u) ? 0.25f : 0.0f;
    local_in += ((stencil_tex.Load(int3(min(stC + stO, stMax), 0)).g & 8u) != 0u) ? 0.25f : 0.0f;

    float far_t = (float(id.z) + 0.5f) / max(float(vol.z), 1.0f);
    float4 c = vol_tex[id];
    vol_tex[id] = float4(clamp_indoor_vol(c.rgb, g_cam_inside, local_in, far_t, vol.w), c.a);
}
"#;

const HLSL_FIREFLY_F3: &[u8] = br#"
cbuffer Params : register(b0) { uint4 dims; }; // w, h, 0, 0
RWTexture2D<float3> img : register(u0);

groupshared float3 tile[8][8];

static const float3 LUMA_W = float3(0.2126f, 0.7152f, 0.0722f);

float3 sanitize_rgb(float3 c) {
    return (any(isnan(c)) || any(isinf(c))) ? 0.0f : max(c, 0.0f);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint3 gtid : SV_GroupThreadID) {
    uint2 p = min(id.xy, max(dims.xy, uint2(1u, 1u)) - 1u);
    float3 c = sanitize_rgb(img[p]);
    tile[gtid.y][gtid.x] = c;
    GroupMemoryBarrierWithGroupSync();

    if (id.x >= dims.x || id.y >= dims.y) return;

    float L = dot(c, LUMA_W);
    if (L <= 4.0f) return;

    int x = (int)gtid.x;
    int y = (int)gtid.y;
    static const int2 OFF[8] = {
        int2(-2, -2), int2(0, -2), int2(2, -2),
        int2(-2,  0),              int2(2,  0),
        int2(-2,  2), int2(0,  2), int2(2,  2)
    };
    float sum = 0.0f;
    float max1 = 0.0f;
    float max2 = 0.0f;
    [unroll]
    for (int i = 0; i < 8; ++i) {
        uint nx = (uint)clamp(x + OFF[i].x, 0, 7);
        uint ny = (uint)clamp(y + OFF[i].y, 0, 7);
        float nl = dot(tile[ny][nx], LUMA_W);
        sum += nl;
        if (nl > max1) {
            max2 = max1;
            max1 = nl;
        } else if (nl > max2) {
            max2 = nl;
        }
    }
    float bg = max(sum - max1 - max2, 0.0f) * (1.0f / 6.0f);
    // Relative-only firefly cap (no absolute 8.0 ceiling): suppresses isolated 1-3 px
    // spikes against dark backgrounds without crushing broad sunlit whites/sky/clouds.
    float cap = max(bg * 3.0f + 4.0f, 8.0f);
    if (L > cap) {
        float ex = L - cap;
        float soft = cap + (ex * cap) / (ex + cap);
        img[id.xy] = c * (soft / L);
    }
}
"#;

const HLSL_FIREFLY_F4: &[u8] = br#"
cbuffer Params : register(b0) { uint4 dims; }; // w, h, 0, 0
RWTexture2D<float4> img : register(u0);

groupshared float3 tile[8][8];

static const float3 LUMA_W = float3(0.2126f, 0.7152f, 0.0722f);

float3 sanitize_rgb(float3 c) {
    return (any(isnan(c)) || any(isinf(c))) ? 0.0f : max(c, 0.0f);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint3 gtid : SV_GroupThreadID) {
    uint2 p = min(id.xy, max(dims.xy, uint2(1u, 1u)) - 1u);
    float4 raw = img[p];
    float3 c = sanitize_rgb(raw.rgb);
    tile[gtid.y][gtid.x] = c;
    GroupMemoryBarrierWithGroupSync();

    if (id.x >= dims.x || id.y >= dims.y) return;

    float L = dot(c, LUMA_W);
    if (L <= 4.0f) return;

    int x = (int)gtid.x;
    int y = (int)gtid.y;
    static const int2 OFF[8] = {
        int2(-2, -2), int2(0, -2), int2(2, -2),
        int2(-2,  0),              int2(2,  0),
        int2(-2,  2), int2(0,  2), int2(2,  2)
    };
    float sum = 0.0f;
    float max1 = 0.0f;
    float max2 = 0.0f;
    [unroll]
    for (int i = 0; i < 8; ++i) {
        uint nx = (uint)clamp(x + OFF[i].x, 0, 7);
        uint ny = (uint)clamp(y + OFF[i].y, 0, 7);
        float nl = dot(tile[ny][nx], LUMA_W);
        sum += nl;
        if (nl > max1) {
            max2 = max1;
            max1 = nl;
        } else if (nl > max2) {
            max2 = nl;
        }
    }
    float bg = max(sum - max1 - max2, 0.0f) * (1.0f / 6.0f);
    // Relative-only firefly cap (no absolute 8.0 ceiling): suppresses isolated 1-3 px
    // spikes against dark backgrounds without crushing broad sunlit whites/sky/clouds.
    float cap = max(bg * 3.0f + 4.0f, 8.0f);
    if (L > cap) {
        float ex = L - cap;
        float soft = cap + (ex * cap) / (ex + cap);
        img[id.xy] = float4(c * (soft / L), raw.a);
    }
}
"#;

struct Pass {
    root_reflect: ID3D12RootSignature,
    pso_reflect: ID3D12PipelineState,
    root_volume: ID3D12RootSignature,
    pso_volume_f3: ID3D12PipelineState,
    pso_volume_f4: ID3D12PipelineState,
    root_firefly: ID3D12RootSignature,
    pso_firefly_f3: ID3D12PipelineState,
    pso_firefly_f4: ID3D12PipelineState,
    firefly_heap: ID3D12DescriptorHeap,
    firefly_step: u32,
}

fn compile_cs(hlsl: &[u8], tag: &str) -> Option<windows::Win32::Graphics::Direct3D::ID3DBlob> {
    let mut blob = None;
    let mut err = None;
    // SAFETY: valid static HLSL source buffer.
    let hr = unsafe {
        D3DCompile(
            hlsl.as_ptr().cast(),
            hlsl.len(),
            None,
            None,
            None,
            s!("main"),
            s!("cs_5_0"),
            0,
            0,
            &mut blob,
            Some(&mut err),
        )
    };
    if let Err(e) = hr {
        let msg = err
            .map(|b| unsafe {
                std::str::from_utf8(std::slice::from_raw_parts(b.GetBufferPointer().cast(), b.GetBufferSize()))
                    .unwrap_or("")
                    .to_owned()
            })
            .unwrap_or_default();
        tracing::warn!(%e, %msg, tag, "no_rt_reflect: HLSL compile failed");
        return None;
    }
    blob
}

fn make_root(device: &ID3D12Device, num_32bit_consts: u32) -> Option<ID3D12RootSignature> {
    let srv_range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let uav_range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: num_32bit_consts,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &srv_range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &uav_range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut rs_blob = None;
    let mut rs_err = None;
    // SAFETY: valid root signature description.
    if let Err(e) = unsafe {
        D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut rs_blob, Some(&mut rs_err))
    } {
        tracing::warn!(%e, "no_rt_reflect: root signature serialization failed");
        return None;
    }
    let rs_blob = rs_blob?;
    // SAFETY: serialized root signature blob.
    unsafe {
        device.CreateRootSignature(
            0,
            std::slice::from_raw_parts(rs_blob.GetBufferPointer().cast(), rs_blob.GetBufferSize()),
        )
    }
    .inspect_err(|e| tracing::warn!(%e, "no_rt_reflect: CreateRootSignature failed"))
    .ok()
}

fn make_pso(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    blob: &windows::Win32::Graphics::Direct3D::ID3DBlob,
    tag: &str,
) -> Option<ID3D12PipelineState> {
    let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: unsafe { blob.GetBufferPointer() },
            BytecodeLength: unsafe { blob.GetBufferSize() },
        },
        NodeMask: 0,
        CachedPSO: D3D12_CACHED_PIPELINE_STATE::default(),
        Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
    };
    // SAFETY: valid root signature and compiled cs_5_0 bytecode.
    let pso: Option<ID3D12PipelineState> = unsafe { device.CreateComputePipelineState(&pso_desc) }
        .inspect_err(|e| tracing::warn!(%e, tag, "no_rt_reflect: CreateComputePipelineState failed"))
        .ok();
    // SAFETY: release the ManuallyDrop clone inside pso_desc.
    let _ = std::mem::ManuallyDrop::into_inner(pso_desc.pRootSignature);
    pso
}

fn make_firefly_root(device: &ID3D12Device) -> Option<ID3D12RootSignature> {
    let uav_range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 4 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &uav_range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut rs_blob = None;
    let mut rs_err = None;
    // SAFETY: valid root signature description.
    if let Err(e) = unsafe {
        D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut rs_blob, Some(&mut rs_err))
    } {
        tracing::warn!(%e, "no_rt_reflect: firefly root signature serialization failed");
        return None;
    }
    let rs_blob = rs_blob?;
    // SAFETY: serialized root signature blob.
    unsafe {
        device.CreateRootSignature(
            0,
            std::slice::from_raw_parts(rs_blob.GetBufferPointer().cast(), rs_blob.GetBufferSize()),
        )
    }
    .inspect_err(|e| tracing::warn!(%e, "no_rt_reflect: CreateRootSignature(firefly) failed"))
    .ok()
}

fn compile() -> Option<Pass> {
    let device = &host()?.device;
    let b_ref = compile_cs(HLSL_REFLECT, "reflect")?;
    let b_f3 = compile_cs(HLSL_VOLUME_F3, "volume_f3")?;
    let b_f4 = compile_cs(HLSL_VOLUME_F4, "volume_f4")?;
    let b_ff3 = compile_cs(HLSL_FIREFLY_F3, "firefly_f3")?;
    let b_ff4 = compile_cs(HLSL_FIREFLY_F4, "firefly_f4")?;
    let root_reflect = make_root(device, 4)?;
    let root_volume = make_root(device, 8)?;
    let root_firefly = make_firefly_root(device)?;
    let pso_reflect = make_pso(device, &root_reflect, &b_ref, "reflect")?;
    let pso_volume_f3 = make_pso(device, &root_volume, &b_f3, "volume_f3")?;
    let pso_volume_f4 = make_pso(device, &root_volume, &b_f4, "volume_f4")?;
    let pso_firefly_f3 = make_pso(device, &root_firefly, &b_ff3, "firefly_f3")?;
    let pso_firefly_f4 = make_pso(device, &root_firefly, &b_ff4, "firefly_f4")?;
    let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: 8,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        NodeMask: 0,
    };
    // SAFETY: plain shader-visible descriptor heap creation.
    let firefly_heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&heap_desc) }
        .inspect_err(|e| tracing::warn!(%e, "no_rt_reflect: CreateDescriptorHeap(firefly) failed"))
        .ok()?;
    let firefly_step = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    Some(Pass {
        root_reflect,
        pso_reflect,
        root_volume,
        pso_volume_f3,
        pso_volume_f4,
        root_firefly,
        pso_firefly_f3,
        pso_firefly_f4,
        firefly_heap,
        firefly_step,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(compile).as_ref()
}

/// Masks missed sky reflection radiance on interior pixels (`(stencil & 8) != 0`) right after
/// `CS_RayMiss_de6b91a6`. Returns `true` when compute state on `list` was replaced.
pub(crate) fn apply(list: &HostList, views: &Views) -> bool {
    if !on() || views.uav_size[0] == 0 || views.uav_size[1] == 0 || views.stencil_size[0] == 0 || views.stencil_size[1] == 0 {
        return false;
    }
    let Some(p) = pass() else { return false };

    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            uav_size = ?views.uav_size,
            stencil_size = ?views.stencil_size,
            "no_rt_reflect: engine-native interior stencil mask active on CS_RayMiss_de6b91a6"
        );
    }

    let dims = [views.uav_size[0], views.uav_size[1], views.stencil_size[0], views.stencil_size[1]];
    let gx = views.uav_size[0].div_ceil(8);
    let gy = views.uav_size[1].div_ceil(8);

    crate::barriers::wait(list, crate::barriers::Wait::ComputeUav);
    // SAFETY: open command list; title's shader-visible descriptor heap is already bound.
    unsafe {
        list.list.SetComputeRootSignature(&p.root_reflect);
        list.list.SetPipelineState(&p.pso_reflect);
        list.list.SetComputeRoot32BitConstants(0, 4, dims.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, views.stencil);
        list.list.SetComputeRootDescriptorTable(2, views.reflect);
        list.list.Dispatch(gx, gy, 1);
    }
    crate::barriers::wait(list, crate::barriers::Wait::ComputeUav);
    true
}

/// Attenuates indoor volumetric air inscattering (`CS_AccumulateLocalLightInscatteringVolume`)
/// and alpha haze (`CS_SpatialFilterAlpha`) strictly when the camera is inside an interior
/// (`g_cam_inside > 0` via `gbMetaTex`). Strictly no-op outdoors.
pub(crate) fn apply_volume(list: &HostList, views: &VolumeViews) -> bool {
    if !on()
        || views.vol_size[0] == 0
        || views.vol_size[1] == 0
        || views.vol_size[2] == 0
        || views.stencil_size[0] == 0
        || views.stencil_size[1] == 0
    {
        return false;
    }
    let Some(p) = pass() else { return false };

    match views.kind {
        VolumeKind::Air => {
            static LOGGED_AIR: AtomicBool = AtomicBool::new(false);
            if !LOGGED_AIR.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    vol_size = ?views.vol_size,
                    stencil_size = ?views.stencil_size,
                    dxgi_format = views.dxgi_format,
                    "no_rt_reflect: indoor volumetric air clamp active on CS_AccumulateLocalLightInscatteringVolume"
                );
            }
        }
        VolumeKind::Alpha => {
            static LOGGED_ALPHA: AtomicBool = AtomicBool::new(false);
            if !LOGGED_ALPHA.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    vol_size = ?views.vol_size,
                    stencil_size = ?views.stencil_size,
                    dxgi_format = views.dxgi_format,
                    "no_rt_reflect: indoor alpha volume clamp active on CS_SpatialFilterAlpha"
                );
            }
        }
    }

    let is_alpha = u32::from(views.kind == VolumeKind::Alpha);
    let consts = [
        views.vol_size[0],
        views.vol_size[1],
        views.vol_size[2],
        is_alpha,
        views.stencil_size[0],
        views.stencil_size[1],
        0,
        0,
    ];
    let gx = views.vol_size[0].div_ceil(8);
    let gy = views.vol_size[1].div_ceil(8);
    let gz = views.vol_size[2].div_ceil(2);
    let pso = if views.has_alpha_channel { &p.pso_volume_f4 } else { &p.pso_volume_f3 };

    crate::barriers::wait(list, crate::barriers::Wait::ComputeUav);
    // SAFETY: open command list; title's shader-visible descriptor heap is already bound.
    unsafe {
        list.list.SetComputeRootSignature(&p.root_volume);
        list.list.SetPipelineState(pso);
        list.list.SetComputeRoot32BitConstants(0, 8, consts.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, views.stencil);
        list.list.SetComputeRootDescriptorTable(2, views.volume);
        list.list.Dispatch(gx, gy, gz);
    }
    crate::barriers::wait(list, crate::barriers::Wait::ComputeUav);
    true
}

/// Suppresses isolated 1-3 px sub-pixel HDR fireflies in the upscaled linear HDR output
/// (`host[OUTPUT]` in `UNORDERED_ACCESS` right after FSR, before Bloom) using a race-free
/// `groupshared` 8x8 tile pass so tiny roof pendant lights don't strobe bloom halos on/off
/// under 720p sub-pixel jitter while broad lights/sunbeams remain untouched.
pub(crate) fn suppress_hdr_fireflies(list: &HostList, output: &ID3D12Resource) {
    if !on() {
        return;
    }
    let Some(h) = host() else { return };
    let Some(p) = pass() else { return };
    // SAFETY: live D3D12 resource.
    let desc = unsafe { output.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.Width == 0 || desc.Height == 0 {
        return;
    }
    let (uav_fmt, is_f4) = match desc.Format.0 {
        26 => (DXGI_FORMAT_R11G11B10_FLOAT, false),
        9 | 10 => (DXGI_FORMAT_R16G16B16A16_FLOAT, true),
        1 | 2 => (DXGI_FORMAT_R32G32B32A32_FLOAT, true),
        _ => return,
    };

    static RING: AtomicU32 = AtomicU32::new(0);
    let slot = RING.fetch_add(1, Ordering::Relaxed) & 7;
    // SAFETY: live shader-visible descriptor heap of 8 slots.
    let cpu = unsafe {
        let base = p.firefly_heap.GetCPUDescriptorHandleForHeapStart();
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base.ptr + slot as usize * p.firefly_step as usize }
    };
    let gpu = unsafe {
        let base = p.firefly_heap.GetGPUDescriptorHandleForHeapStart();
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: base.ptr + u64::from(slot) * u64::from(p.firefly_step) }
    };
    let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: uav_fmt,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };
    let w = desc.Width as u32;
    let h_px = desc.Height;
    let dims = [w, h_px, 0u32, 0u32];
    let pso = if is_f4 { &p.pso_firefly_f4 } else { &p.pso_firefly_f3 };

    crate::barriers::wait(list, crate::barriers::Wait::ComputeUav);
    // SAFETY: open command list; `output` is in UNORDERED_ACCESS right after FSR dispatch.
    unsafe {
        h.device.CreateUnorderedAccessView(output, None, Some(&uav_desc), cpu);
        list.list.SetDescriptorHeaps(&[Some(p.firefly_heap.clone())]);
        list.list.SetComputeRootSignature(&p.root_firefly);
        list.list.SetPipelineState(pso);
        list.list.SetComputeRoot32BitConstants(0, 4, dims.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, gpu);
        list.list.Dispatch(w.div_ceil(8), h_px.div_ceil(8), 1);
    }
    crate::barriers::wait(list, crate::barriers::Wait::ComputeUav);

    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            size = ?[w, h_px],
            dxgi_format = desc.Format.0,
            "no_rt_reflect: post-FSR HDR firefly suppressor active before Bloom"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_ray_miss_material_masks_and_volumes() {
        assert!(is_ray_miss("06bb6e728c7c99bf"));
        assert!(!is_ray_miss("34fb51b8a0312e82"));
        assert!(is_material_masks("f0c91b4d2578f5bf"));
        assert!(!is_material_masks("06bb6e728c7c99bf"));
        assert!(is_air_volume(b"fooCS_AccumulateLocalLightInscatteringVolume_bar"));
        assert!(!is_air_volume(b"CS_SpatialFilterAlpha"));
        assert!(is_alpha_volume(b"..indirect_light_probes:CS_SpatialFilterAlpha_08e7839f_Wrapped.."));
        assert!(!is_alpha_volume(b"CS_AccumulateLocalLightInscatteringVolume"));
    }

    #[test]
    fn table_offsets_match_shader_bindings() {
        // f0c91b4d tab0 + 1728 bytes = 432 dwords; 06bb6e72 tab1 entry 13 = 416 bytes = 104 dwords.
        assert_eq!(MAT_MASKS_STENCIL_SRV, (0, 1728 / 4));
        assert_eq!(REFLECT_UAV, (1, 416 / 4));
        // Air volume: tab1 entry 4 = 128 bytes = 32 dwords; Alpha volume: tab1 entry 3 = 96 bytes = 24 dwords.
        assert_eq!(AIR_VOLUME_UAV, (1, 128 / 4));
        assert_eq!(ALPHA_VOLUME_UAV, (1, 96 / 4));
    }

    #[test]
    fn all_five_no_rt_hlsl_shaders_compile() {
        assert!(compile_cs(HLSL_REFLECT, "reflect").is_some());
        assert!(compile_cs(HLSL_VOLUME_F3, "volume_f3").is_some());
        assert!(compile_cs(HLSL_VOLUME_F4, "volume_f4").is_some());
        assert!(compile_cs(HLSL_FIREFLY_F3, "firefly_f3").is_some());
        assert!(compile_cs(HLSL_FIREFLY_F4, "firefly_f4").is_some());
    }
}
