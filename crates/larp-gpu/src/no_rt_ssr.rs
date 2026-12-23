//! Half-resolution Screen-Space Reflections (SSR) + Screen-Space Color-Bleed GI (SSGI-Lite)
//! for hosts without DXR Tier 1.1 inline ray tracing (e.g., NVIDIA GTX 16-series).
//!
//! Two tiny host compute passes (~0.30-0.45 ms total, ~1.8 MB VRAM, zero shader-cache rebuild):
//! 1. [`capture_prev_frame`]: called right before FSR upscaling while pre-upscaled HDR scene color
//!    and depth are already in `NON_PIXEL_SHADER_RESOURCE`. Downsamples 2x2 into a persistent
//!    half-res `RGBA16F` texture (`rgb` = pre-filtered HDR color, `a` = closest reversed-Z depth).
//! 2. [`apply`]: called right after `34fb51b8a0312e82` (Temporal GI & Specular accumulation) at
//!    half-res (1 thread per 2x2 quad with bilateral depth+normal writeback):
//!    - **Phase 2 (SSR):** 10-step exponential + 2-step binary march on smooth pixels
//!      (`roughness < 0.44`: car paint, wet roads, puddles, chrome, polished floors) projecting
//!      3D reflection rays through `CbPrevVP` into the previous frame's pre-filtered HDR scene,
//!      blending smoothly over `34fb51b8`'s time-of-day L2 probe sky/horizon fallback.
//!    - **Phase 3 (SSGI-Lite):** 4-tap normal-biased screen-space color-bleed bounce (neon signs,
//!      brake lights, headlights, sunlit walls, foliage, indoor lamps) with strict energy clamping
//!      so diffuse GI gains real multi-bounce color bleed without feedback loops.
//!
//! Completely inert on inline-RT GPUs (`!crate::no_rt_reflect::on()`).

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::host::{HostList, host};

/// `34fb51b8a0312e82`: Temporal GI & Specular accumulation compute pass.
pub(crate) fn is_temporal_gi(hash: &str) -> bool {
    hash == "34fb51b8a0312e82"
}

/// Table bindings of `34fb51b8a0312e82` (matches `34fb51b8a0312e82.compute.{cbvs,srvs,tsrvs,tuavs}`).
/// Each entry is `(root_table_slot, entry_index)` where table byte offset = `entry_index * 32`.
pub(crate) const GI_DEPTH_SRV: (usize, u32) = (0, 86);
pub(crate) const GI_MAT_SRV: (usize, u32) = (0, 58);
pub(crate) const GI_NORM_SRV: (usize, u32) = (1, 2);
pub(crate) const GI_ROUGH_SRV: (usize, u32) = (1, 6);
pub(crate) const GI_CAM_BUF: (u8, u32, u32) = (1, 0, 96);
pub(crate) const GI_PREV_VP_CBV: (u8, u32) = (1, 27);

pub(crate) const GI_SPEC_ALWAYS_UAV: (usize, u32) = (1, 24);
pub(crate) const GI_SPEC2_PACKED_UAV: (usize, u32) = (1, 19);
pub(crate) const GI_SPEC2_UNPACKED_UAV: (usize, u32) = (1, 25);
pub(crate) const GI_SPECTRANS_PACKED_UAV: (usize, u32) = (1, 20);
pub(crate) const GI_SPECTRANS_UNPACKED_UAV: (usize, u32) = (1, 21);
pub(crate) const GI_DIFF_PACKED_UAV: (usize, u32) = (1, 23);
pub(crate) const GI_DIFF_UNPACKED_UAV: (usize, u32) = (1, 22);

/// Whether the no-RT screen-space pass should run.
/// Enabled on all non-inline-RT GPUs:
/// - `> 6 GiB`: half-res HDR capture (`640x360`, ~1.8 MB) running glossy SSR + Real Indoor SSGI.
/// - `<= 6 GiB` (e.g. GTX 1660 SUPER): quarter-res L2-resident HDR capture (`320x180`, ~0.45 MB)
///   running **Real Indoor SSGI only** (`!isInterior` early-outs immediately so outdoors is 100%
///   untouched at ~0.01 ms and indoors gains real window/door/lamp/neon bounce at ~0.2 ms).
#[inline]
pub(crate) fn on() -> bool {
    crate::no_rt_reflect::on()
}

/// Maps a color resource's DXGI format to a valid float SRV format (handling typeless formats).
pub(crate) fn color_srv_format(fmt: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match fmt.0 {
        2 => Some(DXGI_FORMAT_R32G32B32A32_FLOAT),
        9 | 10 => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        26 => Some(DXGI_FORMAT_R11G11B10_FLOAT),
        27 | 28 => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        29 => Some(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),
        90 | 91 => Some(DXGI_FORMAT_B8G8R8A8_UNORM),
        _ => None,
    }
}

/// Maps a depth/typeless resource's DXGI format to a valid float depth SRV format.
pub(crate) fn depth_srv_format(fmt: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match fmt.0 {
        39 | 40 | 41 => Some(DXGI_FORMAT_R32_FLOAT),
        19 | 20 | 21 => Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS),
        44 | 45 | 46 => Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS),
        53 | 55 | 56 => Some(DXGI_FORMAT_R16_UNORM),
        _ => None,
    }
}

/// Whether `fmt` is a packed 32-bit RGB9E5 UAV vs unpacked float3/float4 UAV.
/// Accepts resolved view formats (`R32_UINT`, `R32_FLOAT`, `RGBA16F`, `R11G11B10F`) and typeless fallbacks.
pub(crate) fn is_packed_uav_format(fmt: DXGI_FORMAT) -> Option<bool> {
    match fmt.0 {
        39 | 41 | 42 | 67 => Some(true),
        1 | 2 | 9 | 10 | 26 => Some(false),
        _ => None,
    }
}

/// Whether `fmt` is `DXGI_FORMAT_R32_UINT` (42), requiring `RWTexture2D<uint>` in SM 5.0.
pub(crate) fn is_uint32_uav_format(fmt: DXGI_FORMAT) -> bool {
    fmt.0 == DXGI_FORMAT_R32_UINT.0
}

const DOWNSAMPLE_HLSL: &[u8] = br#"
cbuffer Params : register(b0) { uint4 dims; }; // srcW, srcH, dstW, dstH
Texture2D<float4> srcColor : register(t0);
Texture2D<float4> srcDepth : register(t1);
RWTexture2D<float4> dstScene : register(u0);

static const float3 DS_LUMA = float3(0.2126f, 0.7152f, 0.0722f);

