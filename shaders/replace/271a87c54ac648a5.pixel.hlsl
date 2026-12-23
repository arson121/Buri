// 271a87c54ac648a5, pixel: PS_DeferredTextured_edc1bca3 (textured/normal-mapped variant, 0.249 ms/f on GTX 1660 SUPER).
//
// Interface (matches unpromoted translation 1:1, dropping unused SV_Barycentrics):
// - b0, space0: UserData (20 dwords)
// - s0, space0: SamplerComparisonState (PCF rain occlusion)
// - s1, space0: SamplerState (ESM rain occlusion)
// - t252, space1: descriptor table slot lists
// - t253, space1: per-slot raw buffer view byte shifts
// - Inputs: SV_Position, COLOR1, TEXCOORD0, TEXCOORD1, TEXCOORD4, TEXCOORD3, TEXCOORD10, nointerpolation TEXCOORD17
// - Outputs: SV_Target0..3 (float4), SV_Target4 (float2)
//
// Optimizations vs translated DXIL (1,271 lines -> ~285 lines):
// - Native early discard replaces software WQM live_quads ballot, 5 duplicate discards,
//   and ~25 dead selects.
// - Native ddx_coarse/ddy_coarse replaces 9 QuadReadLaneAt calls in Toksvig normal AA.
// - Vectorized sRGB-to-linear tint decode and coalesced buffer loads.
// - Drops unused SV_Barycentrics rasterizer attribute.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[5];
};

SamplerComparisonState sampCmp : register(s0, space0);
SamplerState sampLin : register(s1, space0);
ByteAddressBuffer t_tables : register(t252, space1);
ByteAddressBuffer t_shifts : register(t253, space1);

static const uint SHIFT_MAX_SLOT = 2097151u;
static const uint RAW_MAX_OFFSET = 2147483584u;

struct PSIn
{
    float4 pos  : SV_Position;
    float4 col1 : COLOR1;
    float2 tc0  : TEXCOORD0;
    float3 tc1  : TEXCOORD1;
    float4 tc4  : TEXCOORD4;
    float3 tc3  : TEXCOORD3;
    float4 tc10 : TEXCOORD10;
    nointerpolation float4 tc17 : TEXCOORD17;
};

struct PSOut
{
    float4 rt0 : SV_Target0;
    float4 rt1 : SV_Target1;
    float4 rt2 : SV_Target2;
    float4 rt3 : SV_Target3;
    float2 rt4 : SV_Target4;
};

ByteAddressBuffer open_raw(uint table_byte_off, out uint base_off)
{
    const uint w = t_tables.Load(table_byte_off);
    const bool hi = (w >> 31u) != 0u;
    base_off = hi ? (w << 4u) : t_shifts.Load(min(w, SHIFT_MAX_SLOT) << 2u);
    ByteAddressBuffer buf = ResourceDescriptorHeap[hi ? HEAP_VIEW_SLOT : w];
    return buf;
}

ByteAddressBuffer open_raw_noshift(uint table_byte_off, out uint base_off)
{
    const uint w = t_tables.Load(table_byte_off);
    const bool hi = (w >> 31u) != 0u;
    base_off = hi ? (w << 4u) : 0u;
    ByteAddressBuffer buf = ResourceDescriptorHeap[hi ? HEAP_VIEW_SLOT : w];
    return buf;
}

uint clamped_off(uint base_off, uint off)
{
    return base_off + min(off, RAW_MAX_OFFSET - base_off);
}

float ign_hash(float2 screenPos, uint phase)
{
    const float pf = (float)(phase & 63u);
    const float px = mad(asfloat(0x40B2D2D8u), pf, screenPos.x);
    const float py = mad(asfloat(0x40B2D2D8u), pf, screenPos.y);
    const float h0 = min(frac(mad(asfloat(0x3D897143u), px, asfloat(0x3BBF4590u) * py)), asfloat(0x3F7FFFFFu));
    return min(frac(asfloat(0x4253EE82u) * h0), asfloat(0x3F7FFFFFu));
}

float safe_rcp_posinf(float denom)
{
    const float r = 1.0f / denom;
    return isinf(r) ? abs(r) : r;
}

