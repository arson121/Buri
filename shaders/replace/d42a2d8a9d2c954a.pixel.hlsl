// d42a2d8a9d2c954a, pixel: PS_Cable_Deferred (power lines / cables deferred G-buffer pass).
//
// Interface (matches unpromoted translation 1:1):
// - b0, space0: UserData (20 dwords): ud[4].x = udZero, ud[2].x = tabA, ud[2].y = tabB, ud[3].z = matOff
// - t252, space1: descriptor table slot lists
// - t253, space1: per-slot raw buffer view byte shifts
// - s0, space0: linear wrap/clamp sampler
// - ISG1: TEXCOORD0 (reg 0), TEXCOORD1+TEXCOORD5 (reg 1), TEXCOORD2 (reg 2), TEXCOORD3 (reg 3),
//         TEXCOORD8 (reg 4), TEXCOORD4 (reg 5), TEXCOORD6 (reg 6), TEXCOORD7 (reg 7), SV_Position (reg 8)
// - OSG1: SV_Target0..3 (float4), SV_Target4 (float2)
//
// Optimizations vs translated DXIL (757 IR lines -> ~260 clean IR lines):
// - Replaces software live-quad WQM ballot + 5 duplicate discards + 26 dead selects with native SM6.6 discard.
// - Replaces 9 QuadReadLaneAt calls with native ddx_coarse / ddy_coarse Toksvig normal AA.
// - Vectorizes the two adjacent material texture-slot loads into a single Load2.
// - Drops unused SV_Barycentrics system value.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[5];
};

ByteAddressBuffer t_tables : register(t252, space1);
ByteAddressBuffer t_shifts : register(t253, space1);
SamplerState s0 : register(s0, space0);

static const uint SHIFT_MAX_SLOT = 2097151u;
static const uint RAW_MAX_OFFSET = 2147483584u;

