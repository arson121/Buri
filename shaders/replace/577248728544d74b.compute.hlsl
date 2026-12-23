// 577248728544d74b, compute: CS_ApplyCombinedDeferred (volumetric fog bilateral upsample & composite, 0.286 ms/f on GTX 1660 SUPER).
//
// Interface (matches unpromoted translation 1:1):
// - b0, space0: UserData (8 dwords): ud[1].x = tab0, ud[1].y = tab1
// - s0, space0: Gather sampler (volumetric transmittance alpha)
// - s1, space0: Linear clamp sampler (volumetric buffers & 3D froxels)
// - t252, space1: descriptor table slot lists
// - t253, space1: per-slot raw buffer view byte shifts
// - [numthreads(8, 8, 1)], [WaveSize(32)]
//
// Optimizations vs translated DXIL (2,531 lines, 145 QuadReadLaneAt, LDS barrier + atomic, 64-bit int table math):
// - Native [numthreads(8, 8, 1)] eliminates the LDS wave-ID InterlockedAdd + GroupMemoryBarrierWithGroupSync.
// - Eliminates all 145 redundant QuadReadLaneAt gradient blocks on 1-mip screen-space volumetric buffers -> SampleLevel(..., 0).
// - Eliminates 64-bit integer @code table indexing -> direct static const float2 offset table.
// - Deduplicates the 2x inlined 1,100-line bilateral upsample + 3D froxel fallback + entity fog fade into one path.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

SamplerState samp0 : register(s0, space0);
SamplerState samp1 : register(s1, space0);
ByteAddressBuffer t_tables : register(t252, space1);
ByteAddressBuffer t_shifts : register(t253, space1);

static const uint SHIFT_MAX_SLOT = 2097151u;
static const uint RAW_MAX_OFFSET = 2147483584u;