float srgb_to_linear_ch(float c)
{
    if (c > asfloat(0x3D25AEE6u))
    {
        return exp2(2.4f * log2((c + 0.055f) * asfloat(0x3F72A76Fu)));
    }
    return c * asfloat(0x3D9E8391u);
}

PSOut main(PSIn inp)
{
    const uint baseIdx = ud[4].y;
    const uint4 reg = ud[2u + baseIdx];
    const uint t0 = (reg.x >> 5u) << 2u;
    const uint t1 = (reg.y >> 5u) << 2u;
    const uint t2 = (reg.z >> 5u) << 2u;

    uint frameBase, fadeBase;
    ByteAddressBuffer bufFrame = open_raw(t0 + 220u, frameBase);
    ByteAddressBuffer bufFade  = open_raw(t1, fadeBase);

    const uint frameIdx   = bufFrame.Load(frameBase + 1520u);
    const uint invertFade = bufFade.Load(fadeBase + 32u);

    // Native early discard before texture/material fetches.
    const float ditherFade = ign_hash(inp.pos.xy, frameIdx + 9u);
    const float fadeThresh = (invertFade != 0u) ? (1.0f - inp.tc17.x) : inp.tc17.x;
    if (ditherFade > fadeThresh)
    {
        discard;
    }

    const uint texTableOff = ud[3u + baseIdx].z;

    uint texTabBase, viewBase, wetBase, matBase, camBase;
    ByteAddressBuffer bufTexTab = open_raw(t0 + 344u, texTabBase);
    ByteAddressBuffer bufView   = open_raw(t1 + 20u, viewBase);
    ByteAddressBuffer bufWet    = open_raw(t0 + 200u, wetBase);
    ByteAddressBuffer bufMat    = open_raw_noshift(t2, matBase);
    ByteAddressBuffer bufCam    = open_raw_noshift(t1 + 36u, camBase);

    const uint slotAlbedo = bufTexTab.Load(clamped_off(texTabBase, texTableOff)) & 0x07FFFFFFu;
    const uint slotOrm    = bufTexTab.Load(clamped_off(texTabBase, texTableOff + 4u)) & 0x07FFFFFFu;
    const uint slotMR     = bufTexTab.Load(clamped_off(texTabBase, texTableOff + 12u)) & 0x07FFFFFFu;
    const uint slotNorm   = bufTexTab.Load(clamped_off(texTabBase, texTableOff + 16u)) & 0x07FFFFFFu;

    const float4 v16 = asfloat(bufView.Load4(viewBase + 16u));
    const float2 v32 = asfloat(bufView.Load2(viewBase + 32u));
    const float3 v40 = asfloat(bufView.Load3(viewBase + 40u));
    const float4 v68 = asfloat(bufView.Load4(viewBase + 68u));

    const uint2 wetHdr = bufWet.Load2(wetBase + 532u);
    const uint  wetFlags   = wetHdr.x;
    const float wetUvScale = asfloat(wetHdr.y);

    const float2 m160   = asfloat(bufMat.Load2(matBase + 160u));
    const float3 camPos = asfloat(bufCam.Load3(camBase + 192u));

    const float ndcX = mad(2.0f * inp.pos.x, v68.z, -1.0f);
    const float ndcY = mad(-2.0f * inp.pos.y, v68.w, 1.0f);

    const float3 ray = float3(
        mad(v16.x, ndcX, mad(ndcY, v16.y, v16.z)),
        mad(v16.w, ndcX, mad(ndcY, v32.x, v32.y)),
        mad(v40.x, ndcX, mad(ndcY, v40.y, v40.z))) * inp.pos.w;

    const float3 relPos = inp.tc3 - camPos;

    // Rain / wetness occlusion.
    float rainOcc;
    if ((wetFlags & 1u) != 0u)
    {
        const float4 w172 = asfloat(bufWet.Load4(wetBase + 172u));
        const float2 w188 = asfloat(bufWet.Load2(wetBase + 188u));
        const uint2  p468 = bufWet.Load2(wetBase + 468u);
        const uint   p504 = bufWet.Load(wetBase + 504u);

        const float2 rainUv = float2(mad(w172.x, relPos.x, w172.w), mad(w172.y, relPos.y, w188.x));
        const float  rainZ  = saturate(mad(w172.z, relPos.z, w188.y));

        Texture2D<float4> texRainEsm = ResourceDescriptorHeap[t_tables.Load(t0 + 648u)];
        const float esmZ = texRainEsm.Sample(sampLin, rainUv).x;

        const float zLo = f16tof32(p468.y >> 16u);
        const float zHi = f16tof32(p468.y);
        const float dz  = (rainZ - esmZ) - zLo;
        const float t0z = saturate((dz == 0.0f) ? 0.0f : (dz * safe_rcp_posinf(zHi - zLo)));

        const float kExp = f16tof32(p468.x >> 16u);
        const float eVal = exp2(asfloat(0xBFB8AA3Bu) * t0z * kExp);
        const float eLo  = f16tof32(p504);
        const float eHi  = f16tof32(p468.x);
        const float de   = eVal - eLo;
        rainOcc = saturate((de == 0.0f) ? 0.0f : (de * safe_rcp_posinf(eHi - eLo)));
    }
    else
    {
        const float3 w148 = asfloat(bufWet.Load3(wetBase + 148u));
        const float3 w160 = asfloat(bufWet.Load3(wetBase + 160u));
        const float2 rainUv = float2(mad(w148.x, relPos.x, w160.x), mad(w148.y, relPos.y, w160.y));
        const float  rainZ  = saturate(mad(w148.z, relPos.z, w160.z));

        Texture2D<float4> texRainPcf = ResourceDescriptorHeap[t_tables.Load(t0 + 652u)];
        rainOcc = texRainPcf.SampleCmpLevelZero(sampCmp, rainUv, rainZ);
    }

    // Material texture fetches.
    Texture2D<float4> texNorm   = ResourceDescriptorHeap[slotNorm];
    Texture2D<float4> texOrm    = ResourceDescriptorHeap[slotOrm];
    Texture2D<float4> texMR     = ResourceDescriptorHeap[slotMR];
    Texture2D<float4> texAlbedo = ResourceDescriptorHeap[slotAlbedo];

    SamplerState samp75 = SamplerDescriptorHeap[75];
    SamplerState samp67 = SamplerDescriptorHeap[67];
    SamplerState samp82 = SamplerDescriptorHeap[82];

    const float2 normSample   = texNorm.Sample(samp75, inp.tc0).xy;
    const float2 ormZW        = texOrm.Sample(samp67, inp.tc0).zw;
    const float2 mrSample     = texMR.Sample(samp67, inp.tc0).xy;
    const float3 albedoSample = texAlbedo.Sample(samp82, inp.tc0).rgb;

    const float4 m48    = asfloat(bufMat.Load4(matBase + 48u));
    const float  normStr = asfloat(bufMat.Load(matBase + 124u));
    const float3 tintSrgb = asfloat(bufMat.Load3(matBase + 176u));

    // TBN & world-space perturbed normal.
    const float3 T = inp.tc4.xyz * rsqrt(max(dot(inp.tc4.xyz, inp.tc4.xyz), asfloat(0x00800000u)));
    const float3 Braw = cross(inp.tc1, inp.tc4.xyz) * inp.tc4.w;
    const float3 B = Braw * rsqrt(max(dot(Braw, Braw), asfloat(0x00800000u)));
    const float3 N0 = inp.tc1 * rsqrt(max(dot(inp.tc1, inp.tc1), asfloat(0x00800000u)));

    float2 nXY = mad(normSample, 2.0f, -1.0f);
    const float nZ = sqrt(max(asfloat(0x38D1B717u), 1.0f - dot(nXY, nXY)));
    if (normStr != 1.0f)
    {
        nXY *= normStr;
    }
    const float3 Nraw = T * nXY.x + B * nXY.y + N0 * nZ;
    const float3 N = Nraw * rsqrt(max(dot(Nraw, Nraw), asfloat(0x00800000u)));

    // Vertex color / tint blend.
    const float invOrmW = 1.0f - ormZW.y;
    const float s0 = saturate(mad(-invOrmW, m160.x, 0.5f) * 2.0f);
    const float tintMix = m160.y * (s0 * s0 * mad(-2.0f, s0, 3.0f));
    const float subsurf = saturate(m48.w + saturate(invOrmW - m160.x));

    const float vBase = mad(-invOrmW, m160.x, 1.0f);
    const float s1 = saturate(2.0f * vBase);
    const float vtxMix = mad(m160.y, (s1 * s1 * mad(-2.0f, s1, 3.0f)) - vBase, vBase);

    const float3 tintLin = float3(
        srgb_to_linear_ch(tintSrgb.r),
        srgb_to_linear_ch(tintSrgb.g),
        srgb_to_linear_ch(tintSrgb.b));

    uint objBase;
    ByteAddressBuffer bufObj = open_raw(t1 + 8u, objBase);
    const float wetDisable = asfloat(bufObj.Load(objBase));

    const float3 vtxTint = mad(vtxMix, inp.col1.rgb - 1.0f, 1.0f);
    const float3 albedo  = mad(tintLin - vtxTint, tintMix, vtxTint) * albedoSample;

    // View vector, Fresnel roughness boost, and wetness.
    const float invRayLen = -rsqrt(dot(ray, ray));
    const float3 negV = float3(
        (ray.x == 0.0f) ? 0.0f : (ray.x * invRayLen),
        (ray.y == 0.0f) ? 0.0f : (ray.y * invRayLen),
        (ray.z == 0.0f) ? 0.0f : (ray.z * invRayLen));

    const float fres1 = saturate(1.0f - dot(N, negV));
    const float fres2 = fres1 * fres1;
    const float fres4 = fres2 * fres2;
    const float fres10 = fres4 * fres4 * fres2;
    const float roughBoost = fres10 * mad(m48.y + 1.0f, mrSample.y, -mrSample.y);

    Texture2D<float4> texWetMask = ResourceDescriptorHeap[t_tables.Load(t0 + 392u)];
    SamplerState samp66 = SamplerDescriptorHeap[66];
    const float2 wetUv = float2(mad(wetUvScale, ray.x - camPos.x, 0.5f), mad(wetUvScale, ray.y - camPos.y, 0.5f));
    const float wetSample = texWetMask.SampleLevel(samp66, wetUv, 0.0f).x;

    const uint  w548 = bufWet.Load(wetBase + 548u);
    const float w232 = asfloat(bufWet.Load(wetBase + 232u));
    const uint  w504 = bufWet.Load(wetBase + 504u);

    const float wetClamp = max(min(wetSample, f16tof32(w548)), min(max(wetSample, f16tof32(w548)), f16tof32(w548 >> 16u)));
    const float wetSlope = saturate(asfloat(0x3FC4EC4Fu) * (inp.tc1.z - w232));
    const float wetScale = asfloat(0x3F010101u) - f16tof32(w504 >> 16u);
    const float wetRaw   = (wetDisable <= 0.0f) ? (wetClamp * rainOcc * wetSlope * wetScale) : 0.0f;
    const float wetFade  = saturate(mad(-10.0f, wetRaw, 1.0f));
    const float wetOut   = clamp(mad(-wetFade, m48.x, wetRaw), -1.0f, 1.0f);

    // Distance-modulated cavity / AO.
    const float4 distCurve = asfloat(bufFrame.Load4(frameBase + 312u));
    const float2 distRange = asfloat(bufFrame.Load2(frameBase + 304u));
    const float2 m32zw     = asfloat(bufMat.Load2(matBase + 40u));

    const float distT = saturate((inp.pos.w - distCurve.x) * safe_rcp_posinf(distCurve.y - distCurve.x));
    const float kPowBase = 1.0f - sqrt(abs(distCurve.z));
    const float kPow = (distCurve.z > 0.0f) ? (1.0f / kPowBase) : kPowBase;
    const float kTerm = (distCurve.w - distT) * kPow;
    float curveVal;
    if (distCurve.w > distT)
    {
        const float num = distCurve.w * distT;
        curveVal = (num == 0.0f) ? 0.0f : (num / (kTerm + distT));
    }
    else
    {
        curveVal = mad((1.0f - distCurve.w) * (distT - 1.0f), 1.0f / ((asfloat(0x3F800008u) - distT) - kTerm), 1.0f);
    }
    const float distWeight = mad(distRange.y - distRange.x, saturate(curveVal), distRange.x);
    const float cavity     = distWeight * (m32zw.y + m32zw.x * (ormZW.x + asfloat(0xBEFCFCFDu)));

    const float N0dotV = max(asfloat(0x3E31CEAFu), dot(inp.tc1, negV));
    const float cavDenom = (asfloat(0x40384A12u) * N0dotV) * distRange.y;
    const float cavNorm  = (cavity == 0.0f) ? 0.0f : (cavity / cavDenom);
    const float cavSignedSqrt = asfloat((asuint(cavNorm) & 0x80000000u) | (asuint(sqrt(abs(cavNorm))) & 0x7FFFFFFFu));
    const float cavEnc = saturate(mad(cavSignedSqrt, 0.5f, 0.5f));

    // Quad-uniform subsurface flag (matching original WQM sum over live quad lanes).
    const float sssLive = IsHelperLane() ? 0.0f : subsurf;
    float sssQuadSum = sssLive + QuadReadAcrossX(sssLive);
    sssQuadSum += QuadReadAcrossY(sssQuadSum);
    const bool hasSSS = (sssQuadSum > 0.0f);

    // Toksvig normal AA using native coarse quad derivatives.
    const float tokStr = asfloat(bufMat.Load(matBase + 140u));
    float rough = roughBoost + mrSample.y;
    if (tokStr > 0.0f)
    {
        const float tokScale = asfloat(bufFrame.Load(frameBase + 1568u));
        const float3 dNdx = ddx_coarse(N);
        const float3 dNdy = ddy_coarse(N);
        const float varN = dot(dNdx, dNdx) + dot(dNdy, dNdy);
        const float tok  = min(asfloat(0x3E3851ECu), tokStr * asfloat(0x3E22F983u) * varN * (tokScale + 1.0f));
        rough = saturate(rough + sqrt(tok));
    }

    // Octahedral normal encode (12:12 packed into 3x UNORM8).
    const float invL1 = 1.0f / (abs(N.x) + abs(N.y) + abs(N.z));
    const float negZ  = saturate(-N.z * invL1);
    const float octX  = mad(N.x, invL1, (N.x >= 0.0f) ? negZ : -negZ);
    const float octY  = mad(N.y, invL1, (N.y >= 0.0f) ? negZ : -negZ);
    const uint  ox    = (uint)mad(2047.5f, octX, 2047.5f);
    const uint  oy    = (uint)mad(2047.5f, octY, 2047.5f);
    const uint  oct24 = (oy << 12u) | ox;

    const float2 specRange = asfloat(bufFrame.Load2(frameBase + 1728u));
    const uint   objIds    = bufObj.Load(objBase + 20u);

    const float f0Scale = saturate(mad(m48.z, 0.04f, 0.04f));
    const float maxC    = max(max(albedo.r, albedo.g), albedo.b);
    const float specT   = saturate((maxC - specRange.x) * safe_rcp_posinf(specRange.y - specRange.x));

    const float metal = mrSample.x;
    const float dielecBase = mad(-specT, f0Scale, 1.0f);
    const float3 f0 = mad(-metal, mad(-specT, f0Scale, albedo), dielecBase);
    const float3 f0Enc = sqrt(1.0f - sqrt(f0));

    const float dither = mad(ign_hash(inp.pos.xy, frameIdx + 19u), asfloat(0x3C008081u), asfloat(0xBB808081u));
    const float invPrevW = 1.0f / inp.tc10.w;
    const float2 prevScreen = float2(
        (inp.tc10.x == 0.0f) ? 0.0f : (inp.tc10.x * invPrevW),
        (inp.tc10.y == 0.0f) ? 0.0f : (inp.tc10.y * invPrevW));

    PSOut o;
    o.rt0 = float4(albedo * saturate(1.0f - metal), hasSSS ? asfloat(0x3CA0A0A1u) : 0.0f);
    o.rt1 = float4(
        1.0f - rough,
        (float)(oct24 & 255u) * asfloat(0x3B808081u),
        (float)((oct24 >> 8u) & 255u) * asfloat(0x3B808081u),
        (float)((oct24 >> 16u) & 255u) * asfloat(0x3B808081u));
    o.rt2 = float4(f0Enc, hasSSS ? subsurf : 0.5f);
    o.rt3 = float4(
        saturate(cavEnc + dither),
        saturate(wetOut + dither),
        (float)(objIds & 255u) * asfloat(0x3B808081u),
        (float)((objIds >> 8u) & 255u) * asfloat(0x3B808081u));
    o.rt4 = (prevScreen - inp.pos.xy) + v68.xy * 0.5f;
    return o;
}
