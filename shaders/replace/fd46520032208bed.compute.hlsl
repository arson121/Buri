// fd46520032208bed, compute: CS_ComputeLuminanceBilateralGrid (0.330 ms/f on GTX 1660 SUPER).
//
// Interface (matches unpromoted translation 1:1):
// - b0, space0: UserData (8 dwords): ud[1].x = tab0 (exposure), ud[1].y = tab1 (LUT/scene/overlay/UAV/params)
// - s0, space0: linear clamp sampler
// - t252, space1: descriptor table slot lists
// - t253, space1: per-slot raw buffer view byte shifts
// - [numthreads(64, 1, 1)], [WaveSize(32)]
//
// Optimizations vs translated DXIL (1,041 lines, 19 static barriers = 147 dynamic barriers/group,
// 8,192 LDS atomics/group):
// - Eliminates all 16 redundant LDS-zero barriers and all 128 in-loop barriers -> 1 single
//   GroupMemoryBarrierWithGroupSync() between the pixel loop and the 32-thread reduction.
// - Eliminates all 8,192/group InterlockedAdd ops on thread-private LDS slices -> plain +=.
// - Hoists invariant LUT texel loads (2,0) & (3,0), exposure buffer load, log2(min/max), and
//   72 color-grade setup ALU ops completely out of the 8x8 pixel loop (and gradeY into outer dy loop).
// - Replaces 384 float unpack/select/mad reduction ops per bin with 32-way bank-conflict-free
//   exact uint accumulation + single float conversion.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

SamplerState samp0 : register(s0, space0);
ByteAddressBuffer t_tables : register(t252, space1);
ByteAddressBuffer t_shifts : register(t253, space1);

static const uint SHIFT_MAX_SLOT = 2097151u;

