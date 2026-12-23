// 659fe9cae59dbd88, pixel: PS_OctaVsplit (distant octahedral tree/imposter G-buffer pass).
//
// Interface (matches unpromoted translation 1:1):
// - b0, space0: UserData (16 dwords): ud[3].y = udZero, ud[2].x = tabA, ud[2].y = tabB
// - t252, space1: descriptor table slot lists
// - t253, space1: per-slot raw buffer view byte shifts
// - s0, s1, space0: atlas sampler & wind-map sampler
// - ISG1: SV_Position (reg 0, centroid), TEXCOORD1 (reg 1), COLOR1 (reg 2), TEXCOORD2 (reg 3),
//         TEXCOORD3 (reg 4), TEXCOORD4 (reg 5), TEXCOORD5 (reg 6), TEXCOORD6 (reg 7, xyz),
//         TEXCOORD7 (reg 8, nointerp), TEXCOORD8 (reg 9, uint3 nointerp)
// - OSG1: SV_Target0 (float4), SV_Target1 (float4), SV_Target2 (float2), SV_DepthLessEqual (float)
//
// Optimizations vs translated DXIL (1,709 IR lines -> ~340 clean IR lines):
// - Eliminates ~190 redundant legacyF32ToF16 / legacyF16ToF32 bit-packing round-trips.
// - Replaces three software live-quad WQM ballot discard blocks + 4 duplicate discards + dead selects
//   with native SM6.6 early discard (kills empty tree silhouette quads immediately).
// - Replaces 6 QuadReadLaneAt + 12 FP16 packs on wind-map derivatives with native ddx_coarse / ddy_coarse.
// - Hoists fallback normal CBV load (was duplicated 3x) and removes bogus WaveReadLaneFirst on uniform CBV.
// - Drops unused SV_Barycentrics system value.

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

ByteAddressBuffer open_raw_word(uint w, out uint base_off)
{
    bool hi = (w >> 31u) != 0u;
    base_off = hi ? (w << 4u) : t_shifts.Load(min(w, SHIFT_MAX_SLOT) << 2u);
    uint slot = min(hi ? HEAP_VIEW_SLOT : w, NULL_SLOT);
    return ResourceDescriptorHeap[slot];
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

struct ViewSample
{
    float3 rgb;
    float3 normal;
    float  alpha;
    float  depth;
    float  auxZ; // tex2.z -> RT0.w
    float  auxW; // tex2.w -> RT1.z
};

ViewSample sample_octa_view(
    Texture2D<float4> tex0,
    Texture2D<float4> tex1,
    Texture2D<float4> tex2,
    float2 uv,
    float alphaBoost,
    float depthOffset,
    uint tabB)
{
    float3 t0 = tex0.Sample(s0, uv).xyz;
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
        ByteAddressBuffer cbFb = open_cbv_at(tabB, 40u, cbFbBase);
        n = asfloat(cbFb.Load3(cbFbBase + 160u));
    }

    ViewSample vs;
    vs.rgb    = float3(r, g, b);
    vs.normal = n;
    vs.alpha  = saturate(alphaBoost * t0.y);
    vs.depth  = t0.x + depthOffset;
    vs.auxZ   = t2.z;
    vs.auxW   = t2.w;
    return vs;
}

struct PSInput
{
    noperspective centroid float4 svPos  : SV_Position; // reg 0: xyz used
    linear float4                 tc1    : TEXCOORD1;   // reg 1: xyw used (prev clip)
    linear float4                 color1 : COLOR1;      // reg 2: w used
    linear float4                 tc2    : TEXCOORD2;   // reg 3: xyzw (x=viewZ, y=rotAng, zw=windUV)
    linear float4                 tc3    : TEXCOORD3;   // reg 4: view 0 uvStart.xy, uvEnd.zw
    linear float4                 tc4    : TEXCOORD4;   // reg 5: view 1 uvStart.xy, uvEnd.zw
    linear float4                 tc5    : TEXCOORD5;   // reg 6: view 2 uvStart.xy, uvEnd.zw
    linear float3                 tc6    : TEXCOORD6;   // reg 7: depth offsets per view
    nointerpolation float4        tc7    : TEXCOORD7;   // reg 8: weights.xyz, depthScale.w
    nointerpolation uint3         tc8    : TEXCOORD8;   // reg 9: packed cell indices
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
    const uint  udZero = ud[3].y;
    const uint4 ud2    = ud[2u + udZero];
    const uint  tabA   = ud2.x;
    const uint  tabB   = ud2.y;