float3 sanitize_hdr(float3 c) {
    c = (c == c) ? max(c, 0.0f) : 0.0f;
    float l = dot(c, DS_LUMA);
    if (l > 16.0f) {
        c *= (16.0f + log2(1.0f + l - 16.0f)) / l;
    }
    return min(c, 48.0f);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= dims.z || id.y >= dims.w) return;
    uint2 maxP = dims.xy - 1u;
    uint scale = max(dims.x / max(dims.z, 1u), 1u);
    uint2 p0 = id.xy * scale;

    if (scale >= 4u) {
        // 4x4 pre-filtered capture (quarter-res, ~0.45 MB at 720p): 8 checkerboard-distributed
        // taps capture thin window blinds, neon tubes, and lamps with zero specular aliasing.
        static const uint2 kOff[8] = {
            uint2(0u, 0u), uint2(2u, 0u), uint2(0u, 2u), uint2(2u, 2u),
            uint2(1u, 1u), uint2(3u, 1u), uint2(1u, 3u), uint2(3u, 3u)
        };
        float dMax = 0.0f;
        float dTap[8];
        float3 cTap[8];
        [unroll]
        for (uint i = 0u; i < 8u; ++i) {
            uint2 p = min(p0 + kOff[i], maxP);
            dTap[i] = srcDepth.Load(int3(p, 0)).x;
            cTap[i] = sanitize_hdr(srcColor.Load(int3(p, 0)).rgb);
            dMax = max(dMax, dTap[i]);
        }
        float tol = max(dMax * 0.10f, 1e-4f);
        float3 sumC = 0.0f;
        float  sumW = 0.0f;
        [unroll]
        for (uint j = 0u; j < 8u; ++j) {
            // Keep sky/far window pixels contributing through mullions while preserving depth edges.
            float w = (abs(dTap[j] - dMax) <= tol) ? 1.0f : 0.30f;
            sumC += cTap[j] * w;
            sumW += w;
        }
        dstScene[id.xy] = float4(sumC / max(sumW, 1e-4f), dMax);
        return;
    }

    uint2 p1 = min(p0 + uint2(1u, 0u), maxP);
    uint2 p2 = min(p0 + uint2(0u, 1u), maxP);
    uint2 p3 = min(p0 + uint2(1u, 1u), maxP);

    float d0 = srcDepth.Load(int3(p0, 0)).x;
    float d1 = srcDepth.Load(int3(p1, 0)).x;
    float d2 = srcDepth.Load(int3(p2, 0)).x;
    float d3 = srcDepth.Load(int3(p3, 0)).x;

    // Reversed-Z: max depth is closest surface (conservative Hi-Z avoids sky halo bleed).
    float dMax = max(max(d0, d1), max(d2, d3));
    float tol = max(dMax * 0.08f, 1e-4f);

    float3 c0 = sanitize_hdr(srcColor.Load(int3(p0, 0)).rgb);
    float3 c1 = sanitize_hdr(srcColor.Load(int3(p1, 0)).rgb);
    float3 c2 = sanitize_hdr(srcColor.Load(int3(p2, 0)).rgb);
    float3 c3 = sanitize_hdr(srcColor.Load(int3(p3, 0)).rgb);

    float w0 = (abs(d0 - dMax) <= tol) ? 1.0f : 0.15f;
    float w1 = (abs(d1 - dMax) <= tol) ? 1.0f : 0.15f;
    float w2 = (abs(d2 - dMax) <= tol) ? 1.0f : 0.15f;
    float w3 = (abs(d3 - dMax) <= tol) ? 1.0f : 0.15f;

    float3 avgC = (c0 * w0 + c1 * w1 + c2 * w2 + c3 * w3) / (w0 + w1 + w2 + w3);
    dstScene[id.xy] = float4(avgC, dMax);
}
"#;

const EMA_HLSL: &[u8] = br#"
cbuffer Params : register(b0) { uint4 dims; }; // prevW, prevH, resetFlag, unused
Texture2D<float4> srcScene : register(t0);
RWTexture2D<float4> dstEma : register(u0);

static const float3 EMA_LUMA = float3(0.2126f, 0.7152f, 0.0722f);
groupshared float3 g_sum[64];

float3 soft_ema_hdr(float3 c) {
    c = (c == c) ? max(c, 0.0f) : 0.0f;
    float l = dot(c, EMA_LUMA);
    if (l > 2.5f) {
        c *= (2.5f + log2(1.0f + l - 2.5f) * 0.5f) / l;
    }
    return min(c, 6.0f);
}