groupshared uint g_lds[2048];

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 gid : SV_GroupID, uint flatTid : SV_GroupIndex)
{
    const uint tab0 = (ud[1].x >> 5u) << 2u;
    const uint tab1 = (ud[1].y >> 5u) << 2u;

    const uint3 texSlots = t_tables.Load3(tab1);
    Texture2D<float4> texLut     = ResourceDescriptorHeap[texSlots.x];
    Texture2D<float4> texScene   = ResourceDescriptorHeap[texSlots.y];
    Texture2D<float4> texOverlay = ResourceDescriptorHeap[texSlots.z];

    // Exposure raw buffer (tab0 + 16, with shift table).
    const uint expWord = t_tables.Load(tab0 + 16u);
    const bool expHi = (expWord >> 31u) != 0u;
    ByteAddressBuffer expBuf = ResourceDescriptorHeap[expHi ? HEAP_VIEW_SLOT : expWord];
    const uint expBase = expHi ? (expWord << 4u) : t_shifts.Load(min(expWord, SHIFT_MAX_SLOT) << 2u);
    const float expScale = asfloat(expBuf.Load(expBase));

    // Parameter raw buffer (tab1 + 16, inline shift only).
    const uint cbWord = t_tables.Load(tab1 + 16u);
    const bool cbHi = (cbWord >> 31u) != 0u;
    ByteAddressBuffer cbBuf = ResourceDescriptorHeap[cbHi ? HEAP_VIEW_SLOT : cbWord];
    const uint cbBase = cbHi ? (cbWord << 4u) : 0u;

    // Load all dispatch-invariant parameters once.
    const float2 c0   = asfloat(cbBuf.Load2(cbBase + 0u));
    const float4 c16  = asfloat(cbBuf.Load4(cbBase + 16u));
    const float  c32w = asfloat(cbBuf.Load(cbBase + 44u));
    const float4 c48  = asfloat(cbBuf.Load4(cbBase + 48u));
    const float4 c64  = asfloat(cbBuf.Load4(cbBase + 64u));
    const float4 c80  = asfloat(cbBuf.Load4(cbBase + 80u));
    const float4 c96  = asfloat(cbBuf.Load4(cbBase + 96u));
    const float4 c112 = asfloat(cbBuf.Load4(cbBase + 112u));
    const float4 c128 = asfloat(cbBuf.Load4(cbBase + 128u));
    const float4 c144 = asfloat(cbBuf.Load4(cbBase + 144u));
    const float4 c160 = asfloat(cbBuf.Load4(cbBase + 160u));
    const float4 c176 = asfloat(cbBuf.Load4(cbBase + 176u));
    const float4 c192 = asfloat(cbBuf.Load4(cbBase + 192u));
    const float4 c208 = asfloat(cbBuf.Load4(cbBase + 208u));
    const float  c224 = asfloat(cbBuf.Load(cbBase + 224u));
    const uint4  c240u = cbBuf.Load4(cbBase + 240u);

    const float invW = asfloat(c240u.x);
    const float invH = asfloat(c240u.y);
    const uint  width  = c240u.z;
    const uint  height = c240u.w;

    const bool bEnableOverlay  = (asuint(c0.x) != 0u);
    const bool bEnableVignette = (asuint(c32w) != 0u);

    // Load all 3 invariant LUT texels once (originally tex(2,0) & tex(3,0) were loaded 64x per thread).
    const float2 lumBounds = texLut.Load(int3(4, 0, 0)).yz;
    const float3 lut2      = texLut.Load(int3(2, 0, 0)).xyz;
    const float3 lut3      = texLut.Load(int3(3, 0, 0)).xyz;

    const float minLum   = lumBounds.x;
    const float maxLum   = lumBounds.y;
    const float logMin   = log2(minLum + 1e-8f);
    const float logMax   = log2(maxLum + 1e-8f);
    const float logRange = max(1e-8f, logMax - logMin);
    const float invRange = 1.0f / logRange;

    // Precompute dispatch-invariant 2D color-grade basis vectors (hoisted out of 8x8 loop).
    const float3 A_rgb = max(c224, mad(c128.z, lut2.x, c80.xyz));
    const float3 B_rgb = max(c224, mad(c144.x, lut2.z, c112.xyz));
    const float3 C_rgb = max(c224, mad(c128.w, lut2.y, c96.xyz));
    const float3 M1    = mad(c208.z, mad(B_rgb + A_rgb, 0.5f, -C_rgb), C_rgb);
    const float3 d1_lo = M1 - A_rgb;
    const float3 d1_hi = B_rgb - M1;

    const float3 D_rgb = max(c224, mad(c192.w, lut3.x, c144.yzw));
    const float3 E_rgb = max(c224, mad(c208.y, lut3.z, c176.yzw));
    const float3 F_rgb = max(c224, mad(c208.x, lut3.y, c160.yzw));
    const float3 M2    = mad(c208.w, mad(E_rgb + D_rgb, 0.5f, -F_rgb), F_rgb);
    const float3 d2_lo = M2 - D_rgb;
    const float3 d2_hi = E_rgb - M2;

    // Thread mapping: 8x8 spatial tile striding by 8 across a 64x64 pixel block.
    const uint lx = flatTid & 7u;
    const uint ly = (flatTid >> 3u) & 7u;
    const uint sliceBase = ((lx << 3u) + ly) << 5u;

    // Zero thread-private 32-bin histogram slice (no barrier needed: slices are disjoint).
    [unroll]
    for (uint z = 0u; z < 32u; ++z)
    {
        g_lds[sliceBase + z] = 0u;
    }

    const uint baseX = (gid.x << 6u) + lx;
    const uint baseY = (gid.y << 6u) + ly;

    for (uint dy = 0u; dy < 64u; dy += 8u)
    {
        const uint py = baseY + dy;
        if (py >= height)
        {
            break;
        }

        const float pyf   = (float)py + 0.5f;
        const float v     = invH * pyf;
        const float v_p   = saturate(mad(invH, pyf, -c96.w));
        const float v_vig = mad(invH, pyf, -c16.y);
        const float v_lo  = saturate(c80.w + saturate(c128.y * v));
        const float v_hi  = saturate(saturate(c128.x * v_p) - c112.w);

        // Vertical color-grade curve depends only on py -> hoisted out of inner dx loop.
        const float3 gY_lo  = mad(d1_lo, v_lo, A_rgb);
        const float3 gY_hi  = mad(d1_hi, v_hi, M1);
        const float3 gradeY = mad(gY_hi - gY_lo, v, gY_lo);

        for (uint dx = 0u; dx < 64u; dx += 8u)
        {
            const uint px = baseX + dx;
            if (px >= width)
            {
                break;
            }

            const float pxf  = (float)px + 0.5f;
            const float u    = invW * pxf;
            const float u_p  = saturate(mad(invW, pxf, -c176.x));
            const float u_hi = saturate(saturate(c192.y * u_p) - c192.x);
            const float u_lo = saturate(c160.x + saturate(c192.z * u));

            const float3 gX_lo  = mad(d2_lo, u_lo, D_rgb);
            const float3 gX_hi  = mad(d2_hi, u_hi, M2);
            const float3 gradeX = mad(gX_hi - gX_lo, u, gX_lo);

            const float3 scene = texScene.SampleLevel(samp0, float2(u, v), 0.0f).rgb;
            float3 col = scene * gradeY * gradeX;

            if (bEnableOverlay)
            {
                float vig = 0.0f;
                if (bEnableVignette)
                {
                    const float du = u - c16.x;
                    const float r1 = c16.w * mad(c48.w, v_vig, c48.z * du);
                    const float r0 = c16.z * mad(c48.y, v_vig, c48.x * du);
                    const float d  = max(0.0f, c64.w * mad(r0, r0, mad(r1, r1, -c64.x)));
                    float v0;
                    if (d < 1.0f)
                    {
                        v0 = 1.0f - exp2(-10.0f * d);
                    }
                    else
                    {
                        const float tail = ((d - 1.0f) > 0.0f) ? exp2(10.0f * (d - 2.0f)) : 0.0f;
                        v0 = tail + asfloat(0x3F7F8034u);
                    }
                    vig = c32w * v0;
                }

                const float3 ov = texOverlay.SampleLevel(samp0, float2(u, v), 0.0f).rgb;
                const float blend = saturate(mad(saturate(vig), c0.y, c0.x));
                col = mad(ov - col, blend, col);
            }

            const float3 expCol = col * expScale;
            const float lum = mad(0.0721f, expCol.b, mad(0.2125f, expCol.r, 0.7154f * expCol.g));
            const float clampedLum = min(max(minLum, lum), maxLum);
            const float t = (log2(clampedLum + 1e-8f) - logMin) * invRange;

            const float binF = 31.0f * saturate(t);
            const float f = min(frac(binF), asfloat(0x3F7FFFFFu));
            const float w0 = 1.0f - f;
            const float t512 = 512.0f * t;

            const uint bin0 = min(31u, (uint)binF);
            const uint bin1 = min(31u, bin0 + 1u);

            const uint pack0 = ((uint)(t512 * w0) << 16u) | ((uint)(512.0f * w0) & 0xFFFFu);
            const uint pack1 = ((uint)(t512 * f)  << 16u) | ((uint)(512.0f * f)  & 0xFFFFu);

            // Thread-private slice: plain += replaces InterlockedAdd with zero contention.
            g_lds[sliceBase + bin0] += pack0;
            g_lds[sliceBase + bin1] += pack1;
        }
    }

    // Single Wave32-safe barrier before the first 32 threads reduce across all 64 slices.
    GroupMemoryBarrierWithGroupSync();

    if (flatTid < 32u)
    {
        uint sumWu = 0u;
        uint sumLu = 0u;

        // 32-way bank-conflict-free reduction across all 64 thread slices for bin == flatTid.
        for (uint s = 0u; s < 64u; ++s)
        {
            const uint v = g_lds[(s << 5u) + flatTid];
            sumWu += (v & 0xFFFFu);
            sumLu += (v >> 16u);
        }

        const float totalW = (float)sumWu * 0.001953125f;
        const float totalL = (float)sumLu * 0.001953125f;
        const float weightedLogLum = mad(totalL, logRange, totalW * logMin);

        RWTexture3D<float4> dstTex = ResourceDescriptorHeap[t_tables.Load(tab1 + 12u)];
        dstTex[uint3(gid.x, gid.y, flatTid)] = float4(weightedLogLum, totalW, weightedLogLum, weightedLogLum);
    }
}
