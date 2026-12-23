// 59b1ba494f18c894, pixel: PS_OctaSLODReZ (distant SLOD octahedral tree/imposter G-buffer pass).
//
// Interface (matches unpromoted translation 1:1):
// - b0, space0: UserData (16 dwords): ud[3].w = udZero, ud[2].x = tabA, ud[2].y = tabB
// - t252, space1: descriptor table slot lists
// - t253, space1: per-slot raw buffer view byte shifts
// - s0, s1, space0: atlas sampler & wind-map sampler
// - ISG1: SV_Position (reg 0, centroid), TEXCOORD1 (reg 1), COLOR1 (reg 2), TEXCOORD2 (reg 3),
//         TEXCOORD3 (reg 4), TEXCOORD4 (reg 5), TEXCOORD5 (reg 6), TEXCOORD6 (reg 7, xyz),
//         TEXCOORD7 (reg 8, nointerp), TEXCOORD8 (reg 9, uint3 nointerp), TEXCOORD9 (reg 10, nointerp)
// - OSG1: SV_Target0 (float4), SV_Target1 (float4), SV_Target2 (float2), SV_DepthLessEqual (float)
//
// Optimizations vs translated DXIL (1,885 IR lines -> ~340 clean IR lines):
// - Eliminates ALL THREE 128-iteration WaveActiveBallot/FirstbitLo/WaveReadLaneAt waterfall loops
//   with native SM6.6 NonUniformResourceIndex descriptor heap sampling.
// - Eliminates 222 legacyF32ToF16 / legacyF16ToF32 bit-packing round-trips.
// - Replaces two software live-quad WQM ballot discard blocks + 4 duplicate discards + dead selects
//   with native SM6.6 early discard.
// - Replaces 6 QuadReadLaneAt + 12 FP16 packs on wind-map derivatives with native ddx_coarse / ddy_coarse.
// - Vectorizes 3 scalar atlas-slot loads into a single Load3, hoists fallback normal, and drops SV_Barycentrics.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[4];
};

ByteAddressBuffer t_tables : register(t252, space1);
ByteAddressBuffer t_shifts : register(t253, space1);
SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);

static const uint SHIFT_MAX_SLOT = 2097151u;
static const uint RAW_MAX_OFFSET = 2147483584u;

uint table_word_raw(uint table_base, uint tbl_off)
{
    return t_tables.Load(((table_base >> 5u) << 2u) + tbl_off);
}

ByteAddressBuffer open_cbv_at(uint table_base, uint tbl_off, out uint base_off)
{
    uint w = table_word_raw(table_base, tbl_off);
    bool hi = (w >> 31u) != 0u;
    base_off = hi ? (w << 4u) : 0u;
    uint slot = min(hi ? HEAP_VIEW_SLOT : w, NULL_SLOT);
    return ResourceDescriptorHeap[slot];
}

ByteAddressBuffer open_raw_at(uint table_base, uint tbl_off, out uint base_off)
{
    uint w = table_word_raw(table_base, tbl_off);
    bool hi = (w >> 31u) != 0u;
    base_off = hi ? (w << 4u) : t_shifts.Load(min(w, SHIFT_MAX_SLOT) << 2u);
    uint slot = min(hi ? HEAP_VIEW_SLOT : w, NULL_SLOT);
    return ResourceDescriptorHeap[slot];
}

uint raw_off(uint base_off, uint off)
{
    uint max_add = RAW_MAX_OFFSET - base_off;
    return base_off + min(off, max_add);
}

float2 octa_uv(uint cellIdx, float2 localUV)
{
    float2 cell = float2((float)(cellIdx & 7u), (float)(cellIdx >> 3u));
    return (saturate(localUV) + cell) * 0.125f;
}

float signed_frac(float x)
{
    float f = frac(abs(x));
    if (f >= 1.0f) f = asfloat(0x3f7fffffu);
    return (x >= -x) ? f : -f;
}

struct SlodViewSample
{
    float3 rgb;
    float3 normal;
    float  alpha;
    float  depth;
    float  tintMask; // tex0.w
    float  auxZ;     // tex2.z -> RT0.w
    float  auxW;     // tex2.w -> RT1.z
};