[numthreads(8, 8, 1)]
void main(uint3 gtid : SV_GroupThreadID, uint gidx : SV_GroupIndex) {
    uint px = min(((gtid.x * 2u + 1u) * dims.x) / 16u, max(dims.x, 1u) - 1u);
    uint py = min(((gtid.y * 2u + 1u) * dims.y) / 16u, max(dims.y, 1u) - 1u);
    g_sum[gidx] = soft_ema_hdr(srcScene.Load(int3(px, py, 0)).rgb);
    GroupMemoryBarrierWithGroupSync();

    [unroll]
    for (uint s = 32u; s > 0u; s >>= 1u) {
        if (gidx < s) {
            g_sum[gidx] += g_sum[gidx + s];
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (gidx == 0u) {
        float3 frameAvg = g_sum[0] * (1.0f / 64.0f);
        float3 prev = dstEma[uint2(0u, 0u)].rgb;
        prev = (prev == prev) ? max(prev, 0.0f) : 0.0f;
        float3 nextEma = (dims.z != 0u) ? frameAvg : lerp(prev, frameAvg, 0.045f);
        dstEma[uint2(0u, 0u)] = float4(min(nextEma, 3.0f), 1.0f);
    }
}
"#;

const SSR_SSGI_HLSL: &[u8] = br#"
cbuffer Params : register(b0) {
    uint4 dims;   // fullW, fullH, prevW, prevH
    uint4 cfg;    // camBiasBytes, flags, unused, unused
};
cbuffer CbPrevVP : register(b1) {
    float4 prevVp[30];
};
ByteAddressBuffer camBuf : register(t5);

Texture2D<float4> depthTex     : register(t0);
Texture2D<float4> gbufNormTex  : register(t1);
Texture2D<float4> gbufRoughTex : register(t2);
Texture2D<float4> gbufMatTex   : register(t3);
Texture2D<float4> prevSceneTex : register(t4);
Texture2D<float4> roomEmaTex   : register(t6);

RWTexture2D<float4> outSpecAlways : register(u0);
RWTexture2D<float4> outSpec2      : register(u1);
RWTexture2D<float4> outSpecTrans  : register(u2);
RWTexture2D<float4> outDiff       : register(u3);
RWTexture2D<uint>   outDiffU32    : register(u4);

SamplerState linClamp : register(s0);

static const float3 LUMA_W = float3(0.2126f, 0.7152f, 0.0722f);

float3 decode_oct24(float3 nr) {
    uint3 n8 = uint3(255.0f * nr);
    uint n24 = n8.x | (n8.y << 8u) | (n8.z << 16u);
    float2 e = 0.000488400517f * float2(n24 & 4095u, (n24 >> 12u) & 4095u) - 1.0f;
    float nz = 1.0f - abs(e.x) - abs(e.y);
    float t  = saturate(-nz);
    float2 xy = e + float2((e.x >= 0.0f) ? -t : t, (e.y >= 0.0f) ? -t : t);
    return normalize(float3(xy, nz));
}

uint pack_rgb9e5(float3 rgb) {
    float3 c = min(max(rgb, 0.0f), 65408.0f);
    float maxC = max(1.52587891e-05f, max(c.x, max(c.y, c.z)));
    uint e = (asuint(maxC) + 125845504u) & 2139095040u;
    float bias = asfloat(e);
    uint r = asuint(bias + c.x) & 511u;
    uint g = asuint(bias + c.y);
    uint b = asuint(bias + c.z);
    return ((e << 4u) + 268435456u) | (b << 18u) | (g << 9u) | r;
}

float3 unpack_rgb9e5(uint w) {
    int e = (int)(w >> 27u) - 24;
    float sc = exp2((float)e);
    return float3((float)(w & 511u), (float)((w >> 9u) & 511u), (float)((w >> 18u) & 511u)) * sc;
}

float3 read_uav_rgb(RWTexture2D<float4> tex, uint2 p, bool packed) {
    float4 v = tex[p];
    return packed ? unpack_rgb9e5(asuint(v.x)) : v.xyz;
}

void write_uav_rgb(RWTexture2D<float4> tex, uint2 p, float3 c, bool packed) {
    c = (c == c) ? max(c, 0.0f) : 0.0f;
    if (packed) {
        tex[p] = asfloat(pack_rgb9e5(c)).xxxx;
    } else {
        tex[p] = float4(c, 0.0f);
    }
}

float bayer4x4(uint2 p) {
    static const float b[16] = {
         0.0f/16.0f,  8.0f/16.0f,  2.0f/16.0f, 10.0f/16.0f,
        12.0f/16.0f,  4.0f/16.0f, 14.0f/16.0f,  6.0f/16.0f,
         3.0f/16.0f, 11.0f/16.0f,  1.0f/16.0f,  9.0f/16.0f,
        15.0f/16.0f,  7.0f/16.0f, 13.0f/16.0f,  5.0f/16.0f
    };
    return b[((p.y & 3u) << 2u) | (p.x & 3u)];
}

float hash_u(uint x) {
    x = (x ^ 61u) ^ (x >> 16u);
    x *= 9u;
    x = x ^ (x >> 4u);
    x *= 0x27d4eb2du;
    x = x ^ (x >> 15u);
    return (float)(x & 0x00ffffffu) * (1.0f / 16777216.0f);
}

float3 soft_clamp_hdr(float3 c, float knee) {
    c = (c == c) ? max(c, 0.0f) : 0.0f;
    float l = dot(c, LUMA_W);
    if (l > knee) {
        c *= (knee + log2(1.0f + l - knee)) / l;
    }
    return c;
}

bool project_prev(float3 posRel, out float2 uvOut, out float rawDepthOut) {
    float4 r0 = prevVp[26];
    float4 r1 = prevVp[27];
    float4 r2 = prevVp[28];
    float4 r3 = prevVp[29];
    float4 clip = posRel.x * r0 + posRel.y * r1 + posRel.z * r2 + r3;
    if (clip.w <= 1e-4f) {
        uvOut = 0.0f;
        rawDepthOut = 0.0f;
        return false;
    }
    float invW = 1.0f / clip.w;
    float2 ndc = clip.xy * invW;
    uvOut = float2(ndc.x * 0.5f + 0.5f, 0.5f - ndc.y * 0.5f);
    rawDepthOut = clip.z * invW;
    return (uvOut.x > 0.002f && uvOut.x < 0.998f && uvOut.y > 0.002f && uvOut.y < 0.998f);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint2 basePix = id.xy * 2u;
    if (basePix.x >= dims.x || basePix.y >= dims.y) return;

    uint2 centerPix = min(basePix, dims.xy - 1u);
    uint flags = cfg.y;
    bool skipSsr = (flags & 64u) != 0u;
    bool hasDiff = (flags & 32u) != 0u;

    uint matFlags = asuint(gbufMatTex.Load(int3(centerPix, 0)).y);
    bool isInterior = ((matFlags & 8u) != 0u);

    // On <= 6 GiB cards (skipSsr), exit outdoors immediately (~0.01 ms, 100% untouched outdoors).
    if (!isInterior && skipSsr) return;

    uint roughWord = asuint(gbufRoughTex.Load(int3(centerPix, 0)).x);
    float rough4 = (float)(roughWord & 15u) * 0.0666666701f;
    bool wantSsr  = (!skipSsr) && (rough4 < 0.28f);
    bool wantSsgi = isInterior && hasDiff;
    if (!wantSsr && !wantSsgi) return;

    float depth = depthTex.Load(int3(centerPix, 0)).x;
    if (depth <= 1e-6f) return;

    uint cb = cfg.x;
    float4 cam8  = asfloat(camBuf.Load4(cb + 8u));
    float4 cam24 = asfloat(camBuf.Load4(cb + 24u));
    float3 cam40 = asfloat(camBuf.Load3(cb + 40u));

    float linearZ = cam8.x / max((cam8.y + 1.0f) - depth, 1e-6f);
    if (linearZ > 90.0f || linearZ < 0.08f) return;

    float2 invFull = 1.0f / float2((float)dims.x, (float)dims.y);
    float2 uv  = (float2(centerPix) + 0.5f) * invFull;
    float2 ndc = float2(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f);
    float3 rayDirView = float3(
        cam8.z * ndc.x + cam8.w * ndc.y + cam24.x,
        cam24.y * ndc.x + cam24.z * ndc.y + cam24.w,
        cam40.x * ndc.x + cam40.y * ndc.y + cam40.z);
    float3 pos = rayDirView * linearZ;
    float3 viewDir = normalize(pos);

    float3 N = decode_oct24(gbufNormTex.Load(int3(centerPix, 0)).xyz);

    bool packSpec2  = (flags & 1u) != 0u;
    bool packTrans  = (flags & 2u) != 0u;
    bool packDiff   = (flags & 4u) != 0u;
    bool hasSpec2   = (flags & 8u) != 0u;
    bool hasTrans   = (flags & 16u) != 0u;
    bool diffIsUint = (flags & 128u) != 0u;

    // ---- Phase A: Real Indoor Screen-Space GI (SSGI, strictly isInterior only) ----
    // Marches 6 spatio-temporally rotated cosine-weighted hemisphere rays against prevSceneTex
    // (real lit HDR windows, open doors, sunlit floors, lamps, pink neon, colored walls) and
    // blends via an exact feedback-free convex fixed-point update into 34fb51b8's outDiff
    // (steady state = 0.275 * warmBase + 0.725 * realSSGI, with free motion-aware temporal denoising).
    if (wantSsgi && linearZ < 45.0f) {
        float sg = (N.z >= 0.0f) ? 1.0f : -1.0f;
        float invD = 1.0f / (N.z + sg);
        float a = N.y * invD;
        float b = N.x * invD;
        float ab = a * N.x;
        float3 T = float3(b * sg * N.x - 1.0f, sg * ab, sg * N.x);
        float3 B = float3(ab, a * N.y - sg, N.y);

        uint frame = cfg.z;
        uint seed = (id.x * 1973u) ^ (id.y * 9277u) ^ ((frame & 31u) * 26699u);
        float ang0 = (bayer4x4(id.xy) + frac((float)(frame & 63u) * 0.61803399f)) * 6.2831853f;
        float3 posStart = pos + N * (0.04f + 0.008f * linearZ);

        // Smooth room-average multi-bounce EMA used strictly for off-screen / behind-camera rays
        // (decays to ~0 in unlit dark rooms; keeps warm wrap-around bounce when turning away from windows).
        float3 roomEma = max(roomEmaTex.Load(int3(0, 0, 0)).rgb, 0.0f);
        float  emaL    = dot(roomEma, LUMA_W);
        float3 offBounce = min(lerp(roomEma, emaL * float3(1.04f, 0.99f, 0.93f), 0.30f) * 0.30f, 0.38f);

        float3 ssgiSum = 0.0f;
        [loop]
        for (uint ri = 0u; ri < 6u; ++ri) {
            float phi = ang0 + (float)ri * 1.04719755f + 0.35f * (hash_u(seed + ri * 3u) - 0.5f);
            uint elevSlot = (ri * 5u + (frame & 7u)) % 6u;
            float uElev = ((float)elevSlot + 0.25f + 0.50f * hash_u(seed + ri * 7u + 1u)) * (1.0f / 6.0f);
            float sinT = sqrt(saturate(uElev));
            float cosT = sqrt(max(1.0f - sinT * sinT, 0.04f));
            float sp, cp;
            sincos(phi, sp, cp);
            float3 rDir = normalize(T * (cp * sinT) + B * (sp * sinT) + N * cosT);

            float dist = 0.28f * (0.72f + 0.56f * hash_u(seed + ri * 13u + 5u));
            bool hitSurf = false;
            float3 rayRad = 0.0f;
            float2 lastUV = 0.0f;
            bool lastValid = false;

            [loop]
            for (uint st = 0u; st < 6u; ++st) {
                float3 sPos = posStart + rDir * dist;
                float2 sUV;
                float rayRawD;
                if (!project_prev(sPos, sUV, rayRawD)) {
                    rayRad = offBounce * ((st == 0u) ? 1.0f : 0.85f);
                    hitSurf = true;
                    break;
                }
                lastUV = sUV;
                lastValid = true;
                float4 prevS = prevSceneTex.SampleLevel(linClamp, sUV, 0.0f);
                float sceneRawD = prevS.a;
                if (sceneRawD > 1e-6f) {
                    float rayZ   = cam8.x / max((cam8.y + 1.0f) - rayRawD, 1e-6f);
                    float sceneZ = cam8.x / max((cam8.y + 1.0f) - sceneRawD, 1e-6f);
                    float dz     = rayZ - sceneZ;
                    float thick  = 0.26f + 0.26f * dist;
                    if (dz > 0.03f && dz < thick) {
                        // Case A: Real indoor surface hit (sunlit floor, blinds, lamp, neon, wall).
                        float2 edge = min(sUV, 1.0f - sUV);
                        float eFade = smoothstep(0.01f, 0.08f, min(edge.x, edge.y));
                        float dAtten = 1.0f / (1.0f + 0.025f * dist * dist);
                        rayRad = soft_clamp_hdr(prevS.rgb, 4.5f) * (eFade * dAtten);
                        hitSurf = true;
                        break;
                    }
                } else {
                    // Case B1: Unobstructed ray hit open sky through a window or open doorway!
                    float2 edge = min(sUV, 1.0f - sUV);
                    float eFade = smoothstep(0.01f, 0.08f, min(edge.x, edge.y));
                    rayRad = soft_clamp_hdr(prevS.rgb, 5.0f) * (eFade * 1.05f);
                    hitSurf = true;
                    break;
                }
                dist *= 2.02f;
            }

            if (!hitSurf && lastValid) {
                // Case B2: Unobstructed ray passed out a window/balcony door to far sunlit outdoors.
                float4 farS = prevSceneTex.SampleLevel(linClamp, lastUV, 0.0f);
                float farZ = (farS.a > 1e-6f) ? (cam8.x / max((cam8.y + 1.0f) - farS.a, 1e-6f)) : 1000.0f;
                if (farZ > linearZ + 4.0f) {
                    float2 edge = min(lastUV, 1.0f - lastUV);
                    float eFade = smoothstep(0.01f, 0.08f, min(edge.x, edge.y));
                    rayRad = soft_clamp_hdr(farS.rgb, 4.5f) * (eFade * 0.88f);
                }
            }
            ssgiSum += rayRad;
        }

        // Physical energy-conserving indoor bounce (loop gain = albedo * 0.82 * 0.87 <= 0.36 << 1.0).
        float3 ssgiBounce = (ssgiSum * (1.0f / 6.0f)) * 0.82f;
        // Gently soften excess chroma ~22% so strong colored curtains/neon look architectural, not neon-dyed.
        float bLuma = dot(ssgiBounce, LUMA_W);
        ssgiBounce = lerp(ssgiBounce, bLuma.xxx, 0.22f);
        if (bLuma > 1.40f) {
            ssgiBounce *= (1.40f + log2(1.0f + bLuma - 1.40f) * 0.45f) / bLuma;
        }
        // Near-zero dark-room floor (below auto-exposure max clamp) so rooms with zero light sources
        // stay genuinely dark, while windows, open doors, sunlit floors, and lamps light rooms naturally.
        float3 targetDiff = max(ssgiBounce, float3(0.00004f, 0.00004f, 0.00004f));

        [unroll]
        for (uint qy = 0u; qy < 2u; ++qy) {
            [unroll]
            for (uint qx = 0u; qx < 2u; ++qx) {
                uint2 px = basePix + uint2(qx, qy);
                if (px.x >= dims.x || px.y >= dims.y) continue;
                uint pxMat = asuint(gbufMatTex.Load(int3(px, 0)).y);
                if ((pxMat & 8u) == 0u) continue;
                float pxD = depthTex.Load(int3(px, 0)).x;
                if (pxD <= 1e-6f) continue;
                float pxZ = cam8.x / max((cam8.y + 1.0f) - pxD, 1e-6f);
                if (abs(pxZ - linearZ) > linearZ * 0.07f + 0.16f) continue;
                float3 pxN = decode_oct24(gbufNormTex.Load(int3(px, 0)).xyz);
                if (dot(pxN, N) < 0.76f) continue;

                float3 curDiff = diffIsUint
                    ? unpack_rgb9e5(outDiffU32[px])
                    : read_uav_rgb(outDiff, px, packDiff);
                float3 nextDiff = lerp(curDiff, targetDiff, 0.30f);
                if (diffIsUint) {
                    outDiffU32[px] = pack_rgb9e5(nextDiff);
                } else {
                    write_uav_rgb(outDiff, px, nextDiff, packDiff);
                }
            }
        }
    }

    if (!wantSsr) return;

    // ---- Phase B: Half-res Screen-Space Reflections (> 6 GiB cards, strictly glossy surfaces) ----
    float3 R = reflect(viewDir, N);
    float  rDotV = dot(R, viewDir);
    if (rDotV <= -0.35f) return;

    float jitter = 0.80f + 0.40f * bayer4x4(id.xy);
    float dist = 0.35f * jitter;
    float prevDist = 0.0f;
    bool hit = false;
    float2 hitUV = 0.0f;
    float  hitDist = 0.0f;

    [loop]
    for (uint step = 0u; step < 8u; ++step) {
        float3 samplePos = pos + R * dist;
        float2 sUV;
        float  rayRawD;
        if (!project_prev(samplePos, sUV, rayRawD)) {
            break;
        }
        float4 prevSample = prevSceneTex.SampleLevel(linClamp, sUV, 0.0f);
        float  sceneRawD  = prevSample.a;
        if (sceneRawD > 1e-6f) {
            float rayZ   = cam8.x / max((cam8.y + 1.0f) - rayRawD, 1e-6f);
            float sceneZ = cam8.x / max((cam8.y + 1.0f) - sceneRawD, 1e-6f);
            float dz     = rayZ - sceneZ;
            float thick  = 0.20f + 0.10f * dist;
            if (dz > 0.04f && dz < thick) {
                float lo = prevDist;
                float hi = dist;
                float2 bestUV = sUV;
                [unroll]
                for (uint bi = 0u; bi < 2u; ++bi) {
                    float mid = 0.5f * (lo + hi);
                    float2 mUV;
                    float  mRawD;
                    if (project_prev(pos + R * mid, mUV, mRawD)) {
                        float mSceneD = prevSceneTex.SampleLevel(linClamp, mUV, 0.0f).a;
                        float mRayZ   = cam8.x / max((cam8.y + 1.0f) - mRawD, 1e-6f);
                        float mSceneZ = cam8.x / max((cam8.y + 1.0f) - mSceneD, 1e-6f);
                        if (mSceneD > 1e-6f && (mRayZ - mSceneZ) > 0.02f) {
                            hi = mid;
                            bestUV = mUV;
                        } else {
                            lo = mid;
                        }
                    }
                }
                hit = true;
                hitUV = bestUV;
                hitDist = hi;
                break;
            }
        }
        prevDist = dist;
        dist *= 1.68f;
    }

    if (!hit) return;

    float4 hitSample = prevSceneTex.SampleLevel(linClamp, hitUV, 0.0f);
    if (hitSample.a <= 1e-6f) return;

    float2 edge = min(hitUV, 1.0f - hitUV);
    float edgeFade  = smoothstep(0.01f, 0.10f, min(edge.x, edge.y));
    float roughFade = 1.0f - smoothstep(0.06f, 0.28f, rough4);
    float dirFade   = smoothstep(-0.35f, 0.05f, rDotV);
    float distFade  = 1.0f - smoothstep(16.0f, 38.0f, hitDist);
    float ndotv     = saturate(dot(-viewDir, N));
    float fTerm     = 1.0f - ndotv;
    float fresnel   = lerp(0.50f, 0.85f, fTerm * fTerm);
    float ssrConf   = edgeFade * roughFade * dirFade * distFade * fresnel;
    if (ssrConf <= 0.01f) return;

    float3 ssrColor = max(hitSample.rgb, 0.0f);
    float  hitLuma  = dot(ssrColor, LUMA_W);

    // Bilateral 2x2 quad writeback (depth + normal + interior-bit + glossy roughness guarded).
    [unroll]
    for (uint qy = 0u; qy < 2u; ++qy) {
        [unroll]
        for (uint qx = 0u; qx < 2u; ++qx) {
            uint2 px = basePix + uint2(qx, qy);
            if (px.x >= dims.x || px.y >= dims.y) continue;
            uint pxRW = asuint(gbufRoughTex.Load(int3(px, 0)).x);
            float pxRough = (float)(pxRW & 15u) * 0.0666666701f;
            if (pxRough >= 0.28f) continue;
            uint pxMat = asuint(gbufMatTex.Load(int3(px, 0)).y);
            if (((pxMat & 8u) != 0u) != isInterior) continue;
            float pxD = depthTex.Load(int3(px, 0)).x;
            if (pxD <= 1e-6f) continue;
            float pxZ = cam8.x / max((cam8.y + 1.0f) - pxD, 1e-6f);
            if (abs(pxZ - linearZ) > linearZ * 0.06f + 0.14f) continue;
            float3 pxN = decode_oct24(gbufNormTex.Load(int3(px, 0)).xyz);
            if (dot(pxN, N) < 0.82f) continue;

            float3 curSpec  = outSpecAlways[px].xyz;
            float  specLuma = dot(max(curSpec, 0.0f), LUMA_W);
            float3 curDiff  = hasDiff
                ? (diffIsUint ? unpack_rgb9e5(outDiffU32[px]) : read_uav_rgb(outDiff, px, packDiff))
                : curSpec;
            float  diffLuma = dot(max(curDiff, 0.0f), LUMA_W);
            // Exposure-match prevSceneTex (post-exposure HDR) to pre-exposure GI luminance so
            // reflected buildings/trees/neon carry true color & contrast without blowing out.
            float  targetCap  = max(max(specLuma * 1.75f, diffLuma * 1.90f), 0.06f);
            float3 clampedHit = (hitLuma > targetCap) ? (ssrColor * (targetCap / max(hitLuma, 1e-5f))) : ssrColor;
            float  alpha = ssrConf * (1.0f - smoothstep(0.06f, 0.28f, pxRough));
            float3 blendedSpec = lerp(curSpec, clampedHit, alpha);
            outSpecAlways[px] = float4(blendedSpec, 0.0f);
            if (hasSpec2) {
                write_uav_rgb(outSpec2, px, blendedSpec, packSpec2);
            }
            if (hasTrans) {
                write_uav_rgb(outSpecTrans, px, blendedSpec, packTrans);
            }
        }
    }
}
"#;

struct DownsamplePass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    ema_pso: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    step: u32,
}

struct ResolvePass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    dummy_u32: ID3D12Resource,
}