uint table_word_raw(uint table_base, uint tbl_off)
{
    return t_tables.Load(((table_base >> 5u) << 2u) + tbl_off);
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

float rdn_frac(float x)
{
    float r = frac(x);
    return (r >= 1.0f) ? asfloat(0x3f7fffffu) : r;
}

float ign_dither(float2 pos, uint seed)
{
    float f = (float)(seed & 63u);
    float px = mad(asfloat(0x40b2d2d8u), f, pos.x);
    float py = mad(asfloat(0x40b2d2d8u), f, pos.y);
    float h = rdn_frac(mad(asfloat(0x3d897143u), px, asfloat(0x3bbf4590u) * py));
    return rdn_frac(asfloat(0x4253ee82u) * h);
}

struct PSInput
{
    linear float4        tc0 : TEXCOORD0;   // reg 0: xyzw (albedo tint.rgb, alpha/dither.w)
    linear float2        tc1 : TEXCOORD1;   // reg 1: xy   (x = invRoughScale/metallic, y = smoothness)
    linear float2        tc5 : TEXCOORD5;   // reg 1: zw   (unused)
    linear float3        tc2 : TEXCOORD2;   // reg 2: xyz  (base normal / binormal)
    linear float3        tc3 : TEXCOORD3;   // reg 3: xyz  (unused)
    linear float3        tc8 : TEXCOORD8;   // reg 4: xyz  (cable tangent axis)
    linear float4        tc4 : TEXCOORD4;   // reg 5: xyzw (blend normal.xyz, weight.w)
    linear float2        tc6 : TEXCOORD6;   // reg 6: xy   (x in [-1,1] radial, y along cable)
    linear float4        tc7 : TEXCOORD7;   // reg 7: xyzw (prev clip xy, w)
    noperspective float4 pos : SV_Position; // reg 8: xyzw (xy used)
};

struct PSOutput
{
    float4 rt0 : SV_Target0;
    float4 rt1 : SV_Target1;
    float4 rt2 : SV_Target2;
    float4 rt3 : SV_Target3;
    float2 rt4 : SV_Target4;
};

PSOutput main(PSInput inp)
{
    const uint  udZero = ud[4].x;
    const uint4 ud2    = ud[2u + udZero];
    const uint4 ud3    = ud[3u + udZero];
    const uint  tabA   = ud2.x;
    const uint  tabB   = ud2.y;
    const uint  matOff = ud3.z;

    uint cbFrameBase;
    ByteAddressBuffer cbFrame = open_raw_at(tabA, 220u, cbFrameBase);
    uint frameIdx = cbFrame.Load(cbFrameBase + 1520u);

    // Interleaved gradient noise dither kill: exit early before trig, texture loads, and TBN.
    float d0 = ign_dither(inp.pos.xy, frameIdx + 9u);
    if (d0 > inp.tc0.w)
    {
        discard;
    }

    // Material texture slots (normal map at matOff, albedo map at matOff + 4).
    uint matBase;
    ByteAddressBuffer matBuf = open_raw_at(tabA, 344u, matBase);
    uint2 texSlots = matBuf.Load2(raw_off(matBase, matOff));

    float2 uv = float2(inp.tc6.x * 0.5f + 0.5f, inp.tc6.y);
    Texture2D<float4> normTex   = ResourceDescriptorHeap[min(texSlots.x & 0x07ffffffu, TITLE_LIMIT)];
    Texture2D<float4> albedoTex = ResourceDescriptorHeap[min(texSlots.y & 0x07ffffffu, TITLE_LIMIT)];

    float2 nmSample  = normTex.Sample(s0, uv).xy;
    float3 albSample = albedoTex.Sample(s0, uv).xyz;

    // Rodrigues rotation of tc2 around axis tc8 by angle 2*pi * round_frac(0.5 * tc6.x).
    float halfU = 0.5f * inp.tc6.x;
    float fracU = halfU - trunc(halfU);
    float ang   = (fracU - round(fracU)) * asfloat(0x40c90fdbu);
    float s, c;
    sincos(ang, s, c);

    float3 v = inp.tc2;
    float3 k = inp.tc8;
    float3 kxv = cross(k, v);
    float  kdv = dot(k, v);
    float3 rot = v * c + kxv * s + k * (kdv * (1.0f - c));
    float3 N0  = -rot * rsqrt(max(dot(rot, rot), asfloat(0x00800000u)));

    // Build orthonormal TBN frame (N0, T0, B0) from rotated cylinder normal and cable axis.
    float3 N = N0 * rsqrt(max(dot(N0, N0), asfloat(0x00800000u)));
    float3 Traw = cross(N0, k);
    float3 T = Traw * rsqrt(max(dot(Traw, Traw), asfloat(0x00800000u)));
    float3 Braw = cross(N0, Traw);
    float3 B = Braw * rsqrt(max(dot(Braw, Braw), asfloat(0x00800000u)));

    // Apply tangent-space normal map.
    float2 nm2 = nmSample * 2.0f - 1.0f;
    float2 nmH = nmSample - 0.5f;
    float  nmZ = sqrt(max(asfloat(0x38d1b717u), 1.0f - dot(nm2, nm2)));
    float3 mappedN = B * nmH.x + T * nmH.y + N * nmZ;
    float3 mappedNnorm = mappedN * rsqrt(dot(mappedN, mappedN));

    // Blend with vertex normal tc4.xyz using tc4.w^2.
    float3 vN = inp.tc4.xyz * rsqrt(max(dot(inp.tc4.xyz, inp.tc4.xyz), asfloat(0x00800000u)));
    float  wBlend = inp.tc4.w * inp.tc4.w;
    float3 blendN = (mappedNnorm + vN) * wBlend - vN;
    float3 worldN = blendN * rsqrt(max(dot(blendN, blendN), asfloat(0x00800000u)));

    // Toksvig normal AA via hardware coarse quad derivatives (replaces 9 QuadReadLaneAt ops).
    float3 dNdx = ddx_coarse(worldN);
    float3 dNdy = ddy_coarse(worldN);
    float  normVar = dot(dNdx, dNdx) + dot(dNdy, dNdy);

    float specScale  = asfloat(cbFrame.Load(cbFrameBase + 1568u));
    float2 lumaRange = asfloat(cbFrame.Load2(cbFrameBase + 1728u));

    uint cbBBase;
    ByteAddressBuffer cbB = open_raw_at(tabB, 8u, cbBBase);
    float2 jitter = asfloat(cbB.Load2(cbBBase + 68u));

    // Albedo & roughness/metallic.
    float  tintScale = max(asfloat(0x3eb33333u), wBlend);
    float3 albedo    = (inp.tc0.xyz * tintScale) * albSample;
    float  maxAlb    = max(albedo.x, max(albedo.y, albedo.z));

    float  denom     = lumaRange.y - lumaRange.x;
    float  invDenom  = rcp(denom);
    if (isinf(invDenom)) invDenom = abs(invDenom);
    float  lumaT     = saturate((maxAlb - lumaRange.x) * invDenom);

    float  invMetal  = saturate(1.0f - inp.tc1.x);
    float3 diffCol   = albedo * invMetal;

    // Roughness with Toksvig variance clamp.
    float  toksvig   = sqrt(min(asfloat(0x3e3851ecu), (asfloat(0x3e22f983u) * normVar) * (specScale + 1.0f)));
    float  smoothOut = saturate(1.0f - ((1.0f - inp.tc1.y * tintScale) + toksvig));

    // Octahedral 12-bit normal encoding packed into 3x 8-bit channels.
    float  invL1     = rcp(abs(worldN.x) + abs(worldN.y) + abs(worldN.z));
    float  nx        = (worldN.x == 0.0f) ? 0.0f : (worldN.x * invL1);
    float  ny        = (worldN.y == 0.0f) ? 0.0f : (worldN.y * invL1);
    float  nzNeg     = saturate((worldN.z == 0.0f) ? 0.0f : (-worldN.z * invL1));
    float  octX      = mad(worldN.x, invL1, (nx >= 0.0f) ? nzNeg : -nzNeg);
    float  octY      = mad(worldN.y, invL1, (ny >= 0.0f) ? nzNeg : -nzNeg);
    uint   qX        = (uint)mad(2047.5f, octX, 2047.5f);
    uint   qY        = (uint)mad(2047.5f, octY, 2047.5f);
    uint   packedN   = (qY << 12u) | qX;

    // Second dither sample for G-buffer RT3.
    float  d1        = ign_dither(inp.pos.xy, frameIdx + 19u);
    float  d1Adj     = mad(d1, asfloat(0x3c008081u), asfloat(0xbb808081u));

    // Specular / reflectance F0 encoding (RT2).
    float  cBase     = mad(asfloat(0xbd23d70au), lumaT, 1.0f);
    float3 cDiff     = mad(asfloat(0xbd23d70au), lumaT, albedo);
    float3 rt2Rgb    = sqrt(1.0f - sqrt(mad(-inp.tc1.x, cDiff, cBase)));

    // Motion vectors (RT4).
    float  invPrevW  = rcp(inp.tc7.w);
    float  prevX     = (inp.tc7.x == 0.0f) ? 0.0f : (inp.tc7.x * invPrevW);
    float  prevY     = (inp.tc7.y == 0.0f) ? 0.0f : (inp.tc7.y * invPrevW);
    float2 motion    = float2(prevX - inp.pos.x, prevY - inp.pos.y) + jitter * 0.5f;

    PSOutput o;
    o.rt0 = float4(diffCol, asfloat(0x3f008081u));
    o.rt1 = float4(
        smoothOut,
        asfloat(0x3b808081u) * (float)(qX & 255u),
        asfloat(0x3b808081u) * (float)((packedN >> 8u) & 255u),
        asfloat(0x3b808081u) * (float)((packedN >> 16u) & 255u));
    o.rt2 = float4(rt2Rgb, 0.5f);
    o.rt3 = float4(saturate(0.5f + d1Adj), saturate(d1Adj), 1.0f, 1.0f);
    o.rt4 = motion;
    return o;
}