static const float2 kFallbackOffsets[9] = {
    float2(-1.0f,  1.0f),
    float2( 1.0f,  1.0f),
    float2( 1.0f, -1.0f),
    float2(-1.0f, -1.0f),
    float2(-1.0f,  0.0f),
    float2( 0.0f,  1.0f),
    float2( 1.0f,  0.0f),
    float2( 0.0f, -1.0f),
    float2( 0.0f,  0.0f),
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

[WaveSize(32)]
[numthreads(8, 8, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID)
{
    const uint2 pix = (gid.xy << 3u) + gtid.xy;

    const uint t0 = (ud[1].x >> 5u) << 2u;
    const uint t1 = (ud[1].y >> 5u) << 2u;

    uint frameBase, fogBase, viewBase;
    ByteAddressBuffer bufFrame = open_raw(t0 + 36u, frameBase);
    ByteAddressBuffer bufFog   = open_raw_noshift(t0 + 404u, fogBase);
    ByteAddressBuffer bufView  = open_raw(t1, viewBase);

    const uint2  maskDims  = bufFrame.Load2(frameBase + 900u);
    const float2 fogProjZW = asfloat(bufFog.Load2(fogBase + 424u));
    const float2 invScreen = asfloat(bufView.Load2(viewBase + 76u));

    Texture2D<float4> texDepth0 = ResourceDescriptorHeap[t_tables.Load(t1 + 4u)];
    Texture2D<uint4>  texMaskA  = ResourceDescriptorHeap[t_tables.Load(t0 + 284u)];

    const float depth0 = texDepth0.Load(int3(pix, 0)).x;
    const uint  maskX  = min(maskDims.x - 1u, pix.x);
    const uint  maskY  = min(maskDims.y - 1u, pix.y >> 4u);
    const uint  bitMsk = 1u << (pix.y & 15u);
    const uint  maskA  = texMaskA.Load(int3(maskX, maskY, 0)).x;
    const bool  bitSet = (maskA & bitMsk) != 0u;

    const float2 uv = (float2(pix) + 0.5f) * invScreen;
    const float  linZ0 = fogProjZW.x / ((fogProjZW.y + 1.0f) - depth0);
    const bool   isSky = (depth0 <= 0.0f);

    float3 transmit  = float3(1.0f, 1.0f, 1.0f);
    float3 inscatter = float3(0.0f, 0.0f, 0.0f);

    bool runFog = true;
    if (bitSet)
    {
        const float2 depth2Proj = asfloat(bufView.Load2(viewBase + 8u));
        Texture2D<float4> texDepth1 = ResourceDescriptorHeap[t_tables.Load(t1 + 20u)];
        const float depth1 = texDepth1.Load(int3(pix, 0)).x;
        const float linZ1  = depth2Proj.x / ((depth2Proj.y + 1.0f) - depth1);
        runFog = !(linZ1 > linZ0);
    }

    if (runFog)
    {
        const uint3 volSlots = t_tables.Load3(t1 + 8u);
        Texture2D<float4> texInscatter = ResourceDescriptorHeap[volSlots.x];
        Texture2D<float4> texTransmit  = ResourceDescriptorHeap[volSlots.y];
        Texture2D<float4> texHalfDepth = ResourceDescriptorHeap[volSlots.z];

        const uint frameIdx = bufFrame.Load(frameBase + 1520u);
        const float2 invHalf   = asfloat(bufFog.Load2(fogBase + 432u));
        const float2 jitRange  = asfloat(bufFog.Load2(fogBase + 1264u));
        const float3 jitDepth  = asfloat(bufFog.Load3(fogBase + 1280u));

        const float4 gatherA = texTransmit.GatherAlpha(samp0, uv);
        const float  maxA    = max(max(gatherA.x, gatherA.y), max(gatherA.z, gatherA.w));
        const float  aScale  = mad(asfloat(0xBEAAAAABu), min(3.0f, maxA * 3.0f), 1.0f);
        const float  zT      = saturate(mad(linZ0, jitDepth.y, jitDepth.z));
        const float  jitMag  = mad(mad(jitDepth.x - jitRange.y, zT, jitRange.y - jitRange.x), aScale, jitRange.x);

        Texture2DArray<float4> texBN = ResourceDescriptorHeap[t_tables.Load(t0 + 300u)];
        const uint2 bnCoord = pix & 63u;
        const float bn0 = texBN.Load(int4(bnCoord.x, bnCoord.y, 0, 0)).x;
        const float bn1 = texBN.Load(int4(bnCoord.y, bnCoord.x, 0, 0)).x;
        const float f16 = (float)(frameIdx & 15u);
        const float r0  = min(frac(mad(asfloat(0x3F1E377Au), f16, bn0)), asfloat(0x3F7FFFFFu));
        const float r1  = min(frac(mad(asfloat(0x3F1E377Au), f16, bn1)), asfloat(0x3F7FFFFFu));

        const float2 jit = float2(r0, r1) * jitMag * invHalf;

        float dist = linZ0;
        if (isSky)
        {
            uint camBase;
            ByteAddressBuffer bufCam = open_raw_noshift(t1 + 28u, camBase);
            const float skyR = asfloat(bufFog.Load(fogBase + 2332u));
            const float camZ = asfloat(bufCam.Load(camBase + 200u));

            const float4 v16 = asfloat(bufView.Load4(viewBase + 16u));
            const float2 v32 = asfloat(bufView.Load2(viewBase + 32u));
            const float3 v40 = asfloat(bufView.Load3(viewBase + 40u));

            const float ndcX = mad(uv.x,  2.0f, -1.0f);
            const float ndcY = mad(uv.y, -2.0f,  1.0f);
            const float3 ray = float3(
                mad(v16.x, ndcX, mad(ndcY, v16.y, v16.z)),
                mad(v16.w, ndcX, mad(ndcY, v32.x, v32.y)),
                mad(v40.x, ndcX, mad(ndcY, v40.y, v40.z)));

            const float h    = (skyR + 1.0f) + max(camZ, 0.0f) - camZ;
            const float a    = dot(ray, ray);
            const float b    = 2.0f * h * ray.z;
            const float c    = mad(h, h, -(skyR * skyR));
            const float disc = mad(b, b, (-4.0f * a) * c);
            const float r2   = skyR + skyR;

            if (a != 0.0f && disc >= 0.0f)
            {
                const float sq   = sqrt(disc);
                const float inv2 = 1.0f / (a + a);
                const float n0   = -b - sq;
                const float n1   =  sq - b;
                const float tA   = (n0 == 0.0f) ? 0.0f : (n0 * inv2);
                const float tB   = (n1 == 0.0f) ? 0.0f : (n1 * inv2);
                dist = (tA < 0.0f && tB < 0.0f) ? r2 : min(r2, min(tA, tB));
            }
            else
            {
                dist = r2;
            }
        }

        const float farClip = asfloat(bufView.Load(viewBase + 56u));
        const float2 uv0 = float2(mad(-0.5f, jit.x, uv.x), mad( 0.5f, jit.y, uv.y));
        const float2 uv1 = float2(mad( 0.5f, jit.x, uv.x), mad( 0.5f, jit.y, uv.y));
        const float2 uv2 = float2(mad( 0.5f, jit.x, uv.x), mad(-0.5f, jit.y, uv.y));
        const float2 uv3 = float2(mad(-0.5f, jit.x, uv.x), mad(-0.5f, jit.y, uv.y));

        const float d0 = texHalfDepth.SampleLevel(samp1, uv0, 0.0f).x;
        const float d1 = texHalfDepth.SampleLevel(samp1, uv1, 0.0f).x;
        const float d2 = texHalfDepth.SampleLevel(samp1, uv2, 0.0f).x;
        const float d3 = texHalfDepth.SampleLevel(samp1, uv3, 0.0f).x;

        const bool distFar = (dist > farClip);
        const float e0 = (distFar && (d0 > farClip)) ? 0.0f : abs(d0 - dist);
        const float e1 = (distFar && (d1 > farClip)) ? 0.0f : abs(d1 - dist);
        const float e2 = (distFar && (d2 > farClip)) ? 0.0f : abs(d2 - dist);
        const float e3 = (distFar && (d3 > farClip)) ? 0.0f : abs(d3 - dist);

        const bool ok0 = (e0 / max(1e-5f, d0)) < 0.25f;
        const bool ok1 = (e1 / max(1e-5f, d1)) < 0.25f;
        const bool ok2 = (e2 / max(1e-5f, d2)) < 0.25f;
        const bool ok3 = (e3 / max(1e-5f, d3)) < 0.25f;

        if (ok0 || ok1 || ok2 || ok3)
        {
            float3 accS = 0.0f;
            float3 accT = 0.0f;
            float  cnt  = 0.0f;

            if (ok0)
            {
                accS += texInscatter.SampleLevel(samp1, uv0, 0.0f).rgb;
                accT += texTransmit.SampleLevel(samp1, uv0, 0.0f).rgb;
                cnt  += 1.0f;
            }
            if (ok1)
            {
                accS += texInscatter.SampleLevel(samp1, uv1, 0.0f).rgb;
                accT += texTransmit.SampleLevel(samp1, uv1, 0.0f).rgb;
                cnt  += 1.0f;
            }
            if (ok2)
            {
                accS += texInscatter.SampleLevel(samp1, uv2, 0.0f).rgb;
                accT += texTransmit.SampleLevel(samp1, uv2, 0.0f).rgb;
                cnt  += 1.0f;
            }
            if (ok3)
            {
                accS += texInscatter.SampleLevel(samp1, uv3, 0.0f).rgb;
                accT += texTransmit.SampleLevel(samp1, uv3, 0.0f).rgb;
                cnt  += 1.0f;
            }

            const float invCnt = 1.0f / cnt;
            inscatter = accS * invCnt;
            transmit  = accT * invCnt;
        }
        else
        {
            float3 accS = 0.0f;
            float3 accT = 0.0f;
            float  cnt  = 0.0f;

            [loop]
            for (uint k = 0u; k < 9u; ++k)
            {
                const float2 suv = mad(invHalf, kFallbackOffsets[k], uv);
                const float  sd  = texHalfDepth.SampleLevel(samp1, suv, 0.0f).x;
                if ((abs(sd - dist) / max(1e-5f, sd)) < 0.25f)
                {
                    accS += texInscatter.SampleLevel(samp1, suv, 0.0f).rgb;
                    accT += texTransmit.SampleLevel(samp1, suv, 0.0f).rgb;
                    cnt  += 1.0f;
                    if (cnt == 4.0f)
                    {
                        break;
                    }
                }
            }

            if (cnt > 0.0f)
            {
                const float invCnt = 1.0f / cnt;
                inscatter = accS * invCnt;
                transmit  = accT * invCnt;
            }
            else
            {
                uint expFbBase, froxBase;
                ByteAddressBuffer bufExpFb = open_raw(t0 + 24u, expFbBase);
                ByteAddressBuffer bufFrox  = open_raw(t0 + 32u, froxBase);

                const float  expFb   = asfloat(bufExpFb.Load(expFbBase + 4u));
                const float2 froxLog = asfloat(bufFrox.Load2(froxBase + 592u));
                float sliceZ = 0.0f;
                if (froxLog.x != 0.0f)
                {
                    const float froxRange = asfloat(bufFrox.Load(froxBase + 576u));
                    const float zNorm     = (dist == 0.0f) ? 0.0f : saturate(dist / froxRange);
                    sliceZ = froxLog.x * log2(mad(zNorm, froxLog.y, 1.0f));
                }

                Texture3D<float4> texFroxS = ResourceDescriptorHeap[t_tables.Load(t0 + 312u)];
                Texture3D<float4> texFroxT = ResourceDescriptorHeap[t_tables.Load(t0 + 152u)];
                inscatter = texFroxS.SampleLevel(samp1, float3(uv, sliceZ), 0.0f).rgb * expFb;
                transmit  = texFroxT.SampleLevel(samp1, float3(uv, sliceZ), 0.0f).rgb;
            }
        }

        uint expBase;
        ByteAddressBuffer bufExp = open_raw(t0 + 24u, expBase);
        const float2 expMul = asfloat(bufExp.Load2(expBase));
        inscatter = (inscatter * expMul.x) * expMul.y;

        if (!isSky)
        {
            const float4 entFade = asfloat(bufFog.Load4(fogBase + 2944u));
            if (entFade.x > 0.0f)
            {
                Texture2D<float4> texEnt = ResourceDescriptorHeap[t_tables.Load(t0 + 276u)];
                const float2 entZW = texEnt.Load(int3(pix, 0)).zw;
                const uint entId = ((uint)(255.0f * entZW.y) << 8u) | (uint)(255.0f * entZW.x);
                if (entId != 65535u)
                {
                    uint entABase, flagBBase;
                    ByteAddressBuffer bufEntA  = open_raw(t0 + 64u, entABase);
                    ByteAddressBuffer bufFlagB = open_raw(t0 + 4u, flagBBase);

                    const uint entWord  = bufEntA.Load(clamped_off(entABase, entId * 48u + 12u));
                    const uint flagOff  = ((entWord >> 16u) << 5u) + 4u;
                    const uint flagWord = bufFlagB.Load(min(flagOff + flagBBase, RAW_MAX_OFFSET));
                    if ((flagWord & 32772u) == 4u)
                    {
                        Texture2D<uint4> texMaskB = ResourceDescriptorHeap[t_tables.Load(t0 + 92u)];
                        const uint maskB = texMaskB.Load(int3(maskX, maskY, 0)).x;
                        const bool maskBSet = (maskB & bitMsk) != 0u;
                        if (maskBSet == bitSet)
                        {
                            const float ft   = saturate((linZ0 - entFade.z) / max(1e-4f, entFade.w - entFade.z));
                            const float fw   = mad(entFade.y - 1.0f, ft, 1.0f);
                            const float fade = entFade.x * fw;
                            inscatter *= mad(-fw, entFade.x, 1.0f);
                            transmit   = mad(fade, 1.0f - transmit, transmit);
                        }
                    }
                }
            }
        }
    }

    RWTexture2D<float4> uavScene = ResourceDescriptorHeap[t_tables.Load(t1 + 24u)];
    const float4 dst   = uavScene[pix];
    const float  lumIn = mad(0.0721f, inscatter.b, mad(0.2125f, inscatter.r, 0.7154f * inscatter.g));
    const float  maxT  = max(max(transmit.r, transmit.g), transmit.b);
    uavScene[pix] = float4(mad(dst.rgb, transmit, inscatter), mad(dst.a, maxT, lumIn));
}