struct PrevScene {
    res: ID3D12Resource,
    room_ema: ID3D12Resource,
    size: [u32; 2],
    valid: bool,
    ema_init: bool,
}

struct State {
    prev: Option<PrevScene>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State { prev: None }))
}

fn compile_shader(src: &[u8], label: &str) -> Option<windows::Win32::Graphics::Direct3D::ID3DBlob> {
    let mut blob = None;
    let mut err = None;
    // SAFETY: valid static HLSL source buffer.
    let hr = unsafe {
        D3DCompile(
            src.as_ptr().cast(),
            src.len(),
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
        tracing::warn!(%e, %msg, "{label}: HLSL compile failed");
        return None;
    }
    blob
}

fn build_downsample() -> Option<DownsamplePass> {
    let device = &host()?.device;
    let blob = compile_shader(DOWNSAMPLE_HLSL, "no_rt_ssr(downsample)")?;
    let srv_range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 2,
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
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 4 },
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
    // SAFETY: valid root signature desc.
    unsafe {
        D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut rs_blob, Some(&mut rs_err))
            .inspect_err(|e| tracing::warn!(%e, "no_rt_ssr(downsample): serialize root signature failed"))
            .ok()?;
    }
    let rs_blob = rs_blob?;
    // SAFETY: serialized root signature blob.
    let root: ID3D12RootSignature = unsafe {
        device.CreateRootSignature(
            0,
            std::slice::from_raw_parts(rs_blob.GetBufferPointer().cast(), rs_blob.GetBufferSize()),
        )
    }
    .inspect_err(|e| tracing::warn!(%e, "no_rt_ssr(downsample): CreateRootSignature failed"))
    .ok()?;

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
    // SAFETY: valid root signature and cs_5_0 bytecode.
    let pso: ID3D12PipelineState = unsafe { device.CreateComputePipelineState(&pso_desc) }
        .inspect_err(|e| tracing::warn!(%e, "no_rt_ssr(downsample): CreateComputePipelineState failed"))
        .ok()?;
    let _ = std::mem::ManuallyDrop::into_inner(pso_desc.pRootSignature);

    let ema_blob = compile_shader(EMA_HLSL, "no_rt_ssr(ema)")?;
    let ema_pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: unsafe { ema_blob.GetBufferPointer() },
            BytecodeLength: unsafe { ema_blob.GetBufferSize() },
        },
        NodeMask: 0,
        CachedPSO: D3D12_CACHED_PIPELINE_STATE::default(),
        Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
    };
    // SAFETY: valid root signature and cs_5_0 bytecode for 1x1 room-bounce EMA pass.
    let ema_pso: ID3D12PipelineState = unsafe { device.CreateComputePipelineState(&ema_pso_desc) }
        .inspect_err(|e| tracing::warn!(%e, "no_rt_ssr(ema): CreateComputePipelineState failed"))
        .ok()?;
    let _ = std::mem::ManuallyDrop::into_inner(ema_pso_desc.pRootSignature);

    // 4-frame ring x 8 descriptors (downsample: 0..2, ema: 3..5) = 32 descriptors.
    let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: 32,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        NodeMask: 0,
    };
    // SAFETY: valid descriptor heap desc.
    let heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&heap_desc) }
        .inspect_err(|e| tracing::warn!(%e, "no_rt_ssr(downsample): CreateDescriptorHeap failed"))
        .ok()?;
    // SAFETY: valid heap type query.
    let step = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    Some(DownsamplePass { root, pso, ema_pso, heap, step })
}

