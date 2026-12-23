// 1b76a3859a228436, pixel: PS_DeferredTextured_edc1bca3 (vertex-color variant, 0.287 ms/f on GTX 1660 SUPER).
//
// Interface (matches unpromoted translation 1:1, dropping unused SV_Barycentrics):
// - b0, space0: UserData (20 dwords)
// - s0, space0: SamplerComparisonState (PCF rain occlusion)
// - s1, space0: SamplerState (ESM rain occlusion)
// - t252, space1: descriptor table slot lists
// - t253, space1: per-slot raw buffer view byte shifts
// - Inputs: SV_Position, COLOR1, TEXCOORD1, TEXCOORD3, TEXCOORD10, nointerpolation TEXCOORD17
// - Outputs: SV_Target0..3 (float4), SV_Target4 (float2)
//
// Optimizations vs translated DXIL (939 lines -> ~210 lines):
// - Native early discard replaces software WQM live_quads ballot, 5 duplicate discards,
//   ~22 dead selects, and the dead quad-kill sum check.
// - Native ddx_coarse/ddy_coarse replaces 9 QuadReadLaneAt calls in Toksvig normal AA.
// - Single normal normalization instead of redundant double normalize.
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

struct PSIn
{
    float4 pos  : SV_Position;
    float4 col1 : COLOR1;
    float3 tc1  : TEXCOORD1;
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

    // Native early discard before all remaining buffer & texture loads.
    const float ditherFade = ign_hash(inp.pos.xy, frameIdx + 9u);
    const float fadeThresh = (invertFade != 0u) ? (1.0f - inp.tc17.x) : inp.tc17.x;
    if (ditherFade > fadeThresh)
    {
        discard;
    }

    uint viewBase, wetBase, camBase;
    ByteAddressBuffer bufView = open_raw(t1 + 20u, viewBase);
    ByteAddressBuffer bufWet  = open_raw(t0 + 200u, wetBase);
    ByteAddressBuffer bufCam  = open_raw_noshift(t1 + 36u, camBase);

    const float4 v16 = asfloat(bufView.Load4(viewBase + 16u));
    const float2 v32 = asfloat(bufView.Load2(viewBase + 32u));
    const float3 v40 = asfloat(bufView.Load3(viewBase + 40u));
    const float4 v68 = asfloat(bufView.Load4(viewBase + 68u));

    const uint2 wetHdr = bufWet.Load2(wetBase + 532u);
    const uint  wetFlags   = wetHdr.x;
    const float wetUvScale = asfloat(wetHdr.y);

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

    // Wetness map & parameters.
    Texture2D<float4> texWetMask = ResourceDescriptorHeap[t_tables.Load(t0 + 392u)];
    SamplerState samp66 = SamplerDescriptorHeap[66];
    const float2 wetUv = float2(mad(wetUvScale, ray.x - camPos.x, 0.5f), mad(wetUvScale, ray.y - camPos.y, 0.5f));
    const float wetSample = texWetMask.SampleLevel(samp66, wetUv, 0.0f).x;

    const uint  w504 = bufWet.Load(wetBase + 504u);
    const float w232 = asfloat(bufWet.Load(wetBase + 232u));
    const uint  w548 = bufWet.Load(wetBase + 548u);

    uint objBase, matBase;
    ByteAddressBuffer bufObj = open_raw(t1 + 8u, objBase);
    ByteAddressBuffer bufMat = open_raw_noshift(t2, matBase);

    const float  wetDisable = asfloat(bufObj.Load(objBase));
    const float3 m32yzw = asfloat(bufMat.Load3(matBase + 36u));
    const float2 m48yz  = asfloat(bufMat.Load2(matBase + 52u));
    const float  tokStr = asfloat(bufMat.Load(matBase + 136u));

    const float3 N = inp.tc1 * rsqrt(max(dot(inp.tc1, inp.tc1), asfloat(0x00800000u)));
    const float3 V = ray * rsqrt(max(dot(ray, ray), asfloat(0x00800000u)));

    const float fres1 = saturate(1.0f - dot(N, -V));
    const float fres2 = fres1 * fres1;
    const float fres4 = fres2 * fres2;
    const float fres10 = fres4 * fres4 * fres2;

    const float wetClamp = max(min(wetSample, f16tof32(w548)), min(max(wetSample, f16tof32(w548)), f16tof32(w548 >> 16u)));
    const float wetSlope = saturate(asfloat(0x3FC4EC4Fu) * (inp.tc1.z - w232));
    const float wetScale = asfloat(0x3F010101u) - f16tof32(w504 >> 16u);
    const float wetRaw   = (wetDisable <= 0.0f) ? (wetClamp * rainOcc * wetSlope * wetScale) : 0.0f;
    const float wetFade  = saturate(mad(-10.0f, wetRaw, 1.0f));
    const float wetOut   = clamp(mad(-wetFade, m48yz.x, wetRaw), -1.0f, 1.0f);

    const bool useVtxMR = (m32yzw.x != 0.0f);
    const float baseRough = useVtxMR ? inp.tc17.w : m32yzw.z;
    float rough = mad(fres10, mad(m48yz.y + 1.0f, baseRough, -baseRough), baseRough);

    // Toksvig normal AA using native coarse quad derivatives.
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

    const float3 albedo = inp.col1.rgb;
    const float  maxC   = max(max(albedo.r, albedo.g), albedo.b);
    const float  specT  = saturate((maxC - specRange.x) * safe_rcp_posinf(specRange.y - specRange.x));

    const float metal = useVtxMR ? inp.tc17.z : m32yzw.y;
    const float dielecBase = mad(-0.04f, specT, 1.0f);
    const float3 f0 = mad(-metal, mad(-0.04f, specT, albedo), dielecBase);
    const float3 f0Enc = sqrt(1.0f - sqrt(f0));

    const float dither = mad(ign_hash(inp.pos.xy, frameIdx + 19u), asfloat(0x3C008081u), asfloat(0xBB808081u));
    const float invPrevW = 1.0f / inp.tc10.w;
    const float2 prevScreen = float2(
        (inp.tc10.x == 0.0f) ? 0.0f : (inp.tc10.x * invPrevW),
        (inp.tc10.y == 0.0f) ? 0.0f : (inp.tc10.y * invPrevW));

    PSOut o;
    o.rt0 = float4(albedo * saturate(1.0f - metal), 0.0f);
    o.rt1 = float4(
        1.0f - rough,
        (float)(oct24 & 255u) * asfloat(0x3B808081u),
        (float)((oct24 >> 8u) & 255u) * asfloat(0x3B808081u),
        (float)((oct24 >> 16u) & 255u) * asfloat(0x3B808081u));
    o.rt2 = float4(f0Enc, 0.5f);
    o.rt3 = float4(
        saturate(0.5f + dither),
        saturate(wetOut + dither),
        (float)(objIds & 255u) * asfloat(0x3B808081u),
        (float)((objIds >> 8u) & 255u) * asfloat(0x3B808081u));
    o.rt4 = (prevScreen - inp.pos.xy) + v68.xy * 0.5f;
    return o;
}