SlodViewSample sample_slod_view(
    Texture2D<float4> tex0,
    Texture2D<float4> tex1,
    Texture2D<float4> tex2,
    float2 uv,
    float alphaBoost,
    float depthOffset,
    uint tabB)
{
    float4 t0 = tex0.Sample(s0, uv);
    float3 t1 = tex1.Sample(s0, uv).xyz;
    float4 t2 = tex2.Sample(s0, uv);

    // Decode YCbCr -> RGB.
    float cb = t2.x + asfloat(0xbf008081u);
    float cr = t2.y + asfloat(0xbf008081u);
    float r  = saturate(mad(cr, asfloat(0x3fb33333u), t0.z));
    float g  = saturate(mad(cr, asfloat(0xbf360419u), mad(cb, asfloat(0xbeaf9db2u), t0.z)));
    float b  = saturate(mad(cb, asfloat(0x3fe1eb85u), t0.z));

    // Decode & normalize normal (fallback to CBV+160 if near-zero).
    float3 nRaw = t1 * 2.0f - 1.0f;
    float  nL1  = abs(nRaw.x) + abs(nRaw.y) + abs(nRaw.z);
    float3 n    = nRaw * rsqrt(max(dot(nRaw, nRaw), asfloat(0x00800000u)));
    if (nL1 < asfloat(0x38d1c000u))
    {
        uint cbFbBase;
        ByteAddressBuffer cbFb = open_cbv_at(tabB, 28u, cbFbBase);
        n = asfloat(cbFb.Load3(cbFbBase + 160u));
    }

    SlodViewSample vs;
    vs.rgb      = float3(r, g, b);
    vs.normal   = n;
    vs.alpha    = saturate(alphaBoost * t0.y);
    vs.depth    = t0.x + depthOffset;
    vs.tintMask = t0.w;
    vs.auxZ     = t2.z;
    vs.auxW     = t2.w;
    return vs;
}

struct PSInput
{
    noperspective centroid float4 svPos  : SV_Position; // reg 0: xyz used
    linear float4                 tc1    : TEXCOORD1;   // reg 1: xyw used (prev clip)
    linear float4                 color1 : COLOR1;      // reg 2: xyzw (rgb=tint, w=fade)
    linear float4                 tc2    : TEXCOORD2;   // reg 3: xyzw (x=viewZ, y=rotAng, zw=windUV)
    linear float4                 tc3    : TEXCOORD3;   // reg 4: view 0 uvStart.xy, uvEnd.zw
    linear float4                 tc4    : TEXCOORD4;   // reg 5: view 1 uvStart.xy, uvEnd.zw
    linear float4                 tc5    : TEXCOORD5;   // reg 6: view 2 uvStart.xy, uvEnd.zw
    linear float3                 tc6    : TEXCOORD6;   // reg 7: depth offsets per view
    nointerpolation float4        tc7    : TEXCOORD7;   // reg 8: weights.xyz, depthScale.w
    nointerpolation uint3         tc8    : TEXCOORD8;   // reg 9: packed cell indices
    nointerpolation float4        tc9    : TEXCOORD9;   // reg 10: x = material/atlas index
};

struct PSOutput
{
    float4 rt0   : SV_Target0;
    float4 rt1   : SV_Target1;
    float2 rt2   : SV_Target2;
    float  depth : SV_DepthLessEqual;
};