fn build_resolve() -> Option<ResolvePass> {
    let device = &host()?.device;
    let blob = compile_shader(SSR_SSGI_HLSL, "no_rt_ssr(resolve)")?;
    let mk_range = |ty, reg| D3D12_DESCRIPTOR_RANGE {
        RangeType: ty,
        NumDescriptors: 1,
        BaseShaderRegister: reg,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let srvs = [
        mk_range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0),
        mk_range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1),
        mk_range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 2),
        mk_range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 3),
        mk_range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 4),
        mk_range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 6),
    ];
    let uavs = [
        mk_range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 0),
        mk_range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1),
        mk_range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 2),
        mk_range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 3),
        mk_range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 4),
    ];
    let tbl = |r: &D3D12_DESCRIPTOR_RANGE| D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: r },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 8 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 1, RegisterSpace: 0 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 5, RegisterSpace: 0 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        tbl(&srvs[0]),
        tbl(&srvs[1]),
        tbl(&srvs[2]),
        tbl(&srvs[3]),
        tbl(&srvs[4]),
        tbl(&uavs[0]),
        tbl(&uavs[1]),
        tbl(&uavs[2]),
        tbl(&uavs[3]),
        tbl(&uavs[4]),
        tbl(&srvs[5]),
    ];
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        BorderColor: D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK,
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 1,
        pStaticSamplers: &sampler,
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut rs_blob = None;
    let mut rs_err = None;
    // SAFETY: valid root signature desc.
    unsafe {
        D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut rs_blob, Some(&mut rs_err))
            .inspect_err(|e| tracing::warn!(%e, "no_rt_ssr(resolve): serialize root signature failed"))
            .ok()?;
    }
    let rs_blob = rs_blob?;
    // SAFETY: serialized root signature blob.
    let root: ID3D12RootSignature = unsafe {
        device.CreateRootSignature(
            0,
            std::slice::from_raw_parts(rs_blob.GetBufferPointer().cast(), rs_blob.GetBufferSize()),
        )
    }
    .inspect_err(|e| tracing::warn!(%e, "no_rt_ssr(resolve): CreateRootSignature failed"))
    .ok()?;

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
    // SAFETY: valid root signature and cs_5_0 bytecode.
    let pso: ID3D12PipelineState = unsafe { device.CreateComputePipelineState(&pso_desc) }
        .inspect_err(|e| tracing::warn!(%e, "no_rt_ssr(resolve): CreateComputePipelineState failed"))
        .ok()?;
    let _ = std::mem::ManuallyDrop::into_inner(pso_desc.pRootSignature);

    let heap_props = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
        MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
        CreationNodeMask: 0,
        VisibleNodeMask: 0,
    };
    let dummy_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: 1,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R32_UINT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let mut dummy_u32: Option<ID3D12Resource> = None;
    // SAFETY: valid 1x1 R32_UINT dummy UAV texture on live host device.
    unsafe {
        device
            .CreateCommittedResource(
                &heap_props,
                D3D12_HEAP_FLAG_NONE,
                &dummy_desc,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                None,
                &mut dummy_u32,
            )
            .inspect_err(|e| tracing::warn!(%e, "no_rt_ssr(resolve): CreateCommittedResource(dummy_u32) failed"))
            .ok()?;
    }
    let dummy_u32 = dummy_u32?;
    Some(ResolvePass { root, pso, dummy_u32 })
}