    const float w0 = inp.tc7.x;
    const float w1 = inp.tc7.y;
    const float w2 = inp.tc7.z;

    uint cbMatBase;
    ByteAddressBuffer cbMat = open_cbv_at(tabB, 44u, cbMatBase);
    uint4 matSlots01 = cbMat.Load4(cbMatBase + 48u);
    uint  matSlot2   = cbMat.Load(cbMatBase + 64u);

    Texture2D<float4> tex0 = ResourceDescriptorHeap[min(matSlots01.z & 0x07ffffffu, TITLE_LIMIT)];
    Texture2D<float4> tex1 = ResourceDescriptorHeap[min(matSlots01.w & 0x07ffffffu, TITLE_LIMIT)];
    Texture2D<float4> tex2 = ResourceDescriptorHeap[min(matSlot2     & 0x07ffffffu, TITLE_LIMIT)];

    // Parallax Iteration 1: coarse biased alpha + depth probes.
    float2 p0_0 = tex0.SampleBias(s0, octa_uv(inp.tc8.x, inp.tc3.xy), mad(1.0f - w0, 3.0f, 1.0f)).xy;
    float2 p1_0 = (w1 > 0.0f) ? tex0.SampleBias(s0, octa_uv(inp.tc8.y, inp.tc4.xy), mad(1.0f - w1, 3.0f, 1.0f)).xy : float2(0.0f, 0.0f);
    float2 p2_0 = (w2 > 0.0f) ? tex0.SampleBias(s0, octa_uv(inp.tc8.z, inp.tc5.xy), mad(1.0f - w2, 3.0f, 1.0f)).xy : float2(0.0f, 0.0f);

    float alphaSum0 = w0 * p0_0.y + w1 * p1_0.y + w2 * p2_0.y;
    if (alphaSum0 == 0.0f)
    {
        discard;
    }

    float dNum0 = w0 * p0_0.y * (0.5f - p0_0.x)
                + w1 * p1_0.y * (0.5f - p1_0.x)
                + w2 * p2_0.y * (0.5f - p2_0.x);
    float eps = asfloat(0x38d1c000u);
    float t1  = clamp(dNum0 * (2.0f * rcp(alphaSum0 + eps)), -1.0f, 1.0f);

    // Parallax Iteration 2: refined probes at t1.
    float2 uv0_1 = lerp(inp.tc3.xy, inp.tc3.zw, t1);
    float2 uv1_1 = lerp(inp.tc4.xy, inp.tc4.zw, t1);
    float2 uv2_1 = lerp(inp.tc5.xy, inp.tc5.zw, t1);

    float2 p0_1 = tex0.SampleBias(s0, octa_uv(inp.tc8.x, uv0_1), 2.0f).xy;
    float2 p1_1 = (w1 > 0.0f) ? tex0.SampleBias(s0, octa_uv(inp.tc8.y, uv1_1), 2.0f).xy : float2(0.0f, 0.0f);
    float2 p2_1 = (w2 > 0.0f) ? tex0.SampleBias(s0, octa_uv(inp.tc8.z, uv2_1), 2.0f).xy : float2(0.0f, 0.0f);

    float alphaSum1 = w0 * p0_1.y + w1 * p1_1.y + w2 * p2_1.y;
    if (alphaSum1 == 0.0f)
    {
        discard;
    }

    float dNum1 = w0 * p0_1.y * (0.5f - p0_1.x)
                + w1 * p1_1.y * (0.5f - p1_1.x)
                + w2 * p2_1.y * (0.5f - p2_1.x);
    float tFinal = clamp((dNum0 + dNum1) * (2.0f * rcp(alphaSum0 + eps + alphaSum1)), -1.0f, 1.0f);

    uint bufB4Base;
    ByteAddressBuffer bufB4 = open_raw_at(tabB, 4u, bufB4Base);
    float alphaBoost = asfloat(bufB4.Load(bufB4Base));

    // Sample view 0 (always active).
    float2 uv0 = octa_uv(inp.tc8.x, lerp(inp.tc3.xy, inp.tc3.zw, tFinal));
    ViewSample v0 = sample_octa_view(tex0, tex1, tex2, uv0, alphaBoost, inp.tc6.x, tabB);

    float3 rgb       = v0.rgb;
    float3 normal    = v0.normal;
    float  alphaAcc  = v0.alpha;
    float  depthAcc  = v0.depth * v0.alpha;
    float  auxZ      = v0.auxZ;
    float  auxW      = v0.auxW;