PSOutput main(PSInput inp)
{
    const uint  udZero = ud[3].w;
    const uint4 ud2    = ud[2u + udZero];
    const uint  tabA   = ud2.x;
    const uint  tabB   = ud2.y;

    const float w0 = inp.tc7.x;
    const float w1 = inp.tc7.y;
    const float w2 = inp.tc7.z;

    const uint matIdx  = (uint)inp.tc9.x;
    const uint matOff  = matIdx << 6u;
    const uint slotIdx = (uint)(int)(5.0f * inp.tc9.x);

    uint bufA0Base;
    ByteAddressBuffer bufA0 = open_raw_at(tabA, 0u, bufA0Base);
    uint   tintFlag   = bufA0.Load(raw_off(bufA0Base, matOff + 24u));
    float  alphaSub   = asfloat(bufA0.Load(raw_off(bufA0Base, matOff + 36u)));
    float2 alphaWind  = asfloat(bufA0.Load2(raw_off(bufA0Base, matOff + 40u))); // x=alphaScale, y=windAmp

    uint bufA60Base;
    ByteAddressBuffer bufA60 = open_raw_at(tabA, 60u, bufA60Base);
    uint3 slots = bufA60.Load3(raw_off(bufA60Base, slotIdx << 2u));

    Texture2D<float4> tex0 = ResourceDescriptorHeap[NonUniformResourceIndex(min(slots.x & 0x07ffffffu, TITLE_LIMIT))];
    Texture2D<float4> tex1 = ResourceDescriptorHeap[NonUniformResourceIndex(min(slots.y & 0x07ffffffu, TITLE_LIMIT))];
    Texture2D<float4> tex2 = ResourceDescriptorHeap[NonUniformResourceIndex(min(slots.z & 0x07ffffffu, TITLE_LIMIT))];

    // Parallax Iteration 1: coarse biased alpha + depth probes.
    float2 p0_0 = tex0.SampleBias(s0, octa_uv(inp.tc8.x, inp.tc3.xy), mad(1.0f - w0, 3.0f, 1.0f)).xy;
    float2 p1_0 = (w1 > 0.0f) ? tex0.SampleBias(s0, octa_uv(inp.tc8.y, inp.tc4.xy), mad(1.0f - w1, 3.0f, 1.0f)).xy : float2(0.0f, 0.0f);
    float2 p2_0 = (w2 > 0.0f) ? tex0.SampleBias(s0, octa_uv(inp.tc8.z, inp.tc5.xy), mad(1.0f - w2, 3.0f, 1.0f)).xy : float2(0.0f, 0.0f);

    float alphaSum0 = w0 * p0_0.y + w1 * p1_0.y + w2 * p2_0.y;
    if (alphaSum0 == 0.0f)
    {
        discard;
    }

    float eps   = asfloat(0x38d1c000u);
    float dNum0 = w0 * p0_0.y * (0.5f - p0_0.x)
                + w1 * p1_0.y * (0.5f - p1_0.x)
                + w2 * p2_0.y * (0.5f - p2_0.x);
    float tFinal = clamp(dNum0 * (2.0f * rcp(alphaSum0 + eps)), -1.0f, 1.0f);

    uint bufB0Base;
    ByteAddressBuffer bufB0 = open_raw_at(tabB, 0u, bufB0Base);
    float alphaBoost = asfloat(bufB0.Load(bufB0Base));

    // Sample view 0 (always active).
    float2 uv0 = octa_uv(inp.tc8.x, lerp(inp.tc3.xy, inp.tc3.zw, tFinal));
    SlodViewSample v0 = sample_slod_view(tex0, tex1, tex2, uv0, alphaBoost, inp.tc6.x, tabB);

    float3 rgb      = v0.rgb;
    float3 normal   = v0.normal;
    float  alphaAcc = v0.alpha;
    float  depthAcc = v0.depth * v0.alpha;
    float  tintAcc  = v0.tintMask;
    float  auxZ     = v0.auxZ;
    float  auxW     = v0.auxW;

    // Blend view 1 if weighted.
    if (w1 > 0.0f)
    {
        float2 uv1 = octa_uv(inp.tc8.y, lerp(inp.tc4.xy, inp.tc4.zw, tFinal));
        SlodViewSample v1 = sample_slod_view(tex0, tex1, tex2, uv1, alphaBoost, inp.tc6.y, tabB);
        rgb      = v0.rgb      * w0 + v1.rgb      * w1;
        normal   = v0.normal   * w0 + v1.normal   * w1;
        alphaAcc = v0.alpha    * w0 + v1.alpha    * w1;
        depthAcc = (v0.depth * v0.alpha) * w0 + (v1.depth * v1.alpha) * w1;
        tintAcc  = v0.tintMask * w0 + v1.tintMask * w1;
        auxZ     = v0.auxZ     * w0 + v1.auxZ     * w1;
        auxW     = v0.auxW     * w0 + v1.auxW     * w1;
    }

    // Blend view 2 if weighted.
    if (w2 > 0.0f)
    {
        float2 uv2 = octa_uv(inp.tc8.z, lerp(inp.tc5.xy, inp.tc5.zw, tFinal));
        SlodViewSample v2 = sample_slod_view(tex0, tex1, tex2, uv2, alphaBoost, inp.tc6.z, tabB);
        rgb      += v2.rgb      * w2;
        normal   += v2.normal   * w2;
        alphaAcc += v2.alpha    * w2;
        depthAcc += (v2.depth * v2.alpha) * w2;
        tintAcc  += v2.tintMask * w2;
        auxZ     += v2.auxZ     * w2;
        auxW     += v2.auxW     * w2;
    }

    // Fog / atmospheric tint + 3x3 Bayer dither fade kill.
    uint bufA220Base;
    ByteAddressBuffer bufA220 = open_raw_at(tabA, 220u, bufA220Base);
    uint frameIdx = bufA220.Load(bufA220Base + 1520u);

    uint cbA760Base;
    ByteAddressBuffer cbA760 = open_cbv_at(tabA, 760u, cbA760Base);
    float4 fogColor = asfloat(cbA760.Load4(cbA760Base + 32u));
    float2 fogRange = asfloat(cbA760.Load2(cbA760Base + 48u));

    float2 fPos = floor(inp.svPos.xy);
    int    cell = (int)mad(9.0f, signed_frac(fPos.y * asfloat(0x3eaaaaabu)),
                           3.0f * signed_frac(fPos.x * asfloat(0x3eaaaaabu)));
    uint   rem  = (frameIdx + (uint)cell) % 9u;
    uint   sh   = ((rem << 2u) + 28u) & 28u;
    float  bayer = (rem != 0u) ? (asfloat(0x3dcccccdu) * (float)((407331666u >> sh) & 15u))
                               : asfloat(0x3f666666u);
    float  visAlpha = alphaWind.x * (saturate(alphaAcc - alphaSub) * 2.0f) * (1.0f - inp.color1.w);
    if ((1.0f - bayer) > visAlpha)
    {
        discard;
    }

    float fogT = saturate((inp.tc2.x - fogRange.x) * fogRange.y);
    rgb *= mad(fogColor.xyz - 1.0f, fogT, 1.0f);
    float rt1z = mad(fogColor.w, fogT, auxW);

    // Rotate imposter normal around Z by tc2.y.
    float rotTurns = inp.tc2.y * asfloat(0x3e22f983u);
    float rotFrac  = rotTurns - trunc(rotTurns);
    float rotAng   = (rotFrac - round(rotFrac)) * asfloat(0x40c90fdbu);
    float sR, cR;
    sincos(rotAng, sR, cR);
    float rotY = mad(normal.x, sR,  normal.y * cR);
    float rotX = mad(normal.x, cR, -normal.y * sR);

    float3 finalN = float3(rotX, rotY, normal.z);
    float  dOffset = depthAcc * rcp(alphaAcc + eps);

    // Optional wind perturbation when windAmp > 0.
    if (alphaWind.y > 0.0f)
    {
        float2 windScale = asfloat(bufA0.Load2(raw_off(bufA0Base, matOff + 48u))); // x=depthScale, y=normScale
        uint   windSlot  = table_word_raw(tabB, 24u);
        Texture2D<float4> windTex = ResourceDescriptorHeap[min(windSlot, NULL_SLOT)];
        float2 windXY = windTex.SampleLevel(s1, inp.tc2.zw, 0.0f).xy;
        float2 dWind  = ddx_coarse(windXY) + ddy_coarse(windXY);

        finalN.x = mad(dWind.x, windScale.y, rotX);
        finalN.y = mad(dWind.y, windScale.y, rotY);
        finalN  *= rsqrt(max(dot(finalN, finalN), asfloat(0x00800000u)));

        float windMask = saturate(rt1z * 4.0f);
        float windDepth = (windXY.x - windXY.y) * alphaWind.y * windMask;
        dOffset = mad(windDepth, windScale.x, dOffset);
    }

    // Optional foliage color tinting when top byte of tintFlag is non-zero.
    if (tintFlag > 0x00ffffffu)
    {
        float luma = dot(rgb, float3(asfloat(0x3e59999au), asfloat(0x3f372474u), asfloat(0x3d93a92au)));
        rgb = mad(luma * inp.color1.xyz - rgb, tintAcc, rgb);
    }

    // Octahedral normal encode.
    float invL1 = rcp(abs(finalN.x) + abs(finalN.y) + abs(finalN.z));
    float ox = finalN.x * invL1;
    float oy = finalN.y * invL1;
    if (finalN.z <= 0.0f)
    {
        float nxFold = (1.0f - abs(oy)) * ((ox >= 0.0f) ? 1.0f : -1.0f);
        float nyFold = (1.0f - abs(ox)) * ((oy >= 0.0f) ? 1.0f : -1.0f);
        ox = nxFold;
        oy = nyFold;
    }

    // Reconstructed depth & motion vectors.
    float zView = mad(dOffset, inp.tc7.w, inp.tc2.x);

    uint bufB16Base;
    ByteAddressBuffer bufB16 = open_raw_at(tabB, 16u, bufB16Base);
    float2 proj   = asfloat(bufB16.Load2(bufB16Base + 8u));
    float2 jitter = asfloat(bufB16.Load2(bufB16Base + 68u));
    float  depthScale = asfloat(bufA220.Load(bufA220Base + 1324u));

    float  zClip  = depthScale * mad(-proj.x, rcp(zView), proj.y + 1.0f);
    float  outZ   = min(zClip, inp.svPos.z);

    float  invPrevW = rcp(inp.tc1.w);
    float2 motion   = mad(jitter, 0.5f, inp.tc1.xy * invPrevW - inp.svPos.xy);

    PSOutput o;
    o.rt0   = float4(rgb, auxZ);
    o.rt1   = float4(ox * 0.5f + 0.5f, oy * 0.5f + 0.5f, rt1z, 0.0f);
    o.rt2   = motion;
    o.depth = outZ;
    return o;
}