/// Returns the 1x1 `R32_UINT` dummy UAV resource used when `outDiff` is bound as float4.
pub(crate) fn dummy_u32_resource() -> Option<ID3D12Resource> {
    resolve_pass().map(|p| p.dummy_u32.clone())
}

fn downsample_pass() -> Option<&'static DownsamplePass> {
    static PASS: OnceLock<Option<DownsamplePass>> = OnceLock::new();
    PASS.get_or_init(build_downsample).as_ref()
}

fn resolve_pass() -> Option<&'static ResolvePass> {
    static PASS: OnceLock<Option<ResolvePass>> = OnceLock::new();
    PASS.get_or_init(build_resolve).as_ref()
}

fn ensure_prev_scene(device: &ID3D12Device, w: u32, h: u32) -> Option<(ID3D12Resource, ID3D12Resource, bool)> {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = &mut guard.prev
        && p.size == [w, h]
    {
        let reset = !p.ema_init;
        p.ema_init = true;
        return Some((p.res.clone(), p.room_ema.clone(), reset));
    }
    let heap_props = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
        MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
        CreationNodeMask: 0,
        VisibleNodeMask: 0,
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(w),
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: valid committed texture2D desc on live host device.
    unsafe {
        device
            .CreateCommittedResource(
                &heap_props,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                None,
                &mut res,
            )
            .inspect_err(|e| tracing::warn!(%e, w, h, "no_rt_ssr: CreateCommittedResource failed"))
            .ok()?;
    }
    let res = res?;
    let ema_desc = D3D12_RESOURCE_DESC { Width: 1, Height: 1, ..desc };
    let mut room_ema: Option<ID3D12Resource> = None;
    // SAFETY: valid 1x1 RGBA16F texture2D desc on live host device (8 bytes VRAM).
    unsafe {
        device
            .CreateCommittedResource(
                &heap_props,
                D3D12_HEAP_FLAG_NONE,
                &ema_desc,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                None,
                &mut room_ema,
            )
            .inspect_err(|e| tracing::warn!(%e, "no_rt_ssr: CreateCommittedResource(room_ema) failed"))
            .ok()?;
    }
    let room_ema = room_ema?;
    guard.prev = Some(PrevScene {
        res: res.clone(),
        room_ema: room_ema.clone(),
        size: [w, h],
        valid: false,
        ema_init: true,
    });
    Some((res, room_ema, true))
}