    // Blend view 1 if weighted.
    if (w1 > 0.0f)
    {
        float2 uv1 = octa_uv(inp.tc8.y, lerp(inp.tc4.xy, inp.tc4.zw, tFinal));
        ViewSample v1 = sample_octa_view(tex0, tex1, tex2, uv1, alphaBoost, inp.tc6.y, tabB);
        rgb      = v0.rgb    * w0 + v1.rgb    * w1;
        normal   = v0.normal * w0 + v1.normal * w1;
        alphaAcc = v0.alpha  * w0 + v1.alpha  * w1;
        depthAcc = (v0.depth * v0.alpha) * w0 + (v1.depth * v1.alpha) * w1;
        auxZ     = v0.auxZ   * w0 + v1.auxZ   * w1;
        auxW     = v0.auxW   * w0 + v1.auxW   * w1;
    }

    // Blend view 2 if weighted.
    if (w2 > 0.0f)
    {
        float2 uv2 = octa_uv(inp.tc8.z, lerp(inp.tc5.xy, inp.tc5.zw, tFinal));
        ViewSample v2 = sample_octa_view(tex0, tex1, tex2, uv2, alphaBoost, inp.tc6.z, tabB);
        rgb      += v2.rgb    * w2;
        normal   += v2.normal * w2;
        alphaAcc += v2.alpha  * w2;
        depthAcc += (v2.depth * v2.alpha) * w2;
        auxZ     += v2.auxZ   * w2;
        auxW     += v2.auxW   * w2;
    }

    // Fog / atmospheric tint + 3x3 Bayer dither fade kill.
    uint bufA220Base;
    ByteAddressBuffer bufA220 = open_raw_at(tabA, 220u, bufA220Base);
    uint frameIdx = bufA220.Load(bufA220Base + 1520u);

    uint cbA760Base;
    ByteAddressBuffer cbA760 = open_cbv_at(tabA, 760u, cbA760Base);
    float4 fogColor = asfloat(cbA760.Load4(cbA760Base + 32u));
    float2 fogRange = asfloat(cbA760.Load2(cbA760Base + 48u));

    uint   invertFade  = bufB4.Load(bufB4Base + 32u);
    float2 alphaParams = asfloat(cbMat.Load2(cbMatBase + 32u));

    float2 fPos = floor(inp.svPos.xy);
    int    cell = (int)mad(9.0f, signed_frac(fPos.y * asfloat(0x3eaaaaabu)),
                           3.0f * signed_frac(fPos.x * asfloat(0x3eaaaaabu)));
    uint   rem  = (frameIdx + (uint)cell) % 9u;
    uint   sh   = ((rem << 2u) + 28u) & 28u;
    float  bayer = (rem != 0u) ? (asfloat(0x3dcccccdu) * (float)((407331666u >> sh) & 15u))
                               : asfloat(0x3f666666u);
    float  fade  = (invertFade != 0u) ? (1.0f - inp.color1.w) : inp.color1.w;
    float  visAlpha = saturate(alphaAcc - alphaParams.x) * (alphaParams.y * 2.0f) * fade;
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

    // Wind perturbation via hardware coarse quad derivatives (replaces 6 QuadReadLaneAt + 12 F16 packs).
    float4 windParams = asfloat(cbMat.Load4(cbMatBase + 16u)); // x=normScale, y=depthScale, w=amp
    uint4  tabB20     = t_tables.Load4(((tabB >> 5u) << 2u) + 20u);

    Texture2D<float4> windTex = ResourceDescriptorHeap[min(tabB20.w, NULL_SLOT)];
    float2 windXY = windTex.SampleLevel(s1, inp.tc2.zw, 0.0f).xy;
    float2 dWind  = ddx_coarse(windXY) + ddy_coarse(windXY);

    float3 finalN;
    finalN.x = mad(dWind.x, windParams.x, rotX);
    finalN.y = mad(dWind.y, windParams.x, rotY);
    finalN.z = normal.z;
    finalN  *= rsqrt(dot(finalN, finalN));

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
    float windMask   = saturate(rt1z * 4.0f);
    float windDepth  = (windXY.x - windXY.y) * windParams.w * windMask;
    float meanDepth  = depthAcc * rcp(alphaAcc + eps);
    float dOffset    = mad(windDepth, windParams.y, meanDepth);
    float zView      = mad(dOffset, inp.tc7.w, inp.tc2.x);

    uint bufB20Base;
    ByteAddressBuffer bufB20 = open_raw_word(tabB20.x, bufB20Base);
    float2 proj   = asfloat(bufB20.Load2(bufB20Base + 8u));
    float2 jitter = asfloat(bufB20.Load2(bufB20Base + 68u));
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