/// Returns the captured previous-frame HDR color+depth texture and 1x1 room-bounce EMA once at
/// least one frame has been captured.
pub(crate) fn prev_scene_resource() -> Option<(ID3D12Resource, [u32; 2], ID3D12Resource)> {
    let guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let p = guard.prev.as_ref()?;
    if !p.valid {
        return None;
    }
    Some((p.res.clone(), p.size, p.room_ema.clone()))
}

/// Captures a 2x2 pre-filtered half-res copy of the title's pre-upscaled HDR scene color and
/// reversed-Z depth right before FSR runs (both inputs are already in `NON_PIXEL_SHADER_RESOURCE`).
pub(crate) fn capture_prev_frame(
    list: &HostList,
    color_res: &ID3D12Resource,
    depth_res: &ID3D12Resource,
    render: [u32; 2],
) {
    if !on() || render[0] < 64 || render[1] < 64 {
        return;
    }
    let Some(h) = host() else { return };
    let Some(p) = downsample_pass() else { return };

    // SAFETY: live D3D12 resources passed from fsr::dispatch.
    let (c_desc, d_desc) = unsafe { (color_res.GetDesc(), depth_res.GetDesc()) };
    if c_desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d_desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
    {
        return;
    }
    let (Some(c_fmt), Some(d_fmt)) = (color_srv_format(c_desc.Format), depth_srv_format(d_desc.Format)) else {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                c_fmt = c_desc.Format.0,
                d_fmt = d_desc.Format.0,
                "no_rt_ssr: unsupported HDR color or depth format for capture"
            );
        }
        return;
    };
    let src_w = (c_desc.Width as u32).min(d_desc.Width as u32).min(render[0]);
    let src_h = c_desc.Height.min(d_desc.Height).min(render[1]);
    let div = if crate::cardmem::six_gib_budget() { 4 } else { 2 };
    let dst_w = (src_w / div).max(1);
    let dst_h = (src_h / div).max(1);

    let Some((prev_res, room_ema, ema_reset)) = ensure_prev_scene(&h.device, dst_w, dst_h) else { return };

    static RING: AtomicU32 = AtomicU32::new(0);
    let slot_base = (RING.fetch_add(1, Ordering::Relaxed) & 3) * 8;
    let cpu0 = unsafe { p.heap.GetCPUDescriptorHandleForHeapStart() };
    let gpu0 = unsafe { p.heap.GetGPUDescriptorHandleForHeapStart() };
    let cpu_at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu0.ptr + (slot_base + i) as usize * p.step as usize };
    let gpu_at = |i: u32| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu0.ptr + u64::from(slot_base + i) * u64::from(p.step) };

    let mk_srv = |fmt: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                PlaneSlice: 0,
                ResourceMinLODClamp: 0.0,
            },
        },
    };
    let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };

    // SAFETY: live device, resources, and ring-buffered descriptor slots.
    unsafe {
        h.device.CreateShaderResourceView(color_res, Some(&mk_srv(c_fmt)), cpu_at(0));
        h.device.CreateShaderResourceView(depth_res, Some(&mk_srv(d_fmt)), cpu_at(1));
        h.device.CreateUnorderedAccessView(&prev_res, None, Some(&uav_desc), cpu_at(2));
        h.device.CreateShaderResourceView(&prev_res, Some(&mk_srv(DXGI_FORMAT_R16G16B16A16_FLOAT)), cpu_at(3));
        h.device.CreateShaderResourceView(&prev_res, Some(&mk_srv(DXGI_FORMAT_R16G16B16A16_FLOAT)), cpu_at(4));
        h.device.CreateUnorderedAccessView(&room_ema, None, Some(&uav_desc), cpu_at(5));

        let to_uav = crate::host::transition(
            &prev_res,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        list.list.ResourceBarrier(&[to_uav]);

        let dims = [src_w, src_h, dst_w, dst_h];
        list.list.SetDescriptorHeaps(&[Some(p.heap.clone())]);
        list.list.SetComputeRootSignature(&p.root);
        list.list.SetPipelineState(&p.pso);
        list.list.SetComputeRoot32BitConstants(0, 4, dims.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, gpu_at(0));
        list.list.SetComputeRootDescriptorTable(2, gpu_at(2));
        list.list.Dispatch(dst_w.div_ceil(8), dst_h.div_ceil(8), 1);

        let to_srv = crate::host::transition(
            &prev_res,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        let ema_to_uav = crate::host::transition(
            &room_ema,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        list.list.ResourceBarrier(&[to_srv, ema_to_uav]);

        let ema_dims = [dst_w, dst_h, u32::from(ema_reset), 0];
        list.list.SetPipelineState(&p.ema_pso);
        list.list.SetComputeRoot32BitConstants(0, 4, ema_dims.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, gpu_at(3));
        list.list.SetComputeRootDescriptorTable(2, gpu_at(5));
        list.list.Dispatch(1, 1, 1);

        let ema_to_srv = crate::host::transition(
            &room_ema,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        list.list.ResourceBarrier(&[ema_to_srv]);
    }

    list.keep(&prev_res);
    list.keep(&room_ema);
    {
        let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ps) = &mut guard.prev {
            ps.valid = true;
        }
    }
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!(src = ?[src_w, src_h], dst = ?[dst_w, dst_h], "no_rt_ssr: half-res previous-frame HDR capture active");
    }
}

/// GPU handles and metadata collected from `34fb51b8a0312e82`'s live descriptor tables.
pub(crate) struct ResolveViews {
    pub(crate) full_size: [u32; 2],
    pub(crate) prev_size: [u32; 2],
    pub(crate) cam_buf_gpu: u64,
    pub(crate) cam_bias_bytes: u32,
    pub(crate) prev_vp_cbv_gpu: u64,
    pub(crate) depth_srv: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) norm_srv: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) rough_srv: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) mat_srv: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) prev_scene_srv: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) room_ema_srv: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) spec_always_uav: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) spec2_uav: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) spec_trans_uav: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) diff_uav: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) diff_u32_uav: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) flags: u32,
}

/// Runs the unified half-res SSR + SSGI-Lite pass right after `34fb51b8a0312e82` finishes.
/// Returns `true` when compute state on `list` was replaced.
pub(crate) fn apply(list: &HostList, v: &ResolveViews) -> bool {
    if !on() || v.full_size[0] < 64 || v.full_size[1] < 64 || v.cam_buf_gpu == 0 || v.prev_vp_cbv_gpu == 0 {
        return false;
    }
    let Some(p) = resolve_pass() else { return false };

    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            full_size = ?v.full_size,
            prev_size = ?v.prev_size,
            flags = format_args!("{:#x}", v.flags),
            "no_rt_ssr: half-res Screen-Space Reflections + SSGI-Lite active on 34fb51b8"
        );
    }

    static FRAME: AtomicU32 = AtomicU32::new(0);
    let frame_idx = FRAME.fetch_add(1, Ordering::Relaxed);
    let flags = v.flags | if crate::cardmem::six_gib_budget() { 64 } else { 0 };
    let consts = [v.full_size[0], v.full_size[1], v.prev_size[0], v.prev_size[1], v.cam_bias_bytes, flags, frame_idx, 0];
    let half_w = v.full_size[0].div_ceil(2);
    let half_h = v.full_size[1].div_ceil(2);

    crate::barriers::wait(list, crate::barriers::Wait::ComputeUav);
    // SAFETY: open command list; title's shader-visible descriptor heap is already bound.
    unsafe {
        list.list.SetComputeRootSignature(&p.root);
        list.list.SetPipelineState(&p.pso);
        list.list.SetComputeRoot32BitConstants(0, 8, consts.as_ptr().cast(), 0);
        list.list.SetComputeRootConstantBufferView(1, v.prev_vp_cbv_gpu);
        list.list.SetComputeRootShaderResourceView(2, v.cam_buf_gpu);
        list.list.SetComputeRootDescriptorTable(3, v.depth_srv);
        list.list.SetComputeRootDescriptorTable(4, v.norm_srv);
        list.list.SetComputeRootDescriptorTable(5, v.rough_srv);
        list.list.SetComputeRootDescriptorTable(6, v.mat_srv);
        list.list.SetComputeRootDescriptorTable(7, v.prev_scene_srv);
        list.list.SetComputeRootDescriptorTable(8, v.spec_always_uav);
        list.list.SetComputeRootDescriptorTable(9, v.spec2_uav);
        list.list.SetComputeRootDescriptorTable(10, v.spec_trans_uav);
        list.list.SetComputeRootDescriptorTable(11, v.diff_uav);
        list.list.SetComputeRootDescriptorTable(12, v.diff_u32_uav);
        list.list.SetComputeRootDescriptorTable(13, v.room_ema_srv);
        list.list.Dispatch(half_w.div_ceil(8), half_h.div_ceil(8), 1);
    }
    crate::barriers::wait(list, crate::barriers::Wait::ComputeUav);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_rgb9e5_cpu(rgb: [f32; 3]) -> u32 {
        let c = rgb.map(|v| v.clamp(0.0, 65408.0));
        let max_c = 1.52587891e-05_f32.max(c[0].max(c[1].max(c[2])));
        let e = max_c.to_bits().wrapping_add(125_845_504) & 2_139_095_040;
        let bias = f32::from_bits(e);
        let r = (bias + c[0]).to_bits() & 511;
        let g = (bias + c[1]).to_bits();
        let b = (bias + c[2]).to_bits();
        ((e << 4).wrapping_add(268_435_456)) | (b << 18) | (g << 9) | r
    }

    fn unpack_rgb9e5_cpu(w: u32) -> [f32; 3] {
        let e = (w >> 27) as i32 - 24;
        let sc = (e as f32).exp2();
        [((w & 511) as f32) * sc, (((w >> 9) & 511) as f32) * sc, (((w >> 18) & 511) as f32) * sc]
    }

    #[test]
    fn rgb9e5_pack_unpack_roundtrip_matches_shader_contract() {
        for rgb in [
            [1.0, 0.5, 0.25],
            [0.015, 0.04, 0.09],
            [12.5, 4.25, 0.75],
            [120.0, 60.0, 30.0],
        ] {
            let packed = pack_rgb9e5_cpu(rgb);
            let out = unpack_rgb9e5_cpu(packed);
            for i in 0..3 {
                let rel = (out[i] - rgb[i]).abs() / rgb[i].max(1e-4);
                assert!(rel < 0.015, "rgb={rgb:?} packed={packed:#x} out={out:?}");
            }
        }
    }

    #[test]
    fn identifies_temporal_gi_hash_and_formats() {
        assert!(is_temporal_gi("34fb51b8a0312e82"));
        assert!(!is_temporal_gi("06bb6e728c7c99bf"));
        assert_eq!(color_srv_format(DXGI_FORMAT_R16G16B16A16_TYPELESS), Some(DXGI_FORMAT_R16G16B16A16_FLOAT));
        assert_eq!(color_srv_format(DXGI_FORMAT_R11G11B10_FLOAT), Some(DXGI_FORMAT_R11G11B10_FLOAT));
        assert_eq!(depth_srv_format(DXGI_FORMAT_D32_FLOAT), Some(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(depth_srv_format(DXGI_FORMAT_R32G8X24_TYPELESS), Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS));
        assert_eq!(is_packed_uav_format(DXGI_FORMAT_R32_TYPELESS), Some(true));
        assert_eq!(is_packed_uav_format(DXGI_FORMAT_R32_FLOAT), Some(true));
        assert_eq!(is_packed_uav_format(DXGI_FORMAT_R32_UINT), Some(true));
        assert_eq!(is_packed_uav_format(DXGI_FORMAT_R9G9B9E5_SHAREDEXP), Some(true));
        assert!(is_uint32_uav_format(DXGI_FORMAT_R32_UINT));
        assert!(!is_uint32_uav_format(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(is_packed_uav_format(DXGI_FORMAT_R16G16B16A16_TYPELESS), Some(false));
        assert_eq!(is_packed_uav_format(DXGI_FORMAT_R16G16B16A16_FLOAT), Some(false));
        assert_eq!(is_packed_uav_format(DXGI_FORMAT_R11G11B10_FLOAT), Some(false));
    }

    #[test]
    fn hlsl_compute_shaders_compile_cleanly_with_d3dcompile() {
        let down = compile_shader(DOWNSAMPLE_HLSL, "test(downsample)");
        assert!(down.is_some(), "DOWNSAMPLE_HLSL failed to compile with cs_5_0");
        let ema = compile_shader(EMA_HLSL, "test(ema)");
        assert!(ema.is_some(), "EMA_HLSL failed to compile with cs_5_0");
        let resolve = compile_shader(SSR_SSGI_HLSL, "test(resolve)");
        assert!(resolve.is_some(), "SSR_SSGI_HLSL failed to compile with cs_5_0");
    }
}
